//! 与官方 .NET 服务端的互操作测试。
//!
//! 设置 `SYNC_OFFICIAL_URL`、`SYNC_OFFICIAL_USER`、`SYNC_OFFICIAL_PASSWORD`
//! 后运行：
//! `SYNC_OFFICIAL_URL=http://127.0.0.1:15050 SYNC_OFFICIAL_USER=u SYNC_OFFICIAL_PASSWORD=p cargo test --test interop_official -- --ignored`

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow};
use syncclipboard::client::clipboard::{Clipboard, ClipboardSnapshot, ClipboardWrite};
use syncclipboard::client::config::{AppPaths, ClientConfig};
use syncclipboard::client::signalr::RemoteEvent;
use syncclipboard::client::sync::{ConnectOptions, SyncEngine};
use syncclipboard::core::hash;
use syncclipboard::core::model::{HistoryQueryDto, ProfileType};
use tempfile::TempDir;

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
            ClipboardWrite::ImagePng(bytes)
            | ClipboardWrite::FilesWithImage { image: bytes, .. } => {
                let image = image::load_from_memory(bytes)
                    .map_err(|error| anyhow!("无法解码 PNG: {error}"))?
                    .to_rgba8();
                ClipboardSnapshot::Image {
                    rgba: image.clone().into_raw(),
                    width: image.width() as usize,
                    height: image.height() as usize,
                }
            }
            ClipboardWrite::Files(files) => ClipboardSnapshot::Files(files.clone()),
            ClipboardWrite::Empty => ClipboardSnapshot::Empty,
        };
        self.set(snapshot);
        Ok(())
    }

    fn sequence(&self) -> u64 {
        self.sequence.load(Ordering::SeqCst)
    }
}

struct Peer {
    engine: SyncEngine,
    clipboard: Arc<FakeClipboard>,
    history: Arc<syncclipboard::client::history::ClientHistoryStore>,
    _temp: TempDir,
}

async fn peer(url: &str, user: &str, password: &str) -> Peer {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::resolve(Some(temp.path().join("appdata"))).unwrap();
    let mut config = ClientConfig::default();
    config.server.server_address = url.to_string();
    config.server.user_name = user.to_string();
    config.server.password = password.to_string();
    let clipboard = FakeClipboard::new();
    let engine = SyncEngine::connect(ConnectOptions {
        paths,
        config,
        clipboard: clipboard.clone(),
        no_proxy: true,
    })
    .await
    .unwrap();
    let history = engine.history();
    Peer {
        engine,
        clipboard,
        history,
        _temp: temp,
    }
}

