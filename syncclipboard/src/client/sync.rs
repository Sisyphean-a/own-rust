//! 剪贴板同步引擎。

mod clipboard;
mod history;
mod pull;
mod push;
mod run;

use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use tokio::sync::{broadcast, mpsc};

use crate::client::clipboard::Clipboard;
use crate::client::config::{AppPaths, ClientConfig};
use crate::client::history::{ClientHistoryStore, LocalRecord};
use crate::client::remote::RemoteClient;
use crate::core::model::{HistoryQueryDto, ProfileType, ServerCapabilitiesDto};

// 文本按完整内容统计字符，不能把预览前缀或协议中的 UTF-16 长度当成字符数。
fn transfer_amount(profile: &crate::core::profile::Profile) -> Option<u64> {
    use crate::core::profile::Profile;
    match profile {
        Profile::Text(text) => {
            let content = if text.has_data {
                text.full_text.as_ref()?
            } else {
                &text.text
            };
            Some(content.chars().count() as u64)
        }
        _ => profile.size()?.try_into().ok(),
    }
}

pub struct SyncEngine {
    client: RemoteClient,
    config: ClientConfig,
    paths: AppPaths,
    clipboard: Arc<dyn Clipboard>,
    history: Arc<ClientHistoryStore>,
    capabilities: ServerCapabilitiesDto,
    state: EngineState,
    events: broadcast::Sender<EngineEvent>,
}

#[derive(Default)]
struct EngineState {
    last_clipboard_profile: Option<String>,
    last_remote_profile: Option<String>,
    last_clipboard_sequence: u64,
    upload_retry: Option<push::UploadRetry>,
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub enum EngineCommand {
    PushClipboard,
    PullRemote,
    SyncNow,
    SyncHistory,
}

#[derive(Clone, Debug)]
pub enum EngineEvent {
    Uploaded {
        profile_id: String,
        profile_type: ProfileType,
        amount: Option<u64>,
    },
    Downloaded {
        profile_id: String,
        profile_type: ProfileType,
        amount: Option<u64>,
    },
    HistorySynced {
        checked: usize,
        added: usize,
        updated: usize,
        processed_local: usize,
    },
    Connected,
    Disconnected(String),
    Skipped(String),
    CommandFinished(Result<(), String>),
}

pub struct ConnectOptions {
    pub paths: AppPaths,
    pub config: ClientConfig,
    pub clipboard: Arc<dyn Clipboard>,
    pub no_proxy: bool,
}

impl SyncEngine {
    pub async fn connect(options: ConnectOptions) -> Result<Self> {
        options.config.validate()?;
        if !options.config.server.is_configured() {
            bail!("尚未配置服务端地址");
        }
        let client = RemoteClient::new(
            &options.config.server,
            options.no_proxy,
            options.config.sync.timeout_seconds,
            options.config.sync.ignore_certificate_errors,
        )
        .await?;
        client
            .test_connection()
            .await
            .map_err(|error| anyhow!("无法连接服务端: {error}"))?;
        client
            .initialize()
            .await
            .map_err(|error| anyhow!("初始化服务端文件目录失败: {error}"))?;
        let capabilities = client
            .capabilities()
            .await
            .map_err(|error| anyhow!("读取服务端能力失败: {error}"))?;
        let history = Arc::new(ClientHistoryStore::open(
            &options.paths.database_path,
            &options.paths.history_dir,
        )?);
        let (events, _) = broadcast::channel(128);
        let mut engine = Self {
            client,
            config: options.config,
            paths: options.paths,
            clipboard: options.clipboard,
            history,
            capabilities,
            state: EngineState::default(),
            events,
        };
        if engine.config.sync.history_sync_on && engine.capabilities.history_sync {
            engine
                .sync_history()
                .await
                .map_err(|error| anyhow!("初始历史同步失败: {error}"))?;
        }
        Ok(engine)
    }

    pub fn event_sender(&self) -> broadcast::Sender<EngineEvent> {
        self.events.clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.events.subscribe()
    }

    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub fn history(&self) -> Arc<ClientHistoryStore> {
        self.history.clone()
    }

    pub fn capabilities(&self) -> &ServerCapabilitiesDto {
        &self.capabilities
    }

    pub fn client(&self) -> &RemoteClient {
        &self.client
    }

    pub async fn list_history(&self, query: &HistoryQueryDto) -> Result<Vec<LocalRecord>> {
        self.history.list(query)
    }

    fn emit(&self, event: EngineEvent) {
        match &event {
            EngineEvent::Uploaded {
                profile_id,
                profile_type,
                ..
            } => tracing::info!("已上传 {profile_type} {profile_id}"),
            EngineEvent::Downloaded {
                profile_id,
                profile_type,
                ..
            } => {
                tracing::info!("已下载 {profile_type} {profile_id}");
                if self.config.sync.notify_on_downloaded {
                    crate::client::notify::show("剪贴板同步", "已更新本机剪贴板");
                }
            }
            EngineEvent::HistorySynced {
                checked,
                added,
                updated,
                processed_local,
            } => {
                tracing::debug!(
                    "历史同步完成，检查 {checked} 条，新增 {added} 条，更新 {updated} 条，处理本地变更 {processed_local} 条"
                )
            }
            EngineEvent::Connected => tracing::info!("SignalR 已连接"),
            EngineEvent::Disconnected(reason) => tracing::warn!("SignalR 已断开: {reason}"),
            EngineEvent::Skipped(reason) => tracing::info!("已跳过: {reason}"),
            EngineEvent::CommandFinished(_) => (),
        }
        if let Err(error) = self.events.send(event) {
            tracing::trace!("没有引擎事件订阅者: {error}");
        }
    }
}

/// 供 CLI 使用的一次性同步通道。
pub fn spawn_event_logger(
    mut receiver: broadcast::Receiver<EngineEvent>,
    sender: mpsc::UnboundedSender<EngineEvent>,
) {
    tokio::spawn(async move {
        loop {
            match receiver.recv().await {
                Ok(event) => {
                    if sender.send(event).is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_id_matches_protocol() {
        let id = format!("{}-{}", ProfileType::Image, "ABC");
        assert_eq!(id, "Image-ABC");
    }
}
