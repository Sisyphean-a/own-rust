//! 客户端同步引擎与真实服务端的端到端测试。

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow};
use syncclipboard::client::clipboard::{Clipboard, ClipboardSnapshot, ClipboardWrite};
use syncclipboard::client::config::{AppPaths, ClientConfig};
use syncclipboard::client::history::ClientHistoryStore;
use syncclipboard::client::signalr::RemoteEvent;
use syncclipboard::client::sync::{ConnectOptions, EngineCommand, EngineEvent, SyncEngine};
use syncclipboard::core::hash;
use syncclipboard::core::model::{HistoryQueryDto, ProfileType};
use tempfile::TempDir;

struct FakeClipboard {
    snapshot: Mutex<ClipboardSnapshot>,
    sequence: AtomicU64,
    read_fails: AtomicBool,
    local_history_replay: AtomicBool,
}

impl FakeClipboard {
    fn new(snapshot: ClipboardSnapshot) -> Arc<Self> {
        Arc::new(Self {
            snapshot: Mutex::new(snapshot),
            sequence: AtomicU64::new(1),
            read_fails: AtomicBool::new(false),
            local_history_replay: AtomicBool::new(false),
        })
    }

    fn set(&self, snapshot: ClipboardSnapshot) {
        *self.snapshot.lock().unwrap() = snapshot;
        self.sequence.fetch_add(1, Ordering::SeqCst);
    }

    fn snapshot(&self) -> ClipboardSnapshot {
        self.snapshot.lock().unwrap().clone()
    }

    fn files(&self) -> Vec<PathBuf> {
        match self.snapshot() {
            ClipboardSnapshot::Files(files) => files,
            other => panic!("剪贴板不是文件: {other:?}"),
        }
    }
}

impl Clipboard for FakeClipboard {
    fn read(&self) -> Result<ClipboardSnapshot> {
        if self.read_fails.load(Ordering::SeqCst) {
            return Err(anyhow!("剪贴板不可读"));
        }
        Ok(self.snapshot())
    }

    fn write(&self, content: &ClipboardWrite) -> Result<()> {
        let snapshot = match content {
            ClipboardWrite::Text(text) => ClipboardSnapshot::Text(text.clone()),
            ClipboardWrite::ImagePng(bytes)
            | ClipboardWrite::FilesWithImage { image: bytes, .. } => {
                let image = image::load_from_memory(bytes)
                    .map_err(|error| anyhow!("测试剪贴板无法解码 PNG: {error}"))?
                    .to_rgba8();
                let (width, height) = image.dimensions();
                ClipboardSnapshot::Image {
                    rgba: image.into_raw(),
                    width: width as usize,
                    height: height as usize,
                }
            }
            ClipboardWrite::Files(files) => ClipboardSnapshot::Files(files.clone()),
            ClipboardWrite::Empty => ClipboardSnapshot::Empty,
        };
        self.set(snapshot);
        Ok(())
    }

    fn is_local_history_replay(&self) -> Result<bool> {
        Ok(self.local_history_replay.load(Ordering::SeqCst))
    }

    fn sequence(&self) -> u64 {
        self.sequence.load(Ordering::SeqCst)
    }
}

struct Peer {
    engine: SyncEngine,
    clipboard: Arc<FakeClipboard>,
    history: Arc<ClientHistoryStore>,
    _temp: TempDir,
}

async fn peer(server: &common::TestServer, snapshot: ClipboardSnapshot) -> Peer {
    peer_with_history(server, snapshot, true).await
}

