use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use syncclipboard::client::clipboard::create_clipboard;
use syncclipboard::client::config::{AppPaths, ClientConfig, ServerType, normalize_server_url};
use syncclipboard::client::history::ClientHistoryStore;
use syncclipboard::client::remote::RemoteClient;
use syncclipboard::client::sync::{ConnectOptions, SyncEngine};
use syncclipboard::core::model::{
    HistoryQueryDto, HistoryRecordUpdateDto, ProfileType, ProfileTypeFilter,
};
use tracing_subscriber::EnvFilter;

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
    /// 运行内置服务端。
    Server,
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

#[derive(Debug, Subcommand)]
enum ConfigAction {
    /// 显示当前配置（密码已隐藏）。
    Show,
    /// 显示配置文件路径。
    Path,
    /// 设置配置项。
    Set { key: ConfigKey, value: String },
}

#[derive(Debug, Clone, ValueEnum)]
enum ConfigKey {
    ServerType,
    ServerAddress,
    Username,
    Password,
    IntervalSeconds,
    SyncSwitch,
    PushSwitch,
    PullSwitch,
    HistorySync,
    IgnoreCertificate,
    UseProxy,
    StartAtLogin,
    MaxFileMb,
    S3Bucket,
    S3Region,
    S3Prefix,
    S3PathStyle,
    BuiltinSwitch,
    BuiltinPort,
    BuiltinUsername,
    BuiltinPassword,
    BuiltinHttps,
    BuiltinCertificatePath,
    BuiltinCertificateKeyPath,
}

