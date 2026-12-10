//! 集成测试共用的服务端启动器。

#![allow(dead_code)]

use std::net::SocketAddr;

use syncclipboard::server::config::{ConfigOverrides, ServerConfig};
use syncclipboard::server::state::ServerState;
use tempfile::TempDir;
use tokio::task::JoinHandle;

pub struct TestServer {
    pub base: String,
    pub host: String,
    pub username: String,
    pub password: String,
    pub temp: TempDir,
    handle: JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

pub async fn start_server() -> TestServer {
    let temp = tempfile::tempdir().unwrap();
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
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    TestServer {
        base: format!("http://{addr}"),
        host: addr.to_string(),
        username: "user".into(),
        password: "pass".into(),
        temp,
        handle,
    }
}

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

pub fn basic_auth(username: &str, password: &str) -> String {
    use base64::Engine;
    let token = base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
    format!("Basic {token}")
}