#[tokio::test]
#[ignore = "需要运行官方 SyncClipboard 服务端并设置 SYNC_OFFICIAL_* 环境变量"]
async fn official_server_interop() {
    let url = std::env::var("SYNC_OFFICIAL_URL").expect("缺少 SYNC_OFFICIAL_URL");
    let user = std::env::var("SYNC_OFFICIAL_USER").expect("缺少 SYNC_OFFICIAL_USER");
    let password = std::env::var("SYNC_OFFICIAL_PASSWORD").expect("缺少 SYNC_OFFICIAL_PASSWORD");

    let mut alice = peer(&url, &user, &password).await;
    let mut bob = peer(&url, &user, &password).await;

    // 文本。
    alice
        .clipboard
        .set(ClipboardSnapshot::Text("official-interop".into()));
    alice.engine.push_clipboard(false).await.unwrap().unwrap();
    assert!(bob.engine.pull_remote(false).await.unwrap());
    assert_eq!(
        bob.clipboard.snapshot(),
        ClipboardSnapshot::Text("official-interop".into())
    );

    // 长文本附加文件。
    let long = "长".repeat(6000);
    alice.clipboard.set(ClipboardSnapshot::Text(long.clone()));
    alice.engine.push_clipboard(false).await.unwrap();
    assert!(bob.engine.pull_remote(false).await.unwrap());
    match bob.clipboard.snapshot() {
        ClipboardSnapshot::Text(text) => assert_eq!(text, long),
        other => panic!("期望长文本: {other:?}"),
    }

    // 图片。
    let rgba = vec![
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
    ];
    alice.clipboard.set(ClipboardSnapshot::Image {
        rgba: rgba.clone(),
        width: 2,
        height: 2,
    });
    alice.engine.push_clipboard(false).await.unwrap();
    assert!(bob.engine.pull_remote(false).await.unwrap());
    match bob.clipboard.snapshot() {
        ClipboardSnapshot::Image {
            rgba: received,
            width,
            height,
        } => {
            assert_eq!((width, height), (2, 2));
            assert_eq!(received, rgba);
        }
        other => panic!("期望图片: {other:?}"),
    }

    // 单文件。
    let source = tempfile::tempdir().unwrap();
    let file = source.path().join("interop.bin");
    std::fs::write(&file, b"official-file").unwrap();
    alice.clipboard.set(ClipboardSnapshot::Files(vec![file]));
    alice.engine.push_clipboard(false).await.unwrap();
    assert!(bob.engine.pull_remote(false).await.unwrap());
    match bob.clipboard.snapshot() {
        ClipboardSnapshot::Files(files) => {
            assert_eq!(std::fs::read(&files[0]).unwrap(), b"official-file")
        }
        other => panic!("期望文件: {other:?}"),
    }

    // 多文件组。
    let group = source.path().join("group");
    std::fs::create_dir_all(group.join("sub")).unwrap();
    std::fs::write(group.join("a.txt"), b"a").unwrap();
    std::fs::write(group.join("sub/b.txt"), b"b").unwrap();
    alice.clipboard.set(ClipboardSnapshot::Files(vec![group]));
    alice.engine.push_clipboard(false).await.unwrap();
    assert!(bob.engine.pull_remote(false).await.unwrap());
    match bob.clipboard.snapshot() {
        ClipboardSnapshot::Files(files) => {
            assert_eq!(std::fs::read(files[0].join("a.txt")).unwrap(), b"a");
            assert_eq!(std::fs::read(files[0].join("sub/b.txt")).unwrap(), b"b");
        }
        other => panic!("期望多文件组: {other:?}"),
    }

    // 历史元数据。
    let text_hash = hash::sha256_text_upper("official-interop");
    let update = syncclipboard::core::model::HistoryRecordUpdateDto {
        tags: Some(vec!["interop".into()]),
        title: Some("official".into()),
        starred: Some(true),
        ..Default::default()
    };
    alice
        .history
        .mark_dirty(update, ProfileType::Text, &text_hash)
        .unwrap()
        .unwrap();
    alice.engine.flush_dirty_history().await.unwrap();
    bob.engine.sync_history().await.unwrap();
    let record = bob
        .history
        .get(ProfileType::Text, &text_hash)
        .unwrap()
        .unwrap();
    assert_eq!(record.title.as_deref(), Some("official"));
    assert!(record.starred);

    // SignalR：Bob 订阅后，Alice 推送新内容应收到通知。
    let subscription = bob
        .engine
        .connect_signalr()
        .await
        .expect("SignalR 仅官方服务端支持");
    let mut receiver = subscription.resubscribe();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut connected = false;
    while !connected {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, receiver.recv()).await {
            Ok(Ok(RemoteEvent::Connected)) => connected = true,
            Ok(Ok(RemoteEvent::Disconnected(reason))) => panic!("SignalR 失败: {reason}"),
            Ok(Ok(_)) => {}
            Ok(Err(error)) => panic!("事件通道错误: {error}"),
            Err(_) => panic!("等待 SignalR 连接超时"),
        }
    }
    alice
        .clipboard
        .set(ClipboardSnapshot::Text("signal-after-interop".into()));
    alice.engine.push_clipboard(false).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, receiver.recv()).await {
            Ok(Ok(RemoteEvent::ProfileChanged(dto))) => {
                assert_eq!(dto.text, "signal-after-interop");
                break;
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => panic!("事件通道错误: {error}"),
            Err(_) => panic!("等待 SignalR 推送超时"),
        }
    }

    // 查询与统计接口。
    let records = alice
        .engine
        .list_history(&HistoryQueryDto {
            search_text: Some("interop".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!records.is_empty());

    let _ = PathBuf::new();
}