#[derive(Debug, Subcommand)]
enum HistoryAction {
    /// 列出本地历史（默认第一页，每页 50 条）。
    List {
        #[arg(long, default_value_t = 1)]
        page: i32,
        #[arg(long)]
        search: Option<String>,
        #[arg(long)]
        types: Option<String>,
        #[arg(long)]
        starred: bool,
        #[arg(long)]
        untagged: bool,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long)]
        by_last_accessed: bool,
        #[arg(long)]
        json: bool,
    },
    /// 显示单条历史。
    Show { profile_id: String },
    /// 星标。
    Star { profile_id: String },
    /// 取消星标。
    Unstar { profile_id: String },
    /// 置顶。
    Pin { profile_id: String },
    /// 取消置顶。
    Unpin { profile_id: String },
    /// 添加标签。
    Tag {
        profile_id: String,
        tags: Vec<String>,
    },
    /// 移除标签。
    Untag {
        profile_id: String,
        tags: Vec<String>,
    },
    /// 设置标题。
    Title { profile_id: String, title: String },
    /// 清空标题。
    ClearTitle { profile_id: String },
    /// 软删除。
    Delete { profile_id: String },
    /// 恢复软删除。
    Restore { profile_id: String },
    /// 与服务端双向同步历史。
    Sync,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    init_logging();
    let paths = AppPaths::resolve(cli.data_dir.clone())?;
    let mut config = ClientConfig::load(&paths)?;
    config.validate()?;
    let no_proxy = cli.no_proxy || !config.sync.use_system_proxy;

    match cli.command {
        Command::Run => run_daemon(paths, config, no_proxy).await,
        Command::Push => {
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
        Command::Status => status(paths, config, no_proxy).await,
        Command::Server => run_built_in_server(&paths, &config).await,
        Command::Config { action } => handle_config(&paths, &mut config, action),
        Command::History { action } => handle_history(&paths, config, no_proxy, action).await,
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
    let mut embedded = None;
    if config.built_in_server.switch_on {
        let server_config = built_in_server_config(&paths, &config)?;
        embedded = Some(tokio::spawn(async move {
            if let Err(error) = syncclipboard::server::run(server_config).await {
                tracing::error!("内置服务端运行失败: {error:#}");
            }
        }));
    }

    let remote_configured = config.server.is_configured();
    if !remote_configured {
        if embedded.is_none() {
            bail!(
                "尚未配置服务端地址；请设置 server-address，或启用内置服务端（builtin-switch on）"
            );
        }
        println!(
            "内置服务端运行中（端口 {}），未配置远端服务端，仅提供局域网同步",
            config.built_in_server.port
        );
        tokio::signal::ctrl_c().await.ok();
        if let Some(handle) = embedded {
            handle.abort();
        }
        return Ok(());
    }

    config.server.server_address = normalize_server_url(&config.server.server_address)?;
    tracing::info!(
        "启动同步：{}（数据目录 {}）",
        config.server.server_address,
        paths.root.display()
    );
    let mut engine = connect_engine(paths, config, no_proxy).await?;
    let result = engine.run().await;
    if let Some(handle) = embedded {
        handle.abort();
    }
    result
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

async fn run_built_in_server(paths: &AppPaths, config: &ClientConfig) -> Result<()> {
    let server_config = built_in_server_config(paths, config)?;
    println!(
        "内置服务端监听端口 {}，数据目录 {}",
        server_config.port,
        server_config.data_root().display()
    );
    syncclipboard::server::run(server_config).await
}

fn built_in_server_config(
    paths: &AppPaths,
    config: &ClientConfig,
) -> Result<syncclipboard::server::config::ServerConfig> {
    config.built_in_server.to_server_config(paths)
}

fn handle_config(paths: &AppPaths, config: &mut ClientConfig, action: ConfigAction) -> Result<()> {
    match action {
        ConfigAction::Path => {
            println!("{}", paths.config_file.display());
            return Ok(());
        }
        ConfigAction::Show => {
            let mut redacted = config.clone();
            if !redacted.server.password.is_empty() {
                redacted.server.password = "***".into();
            }
            if !redacted.built_in_server.password.is_empty() {
                redacted.built_in_server.password = "***".into();
            }
            println!("{}", serde_json::to_string_pretty(&redacted)?);
            println!("# 配置文件: {}", paths.config_file.display());
            return Ok(());
        }
        ConfigAction::Set { key, value } => apply_config(config, key, &value)?,
    }
    config.validate()?;
    config.save(paths)?;
    if let Err(error) =
        syncclipboard::client::platform::set_autostart(config.sync.start_at_login, &paths.root)
    {
        eprintln!("更新开机启动失败: {error:#}");
    }
    println!("配置已保存: {}", paths.config_file.display());
    Ok(())
}

fn apply_config(config: &mut ClientConfig, key: ConfigKey, value: &str) -> Result<()> {
    let parse_bool = |value: &str| -> Result<bool> {
        match value.to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "yes" => Ok(true),
            "0" | "false" | "off" | "no" => Ok(false),
            _ => bail!("布尔值必须是 on/off 或 true/false"),
        }
    };
    match key {
        ConfigKey::ServerType => {
            config.server.server_type = ServerType::parse(value)?;
        }
        ConfigKey::ServerAddress => {
            config.server.server_address = normalize_server_url(value)?;
        }
        ConfigKey::Username => config.server.user_name = value.to_string(),
        ConfigKey::Password => config.server.password = value.to_string(),
        ConfigKey::IntervalSeconds => {
            let interval = value.parse::<u64>().context("同步间隔必须是整数秒")?;
            if interval == 0 {
                bail!("同步间隔必须大于 0");
            }
            config.sync.interval_seconds = interval;
        }
        ConfigKey::SyncSwitch => config.sync.sync_switch_on = parse_bool(value)?,
        ConfigKey::PushSwitch => config.sync.push_switch_on = parse_bool(value)?,
        ConfigKey::PullSwitch => config.sync.pull_switch_on = parse_bool(value)?,
        ConfigKey::HistorySync => config.sync.history_sync_on = parse_bool(value)?,
        ConfigKey::IgnoreCertificate => config.sync.ignore_certificate_errors = parse_bool(value)?,
        ConfigKey::UseProxy => config.sync.use_system_proxy = parse_bool(value)?,
        ConfigKey::StartAtLogin => config.sync.start_at_login = parse_bool(value)?,
        ConfigKey::MaxFileMb => {
            let megabytes = value.parse::<u64>().context("文件大小限制必须是整数 MB")?;
            config.sync.max_file_bytes = megabytes.saturating_mul(1024 * 1024);
        }
        ConfigKey::S3Bucket => config.server.s3_bucket = value.to_string(),
        ConfigKey::S3Region => config.server.s3_region = value.to_string(),
        ConfigKey::S3Prefix => config.server.s3_object_prefix = value.to_string(),
        ConfigKey::S3PathStyle => config.server.s3_force_path_style = parse_bool(value)?,
        ConfigKey::BuiltinSwitch => config.built_in_server.switch_on = parse_bool(value)?,
        ConfigKey::BuiltinPort => {
            let port = value.parse::<u16>().context("端口必须是 1-65535")?;
            if port == 0 {
                bail!("端口不能为 0");
            }
            config.built_in_server.port = port;
        }
        ConfigKey::BuiltinUsername => config.built_in_server.user_name = value.to_string(),
        ConfigKey::BuiltinPassword => config.built_in_server.password = value.to_string(),
        ConfigKey::BuiltinHttps => config.built_in_server.enable_https = parse_bool(value)?,
        ConfigKey::BuiltinCertificatePath => {
            config.built_in_server.certificate_pem_path = value.to_string()
        }
        ConfigKey::BuiltinCertificateKeyPath => {
            config.built_in_server.certificate_pem_key_path = value.to_string()
        }
    }
    Ok(())
}

fn parse_profile_id(profile_id: &str) -> Result<(ProfileType, String)> {
    let (type_text, hash) = profile_id
        .split_once('-')
        .ok_or_else(|| anyhow::anyhow!("profileId 格式应为 Type-Hash"))?;
    let profile_type = ProfileType::parse(type_text)
        .ok_or_else(|| anyhow::anyhow!("未知的 profile 类型: {type_text}"))?;
    if hash.is_empty() {
        bail!("profileId 缺少 hash");
    }
    Ok((profile_type, hash.to_ascii_uppercase()))
}

async fn handle_history(
    paths: &AppPaths,
    config: ClientConfig,
    no_proxy: bool,
    action: HistoryAction,
) -> Result<()> {
    let store = ClientHistoryStore::open(&paths.database_path, &paths.history_dir)?;
    match action {
        HistoryAction::List {
            page,
            search,
            types,
            starred,
            untagged,
            tags,
            by_last_accessed,
            json,
        } => {
            let types = match types {
                Some(types) => {
                    ProfileTypeFilter::parse(&types).map_err(|error| anyhow::anyhow!(error))?
                }
                None => ProfileTypeFilter::ALL,
            };
            let query = HistoryQueryDto {
                tags: if tags.is_empty() { None } else { Some(tags) },
                only_untagged: untagged,
                page,
                types,
                search_text: search,
                starred: if starred { Some(true) } else { None },
                sort_by_last_accessed: by_last_accessed,
                ..Default::default()
            };
            let records = store.list(&query)?;
            if records.is_empty() {
                println!("没有匹配的历史记录");
                return Ok(());
            }
            if json {
                let values: Vec<_> = records.iter().map(|record| record.to_dto()).collect();
                println!("{}", serde_json::to_string_pretty(&values)?);
                return Ok(());
            }
            for record in records {
                let short_hash: String = record.hash.chars().take(12).collect();
                let title = record.title.as_deref().unwrap_or("");
                let text = record.text.replace(['\r', '\n'], " ");
                let text: String = text.chars().take(60).collect();
                let tags = record
                    .tags
                    .as_ref()
                    .map(|tags| tags.join(","))
                    .unwrap_or_default();
                let flags = format!(
                    "{}{}{}",
                    if record.starred { "★" } else { " " },
                    if record.pinned { "📌" } else { " " },
                    if record.is_deleted { "🗑" } else { " " }
                );
                println!(
                    "{:<5} {:<12} v{:<3} {} {}{}{}",
                    record.profile_type.as_str(),
                    short_hash,
                    record.version,
                    flags,
                    if title.is_empty() {
                        String::new()
                    } else {
                        format!("[{title}] ")
                    },
                    text,
                    if tags.is_empty() {
                        String::new()
                    } else {
                        format!("  #{tags}")
                    },
                );
            }
        }
        HistoryAction::Show { profile_id } => {
            let (profile_type, hash) = parse_profile_id(&profile_id)?;
            let Some(record) = store.get(profile_type, &hash)? else {
                bail!("本地没有该历史记录");
            };
            println!("{}", serde_json::to_string_pretty(&record.to_dto())?);
            if let Some(path) = &record.transfer_data_file {
                println!("传输文件: {path}");
            }
            for path in &record.file_paths {
                println!("本地文件: {path}");
            }
        }
        HistoryAction::Sync => {
            let mut engine = connect_engine(paths.clone(), config, no_proxy).await?;
            let records = engine.sync_history().await?;
            let pushed = engine.flush_dirty_history().await?;
            println!("已拉取 {records} 条历史记录，推送 {pushed} 条本地修改");
        }
        action => {
            let (profile_id, update) = build_history_update(&store, action)?;
            let (profile_type, hash) = parse_profile_id(&profile_id)?;
            let Some(record) = store.mark_dirty(update, profile_type, &hash)? else {
                bail!("本地没有该历史记录");
            };
            println!(
                "已更新 {}-{}（本地版本 {}），运行 `syncclipboard history sync` 或 `syncclipboard run` 推送",
                record.profile_type, record.hash, record.version
            );
        }
    }
    Ok(())
}

fn build_history_update(
    store: &ClientHistoryStore,
    action: HistoryAction,
) -> Result<(String, HistoryRecordUpdateDto)> {
    match action {
        HistoryAction::Star { profile_id } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                starred: Some(true),
                ..Default::default()
            },
        )),
        HistoryAction::Unstar { profile_id } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                starred: Some(false),
                ..Default::default()
            },
        )),
        HistoryAction::Pin { profile_id } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                pinned: Some(true),
                ..Default::default()
            },
        )),
        HistoryAction::Unpin { profile_id } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                pinned: Some(false),
                ..Default::default()
            },
        )),
        HistoryAction::Title { profile_id, title } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                title: Some(title),
                ..Default::default()
            },
        )),
        HistoryAction::ClearTitle { profile_id } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                title: Some(String::new()),
                ..Default::default()
            },
        )),
        HistoryAction::Delete { profile_id } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                is_delete: Some(true),
                ..Default::default()
            },
        )),
        HistoryAction::Restore { profile_id } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                is_delete: Some(false),
                ..Default::default()
            },
        )),
        HistoryAction::Tag { profile_id, tags } => {
            let (profile_type, hash) = parse_profile_id(&profile_id)?;
            let Some(record) = store.get(profile_type, &hash)? else {
                bail!("本地没有该历史记录");
            };
            let mut all: Vec<String> = record.tags.unwrap_or_default();
            all.extend(tags);
            Ok((
                profile_id,
                HistoryRecordUpdateDto {
                    tags: Some(all),
                    ..Default::default()
                },
            ))
        }
        HistoryAction::Untag { profile_id, tags } => {
            let (profile_type, hash) = parse_profile_id(&profile_id)?;
            let Some(record) = store.get(profile_type, &hash)? else {
                bail!("本地没有该历史记录");
            };
            let remove: std::collections::HashSet<String> = tags.into_iter().collect();
            let remaining: Vec<String> = record
                .tags
                .unwrap_or_default()
                .into_iter()
                .filter(|tag| !remove.contains(tag))
                .collect();
            Ok((
                profile_id,
                HistoryRecordUpdateDto {
                    tags: Some(remaining),
                    ..Default::default()
                },
            ))
        }
        _ => bail!("该操作不属于历史更新"),
    }
}
