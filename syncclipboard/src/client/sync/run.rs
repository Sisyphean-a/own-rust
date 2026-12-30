use std::time::Duration;

use anyhow::Result;
use tokio::sync::{broadcast, mpsc};

use crate::client::signalr::{self, RemoteEvent, SignalRSubscription};

use super::{EngineCommand, EngineEvent, SyncEngine};

impl SyncEngine {
    pub async fn handle_event(&mut self, event: RemoteEvent) {
        match event {
            RemoteEvent::ProfileChanged(dto) => {
                if !self.config.sync.sync_switch_on || !self.config.sync.pull_switch_on {
                    return;
                }
                let profile_id = format!("{}-{}", dto.profile_type, dto.hash);
                if let Err(error) = self.apply_remote_profile(dto, false).await {
                    tracing::warn!("应用远端 profile 失败: {error:#}");
                } else {
                    self.state.last_remote_profile = Some(profile_id);
                }
            }
            RemoteEvent::HistoryChanged(dto) => {
                if self.config.sync.history_sync_on
                    && let Err(error) = self.apply_remote_history(dto).await
                {
                    tracing::warn!("应用远端历史变更失败: {error:#}");
                }
            }
            RemoteEvent::Connected => {
                self.state.upload_retry = None;
                self.emit(EngineEvent::Connected);
                if self.config.sync.history_sync_on
                    && let Err(error) = self.sync_history().await
                {
                    tracing::warn!("连接恢复后同步历史失败: {error:#}");
                }
                if let Err(error) = self.pull_remote(false).await {
                    tracing::warn!("连接恢复后拉取 profile 失败: {error:#}");
                }
            }
            RemoteEvent::Disconnected(reason) => {
                self.emit(EngineEvent::Disconnected(reason.clone()));
                tracing::warn!("SignalR 连接断开: {reason}");
            }
        }
    }

    pub async fn connect_signalr(&self) -> Option<SignalRSubscription> {
        self.client
            .official()
            .map(|client| signalr::subscribe(client.clone()))
    }

    /// 前台运行：定时轮询 + SignalR 事件 + 剪贴板监听。
    pub async fn run(&mut self) -> Result<()> {
        let (sender, receiver) = mpsc::channel(4);
        let result = self.run_with_commands(receiver).await;
        drop(sender);
        result
    }

    /// 在运行循环中响应 UI 的一次性命令。
    pub async fn run_with_commands(
        &mut self,
        mut commands: mpsc::Receiver<EngineCommand>,
    ) -> Result<()> {
        let mut subscription = self.connect_signalr().await;
        let interval = Duration::from_secs(self.config.sync.interval_seconds.max(1));
        let mut network_tick = tokio::time::interval(interval);
        let mut clipboard_tick = tokio::time::interval(Duration::from_millis(500));
        let mut history_tick = tokio::time::interval(Duration::from_secs(60));
        // 阻塞恢复后只采样当前状态，不补发积压的轮询。
        for tick in [&mut network_tick, &mut clipboard_tick, &mut history_tick] {
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        }
        let mut full_sync_counter = 0u32;

        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    tracing::info!("收到退出信号");
                    break;
                }
                _ = clipboard_tick.tick() => {
                    if let Err(error) = self.tick_clipboard().await {
                        tracing::warn!("剪贴板同步失败: {error:#}");
                    }
                }
                _ = network_tick.tick() => {
                    if let Err(error) = self.pull_remote(false).await {
                        tracing::warn!("拉取远端 profile 失败: {error:#}");
                    }
                }
                _ = history_tick.tick(), if self.config.sync.history_sync_on => {
                    if let Err(error) = self.flush_dirty_history().await {
                        tracing::warn!("推送本地历史失败: {error:#}");
                    }
                    full_sync_counter += 1;
                    if full_sync_counter.is_multiple_of(5)
                        && let Err(error) = self.sync_history().await {
                            tracing::warn!("全量历史同步失败: {error:#}");
                        }
                }
                event = async {
                    match subscription.as_mut() {
                        Some(subscription) => subscription.receiver.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match event {
                        Ok(event) => self.handle_event(event).await,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                command = commands.recv() => {
                    let Some(command) = command else { break };
                    self.run_command(command).await;
                }
            }
        }
        if let Some(subscription) = &subscription {
            subscription.abort();
        }
        Ok(())
    }

    async fn run_command(&mut self, command: EngineCommand) {
        let mut failures = Vec::new();
        let mut record = |step, error: Option<anyhow::Error>| {
            if let Some(error) = error {
                let failure = format!("{step}失败：{error:#}");
                tracing::warn!("{failure}");
                failures.push(failure);
            }
        };
        match command {
            EngineCommand::PushClipboard => {
                record("上传剪贴板", self.push_clipboard(true).await.err())
            }
            EngineCommand::PullRemote => record("拉取剪贴板", self.pull_remote(true).await.err()),
            EngineCommand::SyncHistory => record("同步历史", self.sync_history().await.err()),
            EngineCommand::SyncNow => {
                record("上传剪贴板", self.push_clipboard(true).await.err());
                record("拉取剪贴板", self.pull_remote(false).await.err());
                if self.config.sync.history_sync_on {
                    record("同步历史", self.sync_history().await.err());
                }
            }
        }
        self.emit(EngineEvent::CommandFinished(if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("；"))
        }));
    }
}
