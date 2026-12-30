//! 与官方协议兼容的服务端。

pub mod api;
pub mod auth;
pub mod config;
pub mod db;
pub mod file_sync;
pub mod history;
pub mod signalr;
pub mod snippets;
pub mod state;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use axum_server::tls_rustls::RustlsConfig;
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use crate::server::config::ServerConfig;
use crate::server::history::HistoryService;
use crate::server::state::ServerState;

pub async fn run(config: ServerConfig) -> Result<()> {
    // 存储初始化会清理临时文件；先确保当前进程能接管监听端口。
    let tls = if config.enable_https {
        let certificate = config
            .certificate_pem_path
            .as_ref()
            .context("HTTPS 已启用但未配置证书路径，请指定 --cert")?;
        let key = config
            .certificate_key_pem_path
            .as_ref()
            .context("HTTPS 已启用但未配置私钥路径，请指定 --key")?;
        Some(
            RustlsConfig::from_pem_file(certificate, key)
                .await
                .with_context(|| {
                    format!(
                        "无法加载证书 {} 或私钥 {}",
                        certificate.display(),
                        key.display()
                    )
                })?,
        )
    } else {
        None
    };
    let address = config.listen_address();
    let listener = TcpListener::bind(&address)
        .await
        .with_context(|| format!("无法监听 {address}"))?;
    let local_addr = listener.local_addr()?;
    if config.password == "admin" {
        tracing::warn!(
            "正在使用示例密码，请通过 SYNCCLIPBOARD_PASSWORD 或 appsettings.json 设置独立密码"
        );
    }
    if tls.is_none() && !local_addr.ip().is_loopback() {
        tracing::warn!(
            "非回环地址使用 HTTP，Basic 凭据和剪贴板内容未加密；请启用 HTTPS 或限制访问并通过 HTTPS 反向代理连接"
        );
    }
    let state = ServerState::new(config).await?;
    let service = Arc::new(HistoryService::new(state.clone()));

    // 启动时先执行一次清理，随后按官方周期运行。
    if let Err(error) = service.cleanup_deleted().await {
        tracing::error!("清理过期删除记录失败: {error:#}");
    }
    if let Err(error) = service.cleanup_retention().await {
        tracing::error!("清理历史保留期记录失败: {error:#}");
    }
    if let Err(error) = service.cleanup_max_count().await {
        tracing::error!("清理超出数量限制的历史失败: {error:#}");
    }
    if let Err(error) = service.cleanup_orphaned_folders().await {
        tracing::error!("清理孤立历史目录失败: {error:#}");
    }

    let _cleanup_tasks = spawn_cleanup_tasks(service);
    let scheme = if tls.is_some() { "https" } else { "http" };
    let data_root = state.config.data_root();
    let app = api::router(state);
    tracing::info!(
        "SyncClipboard 服务端已启动: {scheme}://{local_addr}（数据目录 {}）",
        data_root.display()
    );

    if let Some(tls) = tls {
        axum_server::from_tcp_rustls(listener.into_std()?, tls)?
            .serve(app.into_make_service())
            .await
            .context("HTTPS 服务端运行失败")?;
    } else {
        axum::serve(listener, app).await.context("服务端运行失败")?;
    }
    Ok(())
}

fn spawn_cleanup_tasks(service: Arc<HistoryService>) -> JoinSet<()> {
    let mut tasks = JoinSet::new();
    let deleted_service = service.clone();
    tasks.spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(12 * 60 * 60));
        interval.tick().await;
        loop {
            interval.tick().await;
            if let Err(error) = deleted_service.cleanup_deleted().await {
                tracing::error!("清理过期删除记录失败: {error:#}");
            }
            if let Err(error) = deleted_service.cleanup_orphaned_folders().await {
                tracing::error!("清理孤立历史目录失败: {error:#}");
            }
        }
    });

    tasks.spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(10 * 60));
        interval.tick().await;
        loop {
            interval.tick().await;
            if let Err(error) = service.cleanup_retention().await {
                tracing::error!("清理历史保留期记录失败: {error:#}");
            }
            if let Err(error) = service.cleanup_max_count().await {
                tracing::error!("清理超出数量限制的历史失败: {error:#}");
            }
        }
    });
    tasks
}
