//! SignalR JSON 协议与推送测试。

mod common;

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use syncclipboard::core::hash;
use syncclipboard::core::model::{ProfileDto, ProfileType};

const RS: char = '\u{1e}';

async fn read_invocations(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    target: &str,
) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let message = tokio::time::timeout(remaining, socket.next())
            .await
            .expect("等待 SignalR 推送超时")
            .expect("SignalR 连接提前关闭")
            .expect("SignalR 读取失败");
        let Message::Text(text) = message else {
            continue;
        };
        for frame in text.split(RS) {
            if frame.trim().is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(frame).unwrap();
            if value.get("type").and_then(Value::as_i64) == Some(1)
                && value.get("target").and_then(Value::as_str) == Some(target)
            {
                return value;
            }
        }
    }
}

#[tokio::test]
async fn negotiate_websocket_and_receive_profile_changes() {
    let server = common::start_server().await;
    let client = common::http_client();

    let response = client
        .post(format!(
            "{}/SyncClipboardHub/negotiate?negotiateVersion=1",
            server.base
        ))
        .header(
            reqwest::header::AUTHORIZATION,
            common::basic_auth(&server.username, &server.password),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let negotiate: Value = response.json().await.unwrap();
    assert_eq!(negotiate["negotiateVersion"], 1);
    assert_eq!(
        negotiate["availableTransports"][0]["transport"],
        "WebSockets"
    );
    let token = negotiate["connectionToken"].as_str().unwrap();

    let url = format!("ws://{}/SyncClipboardHub?id={token}", server.host);
    let mut request = url.into_client_request().unwrap();
    request.headers_mut().insert(
        "Authorization",
        common::basic_auth(&server.username, &server.password)
            .parse()
            .unwrap(),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket
        .send(Message::Text(
            format!("{{\"protocol\":\"json\",\"version\":1}}{RS}").into(),
        ))
        .await
        .unwrap();
    let handshake = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let Message::Text(handshake) = handshake else {
        panic!("握手不是文本帧");
    };
    assert_eq!(handshake.to_string().trim_end_matches(RS), "{}");

    let text = "signalr-hello";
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

    let invocation = read_invocations(&mut socket, "RemoteProfileChanged").await;
    assert_eq!(invocation["arguments"][0]["hash"], profile_hash);
    assert_eq!(invocation["arguments"][0]["type"], "Text");

    // 历史通知使用同一个 hub。
    let history_form = reqwest::multipart::Form::new()
        .text("hash", hash::sha256_text_upper("history"))
        .text("type", "Text")
        .text("text", "history")
        .text("size", "7")
        .text("hasData", "False");
    let response = common::http_client()
        .post(format!("{}/api/history", server.base))
        .header(
            reqwest::header::AUTHORIZATION,
            common::basic_auth(&server.username, &server.password),
        )
        .multipart(history_form)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let invocation = read_invocations(&mut socket, "RemoteHistoryChanged").await;
    assert_eq!(invocation["arguments"][0]["text"], "history");
}
