#![cfg(feature = "server")]

use std::path::Path;
use std::sync::Arc;

use reqwest::StatusCode;
use reqwest::header::{CONTENT_TYPE, HeaderValue, WWW_AUTHENTICATE};
use syncclipboard::server::config::{ConfigOverrides, ServerConfig};
use syncclipboard::server::snippets::MAX_SNIPPET_BYTES;
use syncclipboard::server::state::ServerState;
use tokio::sync::Barrier;
use tokio::task::JoinHandle;

struct TestServer {
    base: String,
    handle: Option<JoinHandle<()>>,
}

impl TestServer {
    async fn stop(mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
            let _ = handle.await;
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

async fn spawn_server(content_root: &Path) -> TestServer {
    let config = ServerConfig::load(ConfigOverrides {
        content_root: Some(content_root.to_path_buf()),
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
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    TestServer {
        base: format!("http://{addr}"),
        handle: Some(handle),
    }
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn request(server: &TestServer, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
    http_client()
        .request(method, format!("{}{}", server.base, path))
        .basic_auth("user", Some("pass"))
}

fn revision(response: &reqwest::Response) -> String {
    response
        .headers()
        .get("x-revision")
        .expect("响应缺少 x-revision")
        .to_str()
        .unwrap()
        .to_string()
}

fn assert_unauthorized(response: &reqwest::Response) {
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        response.headers().get(WWW_AUTHENTICATE),
        Some(&HeaderValue::from_static("Basic realm=\"SyncClipboard\""))
    );
}

#[tokio::test]
async fn auth_empty_library_and_conditional_get() {
    let temp = tempfile::tempdir().unwrap();
    let server = spawn_server(temp.path()).await;
    let anonymous = http_client();

    let response = anonymous
        .get(format!("{}/api/snippets", server.base))
        .send()
        .await
        .unwrap();
    assert_unauthorized(&response);

    let response = anonymous
        .put(format!("{}/api/snippets", server.base))
        .header("x-revision", "0")
        .body(b"ciphertext".to_vec())
        .send()
        .await
        .unwrap();
    assert_unauthorized(&response);

    let response = request(&server, reqwest::Method::GET, "/api/snippets")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CONTENT_TYPE], "application/octet-stream");
    assert_eq!(revision(&response), "0");
    assert!(response.bytes().await.unwrap().is_empty());

    let response = request(&server, reqwest::Method::GET, "/api/snippets")
        .header("x-revision", "0")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(revision(&response), "0");
    assert!(response.bytes().await.unwrap().is_empty());

    let response = request(&server, reqwest::Method::GET, "/api/snippets")
        .header("x-revision", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(revision(&response), "0");
    assert!(response.bytes().await.unwrap().is_empty());

    server.stop().await;
}

#[tokio::test]
async fn put_validates_revision_and_non_empty_body() {
    let temp = tempfile::tempdir().unwrap();
    let server = spawn_server(temp.path()).await;

    let response = request(&server, reqwest::Method::PUT, "/api/snippets")
        .body(b"ciphertext".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    for invalid in ["abc", "-1", "1.0"] {
        let response = request(&server, reqwest::Method::PUT, "/api/snippets")
            .header("x-revision", invalid)
            .body(b"ciphertext".to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{invalid}");
    }

    let response = request(&server, reqwest::Method::PUT, "/api/snippets")
        .header("x-revision", "0")
        .body(Vec::new())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = request(&server, reqwest::Method::GET, "/api/snippets")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(revision(&response), "0");
    assert!(response.bytes().await.unwrap().is_empty());

    server.stop().await;
}

#[tokio::test]
async fn put_cas_replaces_only_matching_revision() {
    let temp = tempfile::tempdir().unwrap();
    let server = spawn_server(temp.path()).await;
    let first = vec![0u8, 1, 2, 0xfe, 0xff];

    let response = request(&server, reqwest::Method::PUT, "/api/snippets")
        .header("x-revision", "0")
        .body(first.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(revision(&response), "1");
    assert!(response.bytes().await.unwrap().is_empty());

    let response = request(&server, reqwest::Method::GET, "/api/snippets")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(revision(&response), "1");
    assert_eq!(response.bytes().await.unwrap().as_ref(), first);

    let response = request(&server, reqwest::Method::GET, "/api/snippets")
        .header("x-revision", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(revision(&response), "1");
    assert!(response.bytes().await.unwrap().is_empty());

    let stale = b"stale-ciphertext-marker".to_vec();
    let response = request(&server, reqwest::Method::PUT, "/api/snippets")
        .header("x-revision", "0")
        .body(stale.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(revision(&response), "1");
    assert!(response.bytes().await.unwrap().is_empty());

    let response = request(&server, reqwest::Method::GET, "/api/snippets")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(revision(&response), "1");
    assert_eq!(response.bytes().await.unwrap().as_ref(), first);

    let second = b"second-ciphertext".to_vec();
    let response = request(&server, reqwest::Method::PUT, "/api/snippets")
        .header("x-revision", "1")
        .body(second.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(revision(&response), "2");
    assert!(response.bytes().await.unwrap().is_empty());

    let response = request(&server, reqwest::Method::GET, "/api/snippets")
        .header("x-revision", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(revision(&response), "2");
    assert_eq!(response.bytes().await.unwrap().as_ref(), second);

    server.stop().await;
}

#[tokio::test]
async fn rejects_oversized_snapshot_with_limit_message() {
    let temp = tempfile::tempdir().unwrap();
    let server = spawn_server(temp.path()).await;
    let marker = b"PRIVATE";
    let mut oversized = vec![0u8; MAX_SNIPPET_BYTES + 1];
    oversized[..marker.len()].copy_from_slice(marker);

    let response = request(&server, reqwest::Method::PUT, "/api/snippets")
        .header("x-revision", "0")
        .body(oversized)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let message = response.text().await.unwrap();
    assert!(message.contains("4 MiB"), "{message}");
    assert!(!message.contains("PRIVATE"), "{message}");

    let response = request(&server, reqwest::Method::GET, "/api/snippets")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(revision(&response), "0");
    assert!(response.bytes().await.unwrap().is_empty());

    server.stop().await;
}

#[tokio::test]
async fn snapshot_persists_across_restart_in_separate_database() {
    let temp = tempfile::tempdir().unwrap();
    let payload = b"\x00opaque-ciphertext\xff".to_vec();
    let server = spawn_server(temp.path()).await;

    let response = request(&server, reqwest::Method::PUT, "/api/snippets")
        .header("x-revision", "0")
        .body(payload.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(revision(&response), "1");

    let data_dir = temp.path().join("server").join("data");
    let snippets_db = data_dir.join("snippets.db");
    let file_sync_db = data_dir.join("file_sync.db");
    assert!(snippets_db.is_file());
    assert!(file_sync_db.is_file());
    assert_eq!(snippets_db.parent(), Some(data_dir.as_path()));
    assert_eq!(file_sync_db.parent(), Some(data_dir.as_path()));
    server.stop().await;

    let server = spawn_server(temp.path()).await;
    let response = request(&server, reqwest::Method::GET, "/api/snippets")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(revision(&response), "1");
    assert_eq!(response.bytes().await.unwrap().as_ref(), payload);
    server.stop().await;
}

#[tokio::test]
async fn concurrent_puts_across_server_connections_have_single_winner() {
    let temp = tempfile::tempdir().unwrap();
    let server_a = spawn_server(temp.path()).await;
    let server_b = spawn_server(temp.path()).await;
    let payloads = (0..8)
        .map(|index| format!("cipher-{index}").into_bytes())
        .collect::<Vec<_>>();
    let barrier = Arc::new(Barrier::new(payloads.len()));
    let client = http_client();

    let tasks = payloads
        .into_iter()
        .enumerate()
        .map(|(index, payload)| {
            let base = if index % 2 == 0 {
                server_a.base.clone()
            } else {
                server_b.base.clone()
            };
            let barrier = barrier.clone();
            let client = client.clone();
            tokio::spawn(async move {
                barrier.wait().await;
                let response = client
                    .put(format!("{base}/api/snippets"))
                    .basic_auth("user", Some("pass"))
                    .header("x-revision", "0")
                    .body(payload.clone())
                    .send()
                    .await
                    .unwrap();
                let status = response.status();
                let revision = revision(&response);
                let body = response.bytes().await.unwrap();
                (status, revision, body, payload)
            })
        })
        .collect::<Vec<_>>();

    let mut winners = Vec::new();
    for task in tasks {
        let (status, revision, body, payload) = task.await.unwrap();
        assert_eq!(revision, "1");
        assert!(body.is_empty());
        if status == StatusCode::OK {
            winners.push(payload);
        } else {
            assert_eq!(status, StatusCode::CONFLICT);
        }
    }
    assert_eq!(winners.len(), 1);
    let winner = winners.pop().unwrap();

    for server in [&server_a, &server_b] {
        let response = request(server, reqwest::Method::GET, "/api/snippets")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(revision(&response), "1");
        assert_eq!(response.bytes().await.unwrap().as_ref(), winner);
    }

    server_a.stop().await;
    server_b.stop().await;
}
