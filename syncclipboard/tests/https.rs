//! HTTPS 服务端与客户端（含 SignalR）自签名证书兼容测试。

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use syncclipboard::client::clipboard::{Clipboard, ClipboardSnapshot, ClipboardWrite};
use syncclipboard::client::config::{AppPaths, ClientConfig};
use syncclipboard::client::signalr::RemoteEvent;
use syncclipboard::client::sync::{ConnectOptions, SyncEngine};
use syncclipboard::server::config::{ConfigOverrides, ServerConfig};
use syncclipboard::server::state::ServerState;
use tempfile::TempDir;
use tokio::task::JoinHandle;

struct TlsServer {
    base: String,
    _temp: TempDir,
    handle: JoinHandle<()>,
}

impl Drop for TlsServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn start_tls_server() -> TlsServer {
    let temp = tempfile::tempdir().unwrap();
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".to_string()])
            .unwrap();
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
        cert.pem().into_bytes(),
        signing_key.serialize_pem().into_bytes(),
    )
    .await
    .unwrap();

    let config = ServerConfig::load(ConfigOverrides {
        content_root: Some(temp.path().to_path_buf()),
        port: Some(0),
        bind_address: Some("127.0.0.1".into()),
        username: Some("user".into()),
        password: Some("pass".into()),
        ..Default::default()
    })
    .unwrap();
    let state = ServerState::new(config).await.unwrap();
    let app = syncclipboard::server::api::router(state);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let server = axum_server::from_tcp_rustls(listener, tls).unwrap();
    let handle = tokio::spawn(async move {
        let _ = server.serve(app.into_make_service()).await;
    });
    TlsServer {
        base: format!("https://{addr}"),
        _temp: temp,
        handle,
    }
}

struct EmptyClipboard;

impl Clipboard for EmptyClipboard {
    fn read(&self) -> Result<ClipboardSnapshot> {
        Ok(ClipboardSnapshot::Empty)
    }
    fn write(&self, _content: &ClipboardWrite) -> Result<()> {
        Ok(())
    }
    fn sequence(&self) -> u64 {
        0
    }
}

#[tokio::test]
async fn self_signed_https_requires_opt_in_and_supports_signalr() {
    let server = start_tls_server().await;
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::resolve(Some(temp.path().join("appdata"))).unwrap();
    let mut config = ClientConfig::default();
    config.server.server_address = server.base.clone();
    config.server.user_name = "user".into();
    config.server.password = "pass".into();
    let rejected = SyncEngine::connect(ConnectOptions {
        paths: paths.clone(),
        config: config.clone(),
        clipboard: Arc::new(EmptyClipboard),
        no_proxy: true,
    })
    .await;
    assert!(rejected.is_err(), "默认不应接受自签名证书");

    config.sync.ignore_certificate_errors = true;
    let engine = SyncEngine::connect(ConnectOptions {
        paths,
        config,
        clipboard: Arc::new(EmptyClipboard),
        no_proxy: true,
    })
    .await
    .expect("HTTPS API 应可连接");
    assert!(engine.capabilities().history_sync);

    let subscription = engine
        .connect_signalr()
        .await
        .expect("SignalR 仅官方服务端支持");
    let mut receiver = subscription.resubscribe();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, receiver.recv()).await {
            Ok(Ok(RemoteEvent::Connected)) => break,
            Ok(Ok(RemoteEvent::Disconnected(reason))) => panic!("WSS 连接失败: {reason}"),
            Ok(Err(error)) => panic!("事件通道错误: {error}"),
            Ok(Ok(_)) => continue,
            Err(_) => panic!("等待 WSS 连接超时"),
        }
    }
}
