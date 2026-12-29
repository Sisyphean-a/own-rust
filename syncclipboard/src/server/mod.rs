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

use crate::server::config::ServerConfig;
use crate::server::history::HistoryService;
use crate::server::state::ServerState;

pub async fn run(config: ServerConfig) -> Result<()> {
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

    spawn_cleanup_tasks(service.clone());

    let address = state.config.listen_address();
    let scheme = if state.config.enable_https {
        "https"
    } else {
        "http"
    };
    let data_root = state.config.data_root().display().to_string();
    let app = api::router(state.clone());

    if state.config.enable_https {
        let certificate = state
            .config
            .certificate_pem_path
            .clone()
            .ok_or_else(|| anyhow::anyhow!("HTTPS 已启用但未配置证书路径"))?;
        let key = state
            .config
            .certificate_key_pem_path
            .clone()
            .ok_or_else(|| anyhow::anyhow!("HTTPS 已启用但未配置私钥路径"))?;
        let tls = RustlsConfig::from_pem_file(&certificate, &key)
            .await
            .with_context(|| format!("无法加载证书 {}", certificate.display()))?;
        let socket = tokio::net::lookup_host(&address)
            .await?
            .next()
            .ok_or_else(|| anyhow::anyhow!("无法解析监听地址 {address}"))?;
        tracing::info!("SyncClipboard 服务端已启动: {scheme}://{address}（数据目录 {data_root}）");
        axum_server::bind_rustls(socket, tls)
            .serve(app.into_make_service())
            .await
            .context("HTTPS 服务端运行失败")?;
    } else {
        let listener = TcpListener::bind(&address)
            .await
            .with_context(|| format!("无法监听 {address}"))?;
        tracing::info!("SyncClipboard 服务端已启动: {scheme}://{address}（数据目录 {data_root}）");
        axum::serve(listener, app).await.context("服务端运行失败")?;
    }
    Ok(())
}

fn spawn_cleanup_tasks(service: Arc<HistoryService>) {
    let deleted_service = service.clone();
    tokio::spawn(async move {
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

    tokio::spawn(async move {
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
}