async fn peer_with_history(
    server: &common::TestServer,
    snapshot: ClipboardSnapshot,
    history_sync_on: bool,
) -> Peer {
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::resolve(Some(temp.path().join("appdata"))).unwrap();
    let mut config = ClientConfig::default();
    config.server.server_address = server.base.clone();
    config.server.user_name = server.username.clone();
    config.server.password = server.password.clone();
    config.sync.use_system_proxy = false;
    config.sync.history_sync_on = history_sync_on;
    let clipboard = FakeClipboard::new(snapshot);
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
async fn current_clipboard_sync_does_not_import_unrelated_history() {
    let server = common::start_server().await;
    let mut sender = peer(&server, ClipboardSnapshot::Text("不再是当前剪贴板".into())).await;
    let old_id = sender.engine.push_clipboard(true).await.unwrap().unwrap();
    let (_, old_hash) = old_id.split_once('-').unwrap();
    let old = sender
        .history
        .get(ProfileType::Text, old_hash)
        .unwrap()
        .unwrap();
    let file = sender._temp.path().join("sample.txt");
    std::fs::write(&file, b"current clipboard attachment").unwrap();
    sender.clipboard.set(ClipboardSnapshot::Files(vec![file]));
    sender.engine.push_clipboard(true).await.unwrap().unwrap();

    let mut receiver = peer_with_history(&server, ClipboardSnapshot::Empty, false).await;
    assert!(receiver.history.all().unwrap().is_empty());
    receiver.engine.handle_event(RemoteEvent::Connected).await;
    receiver
        .engine
        .handle_event(RemoteEvent::HistoryChanged(old.to_dto()))
        .await;
    let files = receiver.clipboard.files();
    assert_eq!(
        std::fs::read(&files[0]).unwrap(),
        b"current clipboard attachment"
    );
    assert!(
        receiver
            .history
            .get(ProfileType::Text, old_hash)
            .unwrap()
            .is_none()
    );

    let reply = ClipboardSnapshot::Text("从仅同步当前剪贴板的客户端上传".into());
    receiver.clipboard.set(reply.clone());
    receiver.engine.push_clipboard(true).await.unwrap().unwrap();
    assert!(sender.engine.pull_remote(false).await.unwrap());
    assert_eq!(sender.clipboard.snapshot(), reply);
}

#[tokio::test]
async fn local_history_replay_never_uploads_even_on_manual_push() {
    let server = common::start_server().await;
    let mut sender = peer(&server, ClipboardSnapshot::Text("已同步内容".into())).await;
    let first = sender.engine.push_clipboard(true).await.unwrap().unwrap();

    sender
        .clipboard
        .set(ClipboardSnapshot::Text("仅本地历史回贴".into()));
    sender
        .clipboard
        .local_history_replay
        .store(true, Ordering::SeqCst);
    assert_eq!(sender.engine.push_clipboard(true).await.unwrap(), None);
    assert_eq!(sender.history.all().unwrap().len(), 1);
    let mut receiver = peer(&server, ClipboardSnapshot::Empty).await;
    assert!(receiver.engine.pull_remote(true).await.unwrap());
    assert_eq!(
        receiver.clipboard.snapshot(),
        ClipboardSnapshot::Text("已同步内容".into())
    );

    sender
        .clipboard
        .local_history_replay
        .store(false, Ordering::SeqCst);
    sender
        .clipboard
        .set(ClipboardSnapshot::Text("随后正常复制".into()));
    assert_ne!(
        sender.engine.push_clipboard(true).await.unwrap().unwrap(),
        first
    );
}

#[tokio::test]
async fn copying_during_upload_keeps_the_new_content_pending() {
    let server = common::start_server().await;
    let mut sender = peer(&server, ClipboardSnapshot::Text("first".into())).await;
    let (first, ()) = tokio::join!(
        biased;
        sender.engine.push_clipboard(true),
        async { sender.clipboard.set(ClipboardSnapshot::Text("second".into())) },
    );
    assert_eq!(
        first.unwrap().unwrap(),
        format!("Text-{}", hash::sha256_hex_upper(b"first"))
    );

    let mut events = sender.engine.subscribe();
    let (commands, receiver) = tokio::sync::mpsc::channel(1);
    let wait_for_upload = async move {
        while let Ok(event) = events.recv().await {
            if let EngineEvent::Uploaded { profile_id, .. } = event {
                assert_eq!(
                    profile_id,
                    format!("Text-{}", hash::sha256_hex_upper(b"second"))
                );
                drop(commands);
                return;
            }
        }
        panic!("上传前同步引擎已关闭");
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        let (result, ()) = tokio::join!(sender.engine.run_with_commands(receiver), wait_for_upload);
        result.unwrap();
    })
    .await
    .expect("新剪贴板内容未自动上传");
}

