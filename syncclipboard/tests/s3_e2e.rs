//! S3 适配器端到端测试（本地模拟 S3 HTTP API）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use syncclipboard::client::clipboard::{Clipboard, ClipboardSnapshot, ClipboardWrite};
use syncclipboard::client::config::{AppPaths, ClientConfig, ServerType};
use syncclipboard::client::sync::{ConnectOptions, SyncEngine};
use tempfile::TempDir;
use tokio::task::JoinHandle;

#[derive(Clone, Default)]
struct MockState {
    objects: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

struct MockServer {
    base: String,
    state: MockState,
    handle: JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn start_mock() -> MockServer {
    let state = MockState::default();
    let app = Router::new()
        .route("/{*path}", any(mock_handler))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    MockServer {
        base: format!("http://{addr}"),
        state,
        handle,
    }
}

async fn mock_handler(
    State(state): State<MockState>,
    method: Method,
    uri: Uri,
    _headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().trim_start_matches('/');
    let key = path
        .strip_prefix("test-bucket/")
        .unwrap_or(path)
        .to_string();
    let query = uri.query().unwrap_or_default();
    if method == Method::GET && query.contains("list-type=2") {
        let prefix = query
            .split('&')
            .find_map(|part| part.strip_prefix("prefix="))
            .unwrap_or_default();
        let prefix = percent_decode(prefix);
        let objects = state.objects.lock().unwrap();
        let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult>");
        for key in objects.keys() {
            if key.starts_with(&prefix) {
                xml.push_str(&format!(
                    "<Contents><Key>{}</Key></Contents>",
                    xml_escape(key)
                ));
            }
        }
        xml.push_str("</ListBucketResult>");
        return xml.into_response();
    }
    match method {
        Method::HEAD => {
            if state.objects.lock().unwrap().contains_key(&key) {
                StatusCode::OK.into_response()
            } else {
                StatusCode::NOT_FOUND.into_response()
            }
        }
        Method::PUT => {
            state.objects.lock().unwrap().insert(key, body.to_vec());
            StatusCode::OK.into_response()
        }
        Method::GET => match state.objects.lock().unwrap().get(&key).cloned() {
            Some(data) => data.into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        },
        Method::DELETE => {
            state.objects.lock().unwrap().remove(&key);
            StatusCode::NO_CONTENT.into_response()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut result = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&value[index + 1..index + 3], 16)
        {
            result.push(byte);
            index += 3;
            continue;
        }
        result.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&result).to_string()
}

struct FakeClipboard {
    snapshot: Mutex<ClipboardSnapshot>,
    sequence: AtomicU64,
}

impl FakeClipboard {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            snapshot: Mutex::new(ClipboardSnapshot::Empty),
            sequence: AtomicU64::new(1),
        })
    }
    fn set(&self, snapshot: ClipboardSnapshot) {
        *self.snapshot.lock().unwrap() = snapshot;
        self.sequence.fetch_add(1, Ordering::SeqCst);
    }
    fn snapshot(&self) -> ClipboardSnapshot {
        self.snapshot.lock().unwrap().clone()
    }
}

impl Clipboard for FakeClipboard {
    fn read(&self) -> Result<ClipboardSnapshot> {
        Ok(self.snapshot())
    }
    fn write(&self, content: &ClipboardWrite) -> Result<()> {
        let snapshot = match content {
            ClipboardWrite::Text(text) => ClipboardSnapshot::Text(text.clone()),
            ClipboardWrite::Files(files) => ClipboardSnapshot::Files(files.clone()),
            ClipboardWrite::ImagePng(bytes)
            | ClipboardWrite::FilesWithImage { image: bytes, .. } => {
                let image = image::load_from_memory(bytes)?.to_rgba8();
                ClipboardSnapshot::Image {
                    rgba: image.clone().into_raw(),
                    width: image.width() as usize,
                    height: image.height() as usize,
                }
            }
            ClipboardWrite::Empty => ClipboardSnapshot::Empty,
        };
        self.set(snapshot);
        Ok(())
    }
    fn sequence(&self) -> u64 {
        self.sequence.load(Ordering::SeqCst)
    }
}

async fn peer(server: &MockServer) -> (SyncEngine, Arc<FakeClipboard>, TempDir) {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::resolve(Some(temp.path().join("appdata"))).unwrap();
    let mut config = ClientConfig::default();
    config.server.server_type = ServerType::S3;
    config.server.server_address = server.base.clone();
    config.server.user_name = "access".into();
    config.server.password = "secret".into();
    config.server.s3_bucket = "test-bucket".into();
    config.server.s3_region = "us-east-1".into();
    config.server.s3_object_prefix = "prefix".into();
    config.server.s3_force_path_style = true;
    let clipboard = FakeClipboard::new();
    let engine = SyncEngine::connect(ConnectOptions {
        paths,
        config,
        clipboard: clipboard.clone(),
        no_proxy: true,
    })
    .await
    .unwrap();
    (engine, clipboard, temp)
}

#[tokio::test]
async fn s3_storage_sync_text_and_file() {
    let server = start_mock().await;
    let (mut alice, alice_clipboard, _alice_temp) = peer(&server).await;
    let (mut bob, bob_clipboard, _bob_temp) = peer(&server).await;
    assert!(!alice.capabilities().history_sync);

    alice_clipboard.set(ClipboardSnapshot::Text("s3-text".into()));
    alice.push_clipboard(false).await.unwrap().unwrap();
    assert!(bob.pull_remote(false).await.unwrap());
    assert_eq!(
        bob_clipboard.snapshot(),
        ClipboardSnapshot::Text("s3-text".into())
    );

    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("s3.bin");
    std::fs::write(&file, b"s3-file").unwrap();
    alice_clipboard.set(ClipboardSnapshot::Files(vec![file]));
    alice.push_clipboard(false).await.unwrap().unwrap();
    assert!(bob.pull_remote(false).await.unwrap());
    match bob_clipboard.snapshot() {
        ClipboardSnapshot::Files(files) => {
            assert_eq!(std::fs::read(&files[0]).unwrap(), b"s3-file");
        }
        other => panic!("期望文件: {other:?}"),
    }

    let keys: Vec<String> = server
        .state
        .objects
        .lock()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert!(keys.iter().any(|key| key.contains("SyncClipboard.json")));
    assert!(
        keys.iter().any(|key| key.contains("prefix/file/")),
        "{keys:?}"
    );
}
