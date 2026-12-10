//! SignalR JSON 协议客户端。接收服务端推送的 profile 与历史变更。

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio_tungstenite::Connector;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::client::api::OfficialClient;
use crate::core::model::{HistoryRecordDto, ProfileDto};

const RECORD_SEPARATOR: char = '\u{1e}';

#[derive(Clone, Debug)]
pub enum RemoteEvent {
    ProfileChanged(ProfileDto),
    HistoryChanged(HistoryRecordDto),
    Connected,
    Disconnected(String),
}

pub struct SignalRSubscription {
    pub receiver: broadcast::Receiver<RemoteEvent>,
    handle: JoinHandle<()>,
}

impl SignalRSubscription {
    pub fn abort(&self) {
        self.handle.abort();
    }

    pub fn resubscribe(&self) -> broadcast::Receiver<RemoteEvent> {
        self.receiver.resubscribe()
    }
}

impl Drop for SignalRSubscription {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

pub fn subscribe(client: OfficialClient) -> SignalRSubscription {
    let (sender, receiver) = broadcast::channel(256);
    let handle = tokio::spawn(async move {
        run_loop(client, sender).await;
    });
    SignalRSubscription { receiver, handle }
}

async fn run_loop(client: OfficialClient, sender: broadcast::Sender<RemoteEvent>) {
    let mut backoff = Duration::from_secs(1);
    loop {
        match connect_once(&client, &sender).await {
            Ok(()) => {
                backoff = Duration::from_secs(1);
            }
            Err(error) => {
                let _ = sender.send(RemoteEvent::Disconnected(format!("{error:#}")));
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

fn build_websocket_connector(ignore_certificate_errors: bool) -> Result<Connector> {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let builder = rustls::ClientConfig::builder().with_root_certificates(roots);
    let mut config = builder.with_no_client_auth();
    if ignore_certificate_errors {
        config
            .dangerous()
            .set_certificate_verifier(std::sync::Arc::new(NoCertificateVerification::new()));
    }
    Ok(Connector::Rustls(std::sync::Arc::new(config)))
}

#[derive(Debug)]
struct NoCertificateVerification {
    provider: std::sync::Arc<rustls::crypto::CryptoProvider>,
}

impl NoCertificateVerification {
    fn new() -> Self {
        #[allow(deprecated)]
        let provider = rustls::crypto::CryptoProvider::get_default()
            .cloned()
            .unwrap_or_else(|| std::sync::Arc::new(rustls::crypto::ring::default_provider()));
        Self { provider }
    }
}

impl rustls::client::danger::ServerCertVerifier for NoCertificateVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

async fn connect_once(
    client: &OfficialClient,
    sender: &broadcast::Sender<RemoteEvent>,
) -> Result<()> {
    // rustls 需要进程级加密提供者；已有提供者时保持不动。
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    }

    let token = client
        .negotiate_signalr()
        .await
        .map_err(|error| anyhow!("SignalR negotiate 失败: {error}"))?;
    let url = client
        .signalr_websocket_url(&token)
        .map_err(|error| anyhow!("SignalR 地址失败: {error}"))?;

    let mut request = url
        .as_str()
        .into_client_request()
        .context("无法构造 WebSocket 请求")?;
    request.headers_mut().insert(
        "Authorization",
        client
            .authorization_header()
            .to_str()
            .context("认证头无效")?
            .parse()
            .context("认证头无效")?,
    );

    let connector = build_websocket_connector(client.ignore_certificate_errors())
        .context("SignalR TLS 配置失败")?;
    let (mut socket, _) =
        tokio_tungstenite::connect_async_tls_with_config(request, None, false, Some(connector))
            .await
            .context("SignalR WebSocket 连接失败")?;

    socket
        .send(Message::Text(
            format!("{{\"protocol\":\"json\",\"version\":1}}{RECORD_SEPARATOR}").into(),
        ))
        .await
        .context("SignalR 握手发送失败")?;

    let handshake = tokio::time::timeout(Duration::from_secs(15), socket.next())
        .await
        .context("SignalR 握手超时")?
        .ok_or_else(|| anyhow!("SignalR 握手前连接关闭"))??;
    let handshake_text = match handshake {
        Message::Text(text) => text.to_string(),
        Message::Close(frame) => {
            return Err(anyhow!("SignalR 握手失败: {frame:?}"));
        }
        _ => return Err(anyhow!("SignalR 握手返回了非文本帧")),
    };
    for frame in handshake_text.split(RECORD_SEPARATOR) {
        if frame.trim().is_empty() {
            continue;
        }
        let value: serde_json::Value =
            serde_json::from_str(frame).context("SignalR 握手响应无效")?;
        if let Some(error) = value.get("error").and_then(serde_json::Value::as_str) {
            return Err(anyhow!("SignalR 握手被拒绝: {error}"));
        }
    }

    let _ = sender.send(RemoteEvent::Connected);
    let mut ping = tokio::time::interval(Duration::from_secs(15));
    ping.tick().await;

    loop {
        tokio::select! {
            incoming = socket.next() => {
                let Some(message) = incoming else {
                    break;
                };
                let message = message.context("SignalR 读取失败")?;
                match message {
                    Message::Text(text) => {
                        for frame in text.split(RECORD_SEPARATOR) {
                            if frame.trim().is_empty() {
                                continue;
                            }
                            let Ok(value) = serde_json::from_str::<serde_json::Value>(frame) else {
                                continue;
                            };
                            match value.get("type").and_then(serde_json::Value::as_i64) {
                                Some(1) => {
                                    let target = value
                                        .get("target")
                                        .and_then(serde_json::Value::as_str)
                                        .unwrap_or_default();
                                    let argument = value
                                        .get("arguments")
                                        .and_then(serde_json::Value::as_array)
                                        .and_then(|arguments| arguments.first());
                                    match target {
                                        "RemoteProfileChanged" => {
                                            if let Some(argument) = argument
                                                && let Ok(dto) =
                                                    serde_json::from_value::<ProfileDto>(argument.clone())
                                                {
                                                    let _ = sender.send(RemoteEvent::ProfileChanged(dto));
                                                }
                                        }
                                        "RemoteHistoryChanged" => {
                                            if let Some(argument) = argument
                                                && let Ok(dto) =
                                                    serde_json::from_value::<HistoryRecordDto>(argument.clone())
                                                {
                                                    let _ = sender.send(RemoteEvent::HistoryChanged(dto));
                                                }
                                        }
                                        _ => {}
                                    }
                                }
                                Some(7) => {
                                    return Ok(());
                                }
                                _ => {}
                            }
                        }
                    }
                    Message::Close(_) => break,
                    Message::Ping(payload) => {
                        let _ = socket.send(Message::Pong(payload)).await;
                    }
                    _ => {}
                }
            }
            _ = ping.tick() => {
                socket
                    .send(Message::Text(format!("{{\"type\":6}}{RECORD_SEPARATOR}").into()))
                    .await
                    .context("SignalR 心跳发送失败")?;
            }
        }
    }
    Ok(())
}
