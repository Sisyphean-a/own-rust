//! WebDAV 存储适配器端到端测试（使用本服务端的 WebDAV 兼容端点）。

mod common;

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Result;
use syncclipboard::client::clipboard::{Clipboard, ClipboardSnapshot, ClipboardWrite};
use syncclipboard::client::config::{AppPaths, ClientConfig, ServerType};
use syncclipboard::client::sync::{ConnectOptions, SyncEngine};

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

async fn peer(server: &common::TestServer) -> (SyncEngine, Arc<FakeClipboard>, tempfile::TempDir) {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::resolve(Some(temp.path().join("appdata"))).unwrap();
    let mut config = ClientConfig::default();
    config.server.server_type = ServerType::Webdav;
    config.server.server_address = server.base.clone();
    config.server.user_name = server.username.clone();
    config.server.password = server.password.clone();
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
async fn webdav_storage_sync_without_history_api() {
    let server = common::start_server().await;
    let (mut alice, alice_clipboard, _alice_temp) = peer(&server).await;
    let (mut bob, bob_clipboard, _bob_temp) = peer(&server).await;
    assert!(!alice.capabilities().history_sync);

    alice_clipboard.set(ClipboardSnapshot::Text("webdav-text".into()));
    alice.push_clipboard(false).await.unwrap().unwrap();
    assert!(bob.pull_remote(false).await.unwrap());
    assert_eq!(
        bob_clipboard.snapshot(),
        ClipboardSnapshot::Text("webdav-text".into())
    );

    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("webdav.bin");
    std::fs::write(&file, b"webdav-file").unwrap();
    alice_clipboard.set(ClipboardSnapshot::Files(vec![file]));
    alice.push_clipboard(false).await.unwrap().unwrap();
    assert!(bob.pull_remote(false).await.unwrap());
    match bob_clipboard.snapshot() {
        ClipboardSnapshot::Files(files) => {
            assert_eq!(std::fs::read(&files[0]).unwrap(), b"webdav-file");
        }
        other => panic!("期望文件: {other:?}"),
    }
}
