//! SignalR 客户端订阅与断线重连基础验证。

mod common;

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use syncclipboard::client::clipboard::{Clipboard, ClipboardSnapshot, ClipboardWrite};
use syncclipboard::client::config::{AppPaths, ClientConfig};
use syncclipboard::client::signalr::RemoteEvent;
use syncclipboard::client::sync::{ConnectOptions, SyncEngine};
use syncclipboard::core::hash;
use syncclipboard::core::model::{ProfileDto, ProfileType};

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

async fn wait_for_event(
    receiver: &mut tokio::sync::broadcast::Receiver<RemoteEvent>,
    predicate: impl Fn(&RemoteEvent) -> bool,
) -> RemoteEvent {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let event = tokio::time::timeout(remaining, receiver.recv())
            .await
            .expect("等待 SignalR 客户端事件超时")
            .expect("SignalR 客户端事件通道关闭");
        if predicate(&event) {
            return event;
        }
    }
}

#[tokio::test]
async fn client_receives_profile_and_history_push() {
    let server = common::start_server().await;
    let temp = tempfile::tempdir().unwrap();
    let paths = AppPaths::resolve(Some(temp.path().join("appdata"))).unwrap();
    let mut config = ClientConfig::default();
    config.server.server_address = server.base.clone();
    config.server.user_name = server.username.clone();
    config.server.password = server.password.clone();
    let engine = SyncEngine::connect(ConnectOptions {
        paths,
        config,
        clipboard: Arc::new(EmptyClipboard),
        no_proxy: true,
    })
    .await
    .unwrap();
    let subscription = engine
        .connect_signalr()
        .await
        .expect("SignalR 仅官方服务端支持");
    let mut receiver = subscription.resubscribe();

    let mut connected = false;
    while !connected {
        match wait_for_event(&mut receiver, |event| {
            matches!(event, RemoteEvent::Connected | RemoteEvent::Disconnected(_))
        })
        .await
        {
            RemoteEvent::Connected => connected = true,
            RemoteEvent::Disconnected(reason) => panic!("SignalR 连接失败: {reason}"),
            _ => {}
        }
    }

    let text = "pushed-via-signalr";
    let profile_hash = hash::sha256_text_upper(text);
    let dto = ProfileDto {
        profile_type: ProfileType::Text,
        hash: profile_hash.clone(),
        text: text.into(),
        has_data: false,
        size: Some(text.len() as i64),
        ..Default::default()
    };
    let response = common::http_client()
        .put(format!("{}/SyncClipboard.json", server.base))
        .header(
            reqwest::header::AUTHORIZATION,
            common::basic_auth(&server.username, &server.password),
        )
        .json(&dto)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    match wait_for_event(&mut receiver, |event| {
        matches!(event, RemoteEvent::ProfileChanged(_))
    })
    .await
    {
        RemoteEvent::ProfileChanged(dto) => {
            assert_eq!(dto.hash, profile_hash);
            assert_eq!(dto.text, text);
        }
        _ => unreachable!(),
    }

    let form = reqwest::multipart::Form::new()
        .text("hash", hash::sha256_text_upper("history-event"))
        .text("type", "Text")
        .text("text", "history-event")
        .text("size", "13")
        .text("hasData", "False");
    let response = common::http_client()
        .post(format!("{}/api/history", server.base))
        .header(
            reqwest::header::AUTHORIZATION,
            common::basic_auth(&server.username, &server.password),
        )
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    match wait_for_event(&mut receiver, |event| {
        matches!(event, RemoteEvent::HistoryChanged(_))
    })
    .await
    {
        RemoteEvent::HistoryChanged(dto) => assert_eq!(dto.text, "history-event"),
        _ => unreachable!(),
    }
}