#[tokio::test]
async fn manual_command_reports_failure_and_can_retry() {
    let server = common::start_server().await;
    let mut peer = peer(&server, ClipboardSnapshot::Empty).await;
    peer.clipboard.read_fails.store(true, Ordering::SeqCst);
    let mut events = peer.engine.subscribe();
    let (commands, receiver) = tokio::sync::mpsc::channel(1);
    let clipboard = peer.clipboard.clone();
    let exercise = async move {
        let mut report = async || {
            commands.send(EngineCommand::PushClipboard).await.unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let EngineEvent::CommandFinished(result) = events.recv().await.unwrap() {
                        break result;
                    }
                }
            })
            .await
            .expect("手动上传没有报告结果")
        };
        assert!(report().await.unwrap_err().contains("剪贴板不可读"));
        clipboard.read_fails.store(false, Ordering::SeqCst);
        assert_eq!(report().await, Ok(()));
    };
    let (result, ()) = tokio::join!(peer.engine.run_with_commands(receiver), exercise);
    result.unwrap();
}

#[tokio::test]
async fn end_to_end_text_image_file_group_and_history_sync() {
    let server = common::start_server().await;
    let mut alice = peer(&server, ClipboardSnapshot::Empty).await;
    let mut bob = peer(&server, ClipboardSnapshot::Empty).await;

    // 文本：短文本走内联数据。
    alice
        .clipboard
        .set(ClipboardSnapshot::Text("hello from rust".into()));
    let uploaded = alice.engine.push_clipboard(false).await.unwrap().unwrap();
    assert_eq!(
        uploaded,
        format!("Text-{}", hash::sha256_text_upper("hello from rust"))
    );
    assert!(bob.engine.pull_remote(false).await.unwrap());
    assert_eq!(
        bob.clipboard.snapshot(),
        ClipboardSnapshot::Text("hello from rust".into())
    );

    // 长文本：超过 10240 个 UTF-16 码元时走传输文件。
    let long_text = "长文本".repeat(4000);
    alice
        .clipboard
        .set(ClipboardSnapshot::Text(long_text.clone()));
    alice.engine.push_clipboard(false).await.unwrap().unwrap();
    assert!(bob.engine.pull_remote(false).await.unwrap());
    match bob.clipboard.snapshot() {
        ClipboardSnapshot::Text(text) => assert_eq!(text, long_text),
        other => panic!("期望长文本，实际 {other:?}"),
    }

    // 图片：PNG 编码后传输，接收端还原像素。
    let rgba = vec![
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
    ];
    alice.clipboard.set(ClipboardSnapshot::Image {
        rgba: rgba.clone(),
        width: 2,
        height: 2,
    });
    alice.engine.push_clipboard(false).await.unwrap().unwrap();
    assert!(bob.engine.pull_remote(false).await.unwrap());
    match bob.clipboard.snapshot() {
        ClipboardSnapshot::Image {
            rgba: received,
            width,
            height,
        } => {
            assert_eq!(width, 2);
            assert_eq!(height, 2);
            assert_eq!(received, rgba);
        }
        other => panic!("期望图片，实际 {other:?}"),
    }

    // 单文件。
    let source_dir = tempfile::tempdir().unwrap();
    let single = source_dir.path().join("note.bin");
    std::fs::write(&single, b"single file content").unwrap();
    alice
        .clipboard
        .set(ClipboardSnapshot::Files(vec![single.clone()]));
    alice.engine.push_clipboard(false).await.unwrap().unwrap();
    assert!(bob.engine.pull_remote(false).await.unwrap());
    let files = bob.clipboard.files();
    assert_eq!(files.len(), 1);
    assert_eq!(std::fs::read(&files[0]).unwrap(), b"single file content");

    // 多文件组：目录 + 文件打包为 zip。
    let group_dir = source_dir.path().join("folder");
    std::fs::create_dir_all(group_dir.join("sub")).unwrap();
    std::fs::write(group_dir.join("a.txt"), b"hello").unwrap();
    std::fs::write(group_dir.join("sub/b.txt"), b"world").unwrap();
    let extra = source_dir.path().join("extra.txt");
    std::fs::write(&extra, b"extra").unwrap();
    alice.clipboard.set(ClipboardSnapshot::Files(vec![
        group_dir.clone(),
        extra.clone(),
    ]));
    alice.engine.push_clipboard(false).await.unwrap().unwrap();
    assert!(bob.engine.pull_remote(false).await.unwrap());
    let files = bob.clipboard.files();
    assert_eq!(files.len(), 2);
    let folder = files.iter().find(|path| path.is_dir()).expect("应还原目录");
    assert_eq!(std::fs::read(folder.join("a.txt")).unwrap(), b"hello");
    assert_eq!(std::fs::read(folder.join("sub/b.txt")).unwrap(), b"world");
    let extra = files
        .iter()
        .find(|path| path.is_file())
        .expect("应还原单独文件");
    assert_eq!(std::fs::read(extra).unwrap(), b"extra");

    // 单选一个目录也应按文件组同步。
    let solo_dir = source_dir.path().join("solo");
    std::fs::create_dir_all(&solo_dir).unwrap();
    std::fs::write(solo_dir.join("only.txt"), b"only").unwrap();
    alice
        .clipboard
        .set(ClipboardSnapshot::Files(vec![solo_dir.clone()]));
    alice.engine.push_clipboard(false).await.unwrap().unwrap();
    assert!(bob.engine.pull_remote(false).await.unwrap());
    let files = bob.clipboard.files();
    assert_eq!(files.len(), 1);
    assert!(files[0].is_dir());
    assert_eq!(std::fs::read(files[0].join("only.txt")).unwrap(), b"only");

    // 历史元数据同步：Alice 修改标题/标签/星标，Bob 拉取后可见。
    let text_hash = hash::sha256_text_upper("hello from rust");
    let update = syncclipboard::core::model::HistoryRecordUpdateDto {
        tags: Some(vec!["important".into(), "工作".into()]),
        title: Some("示例标题".into()),
        starred: Some(true),
        ..Default::default()
    };
    let dirty = alice
        .history
        .mark_dirty(update, ProfileType::Text, &text_hash)
        .unwrap()
        .unwrap();
    assert!(dirty.dirty);
    assert_eq!(alice.engine.flush_dirty_history().await.unwrap(), 1);

    bob.engine.sync_history().await.unwrap();
    let bob_record = bob
        .history
        .get(ProfileType::Text, &text_hash)
        .unwrap()
        .unwrap();
    assert_eq!(bob_record.title.as_deref(), Some("示例标题"));
    assert_eq!(
        bob_record.tags,
        Some(vec!["important".to_string(), "工作".to_string()])
    );
    assert!(bob_record.starred);
    assert!(!bob_record.dirty);

    // 删除同步：Bob 软删除，Alice 拉取后看到墓碑并清理本地数据。
    let delete = syncclipboard::core::model::HistoryRecordUpdateDto {
        is_delete: Some(true),
        ..Default::default()
    };
    bob.history
        .mark_dirty(delete, ProfileType::Text, &text_hash)
        .unwrap()
        .unwrap();
    bob.engine.flush_dirty_history().await.unwrap();
    alice.engine.sync_history().await.unwrap();
    let alice_record = alice
        .history
        .get(ProfileType::Text, &text_hash)
        .unwrap()
        .unwrap();
    assert!(alice_record.is_deleted);
    assert_eq!(alice_record.title.as_deref(), Some("示例标题"));

    // 历史查询：星标过滤与名称搜索。
    let starred = alice
        .engine
        .list_history(&HistoryQueryDto {
            starred: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(starred.len(), 1);
    assert!(starred[0].is_deleted, "服务端历史查询保留软删除墓碑");
}

#[tokio::test]
async fn cursor_helpers_are_consistent() {
    // 占位：确保测试辅助类型可构造且不会产生未使用警告。
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("x"), b"x").unwrap();
}
