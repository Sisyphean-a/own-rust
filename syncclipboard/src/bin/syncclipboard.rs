#[path = "syncclipboard/config.rs"]
mod config;
#[path = "syncclipboard/history.rs"]
mod history;

use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use syncclipboard::client::clipboard::create_clipboard;
use syncclipboard::client::config::{AppPaths, ClientConfig, normalize_server_url};
use syncclipboard::client::history::ClientHistoryStore;
use syncclipboard::client::remote::RemoteClient;
use syncclipboard::client::sync::{ConnectOptions, SyncEngine};
use tracing_subscriber::EnvFilter;

use config::{ConfigAction, handle_config};
use history::{HistoryAction, handle_history};

/// SyncClipboard 客户端（Rust 重写）。
#[derive(Debug, Parser)]
#[command(name = "syncclipboard", version, about)]
struct Cli {
    /// 客户端数据目录，默认 %APPDATA%\SyncClipboard\rust。
    #[arg(long, global = true, value_name = "DIR")]
    data_dir: Option<PathBuf>,

    /// 强制绕过系统代理。
    #[arg(long, global = true)]
    no_proxy: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// 前台运行同步（剪贴板监听 + SignalR + 轮询）。
    Run,
    /// 推送当前剪贴板。
    Push,
    /// 拉取远端当前内容到剪贴板。
    Pull,
    /// 推送并拉取一次。
    Sync,
    /// 查看服务端连接、能力和本地历史统计。
    Status,
    /// 修改或查看配置。
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// 本地历史记录管理。
    History {
        #[command(subcommand)]
        action: HistoryAction,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    init_logging();
    let paths = AppPaths::resolve(cli.data_dir)?;
    let runtime_config = || -> Result<_> {
        let config = ClientConfig::load(&paths)?;
        config.validate()?;
        let no_proxy = cli.no_proxy || !config.sync.use_system_proxy;
        Ok((config, no_proxy))
    };

    match cli.command {
        Command::Config { action } => handle_config(&paths, action),
        Command::Run => {
            let (config, no_proxy) = runtime_config()?;
            run_daemon(paths, config, no_proxy).await
        }
        Command::Push => {
            let (config, no_proxy) = runtime_config()?;
            let mut engine = connect_engine(paths, config, no_proxy).await?;
            match engine.push_clipboard(false).await? {
                Some(profile_id) => {
                    println!("已推送 {profile_id}");
                    Ok(())
                }
                None => {
                    println!("剪贴板为空或内容未变化");
                    Ok(())
                }
            }
        }
        Command::Pull => {
            let (config, no_proxy) = runtime_config()?;
            let mut engine = connect_engine(paths, config, no_proxy).await?;
            let changed = engine.pull_remote(true).await?;
            println!(
                "{}",
                if changed {
                    "已拉取远端内容"
                } else {
                    "没有可拉取的内容"
                }
            );
            Ok(())
        }
        Command::Sync => {
            let (config, no_proxy) = runtime_config()?;
            let mut engine = connect_engine(paths, config, no_proxy).await?;
            let pushed = engine.push_clipboard(true).await?;
            let pulled = engine.pull_remote(false).await?;
            let history = if engine.config().sync.history_sync_on {
                format!("共同步 {} 条历史记录", engine.sync_history().await?)
            } else {
                "未同步历史记录".into()
            };
            if let Some(id) = pushed {
                println!("已推送 {id}");
            }
            let current = if pulled {
                "已拉取远端内容"
            } else {
                "远端内容未变化"
            };
            println!("{current}；{history}");
            Ok(())
        }
        Command::Status => {
            let (config, no_proxy) = runtime_config()?;
            status(paths, config, no_proxy).await
        }
        Command::History { action } => {
            let (config, no_proxy) = runtime_config()?;
            handle_history(&paths, config, no_proxy, action).await
        }
    }
}

fn init_logging() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
}

async fn connect_engine(
    paths: AppPaths,
    config: ClientConfig,
    no_proxy: bool,
) -> Result<SyncEngine> {
    SyncEngine::connect(ConnectOptions {
        paths,
        config,
        clipboard: create_clipboard(),
        no_proxy,
    })
    .await
}

async fn run_daemon(paths: AppPaths, mut config: ClientConfig, no_proxy: bool) -> Result<()> {
    let _instance = syncclipboard::client::platform::acquire_instance()?
        .ok_or_else(|| anyhow::anyhow!("另一个 SyncClipboard 实例正在运行"))?;
    if !config.server.is_configured() {
        bail!("尚未配置服务端地址；请设置 server-address");
    }

    config.server.server_address = normalize_server_url(&config.server.server_address)?;
    tracing::info!(
        "启动同步：{}（数据目录 {}）",
        config.server.server_address,
        paths.root.display()
    );
    let mut engine = connect_engine(paths, config, no_proxy).await?;
    engine.run().await
}

async fn status(paths: AppPaths, config: ClientConfig, no_proxy: bool) -> Result<()> {
    println!("数据目录: {}", paths.root.display());
    println!("配置文件: {}", paths.config_file.display());
    let history = ClientHistoryStore::open(&paths.database_path, &paths.history_dir)?;
    let records = history.all()?;
    println!(
        "本地历史: {} 条（未删除 {} 条）",
        records.len(),
        records.iter().filter(|record| !record.is_deleted).count()
    );
    if !config.server.is_configured() {
        println!("服务端: 未配置");
        return Ok(());
    }
    println!(
        "服务端: [{}] {}",
        config.server.server_type.as_str(),
        config.server.server_address
    );
    let client = RemoteClient::new(
        &config.server,
        no_proxy,
        config.sync.timeout_seconds,
        config.sync.ignore_certificate_errors,
    )
    .await?;
    match client.test_connection().await {
        Ok(()) => {
            println!("连接: 正常");
            match client.capabilities().await {
                Ok(capabilities) => println!(
                    "能力: historySync={} historyTags={} historyTitle={}",
                    capabilities.history_sync,
                    capabilities.history_tags,
                    capabilities.history_title
                ),
                Err(error) => println!("能力: 读取失败: {error}"),
            }
        }
        Err(error) => println!("连接: 失败: {error}"),
    }
    Ok(())
}
