//! SignalR JSON 协议服务端实现。
//!
//! 官方客户端仅订阅 `RemoteProfileChanged` 与 `RemoteHistoryChanged`，因此
//! 服务端需要支持 negotiate、WebSocket 升级、握手和 JSON 调用消息。

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, interval_at, timeout};

use crate::server::state::{ServerEvent, ServerState};

const RECORD_SEPARATOR: char = '\u{1e}';

pub fn router() -> Router<Arc<ServerState>> {
    Router::new()
        .route("/SyncClipboardHub", get(hub_socket))
        .route("/SyncClipboardHub/negotiate", any(negotiate))
}

#[derive(Debug, Deserialize, Default)]
struct NegotiateQuery {
    #[serde(rename = "negotiateVersion")]
    negotiate_version: Option<i32>,
}

async fn negotiate(Query(query): Query<NegotiateQuery>) -> Response {
    let connection_id = uuid::Uuid::new_v4().to_string();
    let mut payload = json!({
        "connectionId": connection_id,
        "availableTransports": [
            {
                "transport": "WebSockets",
                "transferFormats": ["Text", "Binary"]
            }
        ]
    });
    if query.negotiate_version.unwrap_or(0) > 0 {
        payload["negotiateVersion"] = json!(query.negotiate_version.unwrap_or(1));
        payload["connectionToken"] = json!(connection_id);
    }
    axum::Json(payload).into_response()
}

async fn hub_socket(ws: WebSocketUpgrade, State(state): State<Arc<ServerState>>) -> Response {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(mut socket: WebSocket, state: Arc<ServerState>) {
    // 握手必须在 30 秒内完成。
    let handshake = timeout(Duration::from_secs(30), socket.recv()).await;
    let Ok(Some(Ok(Message::Text(text)))) = handshake else {
        return;
    };
    let Ok(payload) = serde_json::from_str::<Value>(text.trim_end_matches(RECORD_SEPARATOR)) else {
        return;
    };
    if payload.get("protocol").and_then(Value::as_str) != Some("json") {
        let _ = socket
            .send(Message::Text(
                format!("{{\"error\":\"Only the JSON protocol is supported.\"}}{RECORD_SEPARATOR}")
                    .into(),
            ))
            .await;
        return;
    }
    if socket
        .send(Message::Text(format!("{{}}{RECORD_SEPARATOR}").into()))
        .await
        .is_err()
    {
        return;
    }

    let mut events = state.events.subscribe();
    let mut ping_timer = interval_at(
        Instant::now() + Duration::from_secs(15),
        Duration::from_secs(15),
    );

    loop {
        tokio::select! {
            event = events.recv() => {
                match event {
                    Ok(event) => {
                        let message = match event {
                            ServerEvent::ProfileChanged(dto) => json!({
                                "type": 1,
                                "target": "RemoteProfileChanged",
                                "arguments": [dto],
                            }),
                            ServerEvent::HistoryChanged(dto) => json!({
                                "type": 1,
                                "target": "RemoteHistoryChanged",
                                "arguments": [dto],
                            }),
                        };
                        let text = format!("{}{}", serde_json::to_string(&message).unwrap_or_default(), RECORD_SEPARATOR);
                        if socket.send(Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        for frame in text.split(RECORD_SEPARATOR) {
                            if frame.trim().is_empty() {
                                continue;
                            }
                            let Ok(value) = serde_json::from_str::<Value>(frame) else {
                                continue;
                            };
                            match value.get("type").and_then(Value::as_i64) {
                                // Close
                                Some(7) => return,
                                // Ping：不回应，保持连接
                                Some(6) => {}
                                // Invocation：hub 没有可调用的方法
                                Some(1) => {
                                    let invocation_id = value.get("invocationId").and_then(Value::as_str);
                                    if let Some(invocation_id) = invocation_id {
                                        let completion = json!({
                                            "type": 3,
                                            "invocationId": invocation_id,
                                            "error": "Unknown hub method.",
                                        });
                                        let text = format!("{}{}", completion, RECORD_SEPARATOR);
                                        if socket.send(Message::Text(text.into())).await.is_err() {
                                            return;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
            _ = ping_timer.tick() => {
                if socket
                    .send(Message::Text(format!("{{\"type\":6}}{RECORD_SEPARATOR}").into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }
    }
}
