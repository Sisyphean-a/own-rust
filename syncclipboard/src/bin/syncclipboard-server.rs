use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use syncclipboard::server::config::{ConfigOverrides, ServerConfig};
use tracing_subscriber::EnvFilter;

/// SyncClipboard 独立服务端（协议兼容官方实现）。
#[derive(Debug, Parser)]
#[command(name = "syncclipboard-server", version, about)]
struct Arguments {
    /// 内容根目录，数据写入 <root>/server。
    #[arg(long, value_name = "DIR")]
    content_root: Option<PathBuf>,

    /// 监听端口，默认 5033。
    #[arg(long, value_name = "PORT")]
    port: Option<u16>,

    /// 监听地址，默认 0.0.0.0。
    #[arg(long, value_name = "ADDRESS")]
    bind: Option<String>,

    /// Basic 认证用户名。
    #[arg(long)]
    username: Option<String>,

    /// Basic 认证密码。
    #[arg(long)]
    password: Option<String>,

    /// 启用 HTTPS。
    #[arg(long)]
    https: bool,

    /// HTTPS 证书 PEM 路径。
    #[arg(long, value_name = "FILE")]
    cert: Option<PathBuf>,

    /// HTTPS 私钥 PEM 路径。
    #[arg(long, value_name = "FILE")]
    key: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let arguments = Arguments::parse();
    let config = ServerConfig::load(ConfigOverrides {
        content_root: arguments.content_root,
        port: arguments.port,
        bind_address: arguments.bind,
        username: arguments.username,
        password: arguments.password,
        enable_https: if arguments.https { Some(true) } else { None },
        certificate_pem_path: arguments.cert,
        certificate_key_pem_path: arguments.key,
    })?;
    syncclipboard::server::run(config).await
}
