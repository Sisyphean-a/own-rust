use std::borrow::Cow;
use std::time::Duration;
use tokio::time::Instant;

use anyhow::{Context, Result, anyhow};

use crate::client::api::{ClientApiError, UploadHistoryResult};
use crate::core::profile::Profile;

use super::{EngineEvent, SyncEngine};

#[derive(PartialEq)]
enum PushMode {
    Automatic,
    Manual,
    Force,
}

pub(super) struct UploadRetry {
    sequence: u64,
    profile_id: String,
    delay: Duration,
    next: Instant,
}

impl SyncEngine {
    pub async fn push_clipboard(&mut self, force: bool) -> Result<Option<String>> {
        self.push_snapshot(if force {
            PushMode::Force
        } else {
            PushMode::Manual
        })
        .await
    }

    pub(super) async fn tick_clipboard(&mut self) -> Result<()> {
        if self.config.sync.sync_switch_on && self.config.sync.push_switch_on {
            self.push_snapshot(PushMode::Automatic).await?;
        }
        Ok(())
    }

    async fn push_snapshot(&mut self, mode: PushMode) -> Result<Option<String>> {
        let sequence = self.clipboard.sequence();
        if mode == PushMode::Automatic
            && sequence != 0
            && (sequence == self.state.last_clipboard_sequence
                || self
                    .state
                    .upload_retry
                    .as_ref()
                    .is_some_and(|retry| retry.sequence == sequence && Instant::now() < retry.next))
        {
            return Ok(None);
        }
        let Some(content) = self.read_clipboard_for_upload(sequence)? else {
            return Ok(None);
        };
        if let Some(reason) = self.clipboard_filter_reason(&content) {
            self.emit(EngineEvent::Skipped(reason));
            self.state.last_clipboard_sequence = sequence;
            return Ok(None);
        }
        let Some(mut profile) = self.profile_from_snapshot(content.snapshot).await? else {
            self.state.last_clipboard_sequence = sequence;
            return Ok(None);
        };
        let dto = profile.to_dto().await?;
        if dto.hash.is_empty() {
            return Ok(None);
        }
        let profile_id = format!("{}-{}", dto.profile_type, dto.hash);
        if (mode != PushMode::Force
            && self.state.last_clipboard_profile.as_ref() == Some(&profile_id))
            || (mode == PushMode::Automatic
                && self.state.last_remote_profile.as_ref() == Some(&profile_id))
        {
            self.state.last_clipboard_profile = Some(profile_id);
            self.state.last_clipboard_sequence = sequence;
            return Ok(None);
        }
        if !self.config.sync.allows(dto.profile_type) {
            self.emit(EngineEvent::Skipped(format!(
                "剪贴板同步已关闭或不支持的类型: {}",
                dto.profile_type
            )));
            self.state.last_clipboard_profile = Some(profile_id);
            self.state.last_clipboard_sequence = sequence;
            return Ok(None);
        }
        if let Some(reason) = self.content_filter_reason(&mut profile).await? {
            self.emit(EngineEvent::Skipped(reason));
            self.state.last_clipboard_profile = Some(profile_id);
            self.state.last_clipboard_sequence = sequence;
            return Ok(None);
        }
        let size = profile.ensure_size().await?;
        if size > self.config.sync.max_file_bytes as i64 {
            self.emit(EngineEvent::Skipped(format!(
                "内容大小 {:.2}MB 超过限制 {}MB",
                size as f64 / 1024.0 / 1024.0,
                self.config.sync.max_file_bytes / 1024 / 1024
            )));
            self.state.last_clipboard_profile = Some(profile_id);
            self.state.last_clipboard_sequence = sequence;
            return Ok(None);
        }

        // 没有系统序号的平台按内容退避，新内容和手动操作不等待。
        let retry = self
            .state
            .upload_retry
            .as_ref()
            .filter(|retry| retry.sequence == sequence && retry.profile_id == profile_id);
        if mode == PushMode::Automatic && retry.is_some_and(|retry| Instant::now() < retry.next) {
            return Ok(None);
        }
        let delay = retry.map_or(Duration::from_secs(1), |retry| {
            (retry.delay * 2).min(Duration::from_secs(30))
        });
        if let Err(error) = self.upload_profile(&mut profile).await {
            self.state.upload_retry = Some(UploadRetry {
                sequence,
                profile_id,
                delay,
                next: Instant::now() + delay,
            });
            return Err(error);
        }
        self.state.upload_retry = None;
        self.state.last_clipboard_profile = Some(profile_id.clone());
        self.state.last_remote_profile = Some(profile_id.clone());
        // 上传期间可能又发生复制，只确认本次读取的序号。
        self.state.last_clipboard_sequence = sequence;
        self.emit(EngineEvent::Uploaded {
            profile_id: profile_id.clone(),
            profile_type: dto.profile_type,
            amount: super::transfer_amount(&profile),
        });
        Ok(Some(profile_id))
    }

    async fn content_filter_reason(&self, profile: &mut Profile) -> Result<Option<String>> {
        match profile {
            Profile::Text(profile) => {
                // 大文本只借用现有缓冲；仅非内联文本需要读取传输文件。
                let text = match &profile.full_text {
                    Some(text) => Cow::Borrowed(text.as_str()),
                    None if profile.has_data => match &profile.transfer_path {
                        Some(path) => Cow::Owned(tokio::fs::read_to_string(path).await?),
                        None => Cow::Borrowed(profile.text.as_str()),
                    },
                    None => Cow::Borrowed(profile.text.as_str()),
                };
                if self.config.text_filter.allows_upload(&text) {
                    Ok(None)
                } else {
                    Ok(Some("文本被同步过滤规则跳过".into()))
                }
            }
            Profile::File(profile) => {
                if self.config.file_filter.is_file_available(&profile.name) {
                    Ok(None)
                } else {
                    Ok(Some(format!("文件 {} 被过滤规则跳过", profile.name)))
                }
            }
            Profile::Image(_) | Profile::Group(_) => Ok(None),
        }
    }

    async fn upload_profile(&mut self, profile: &mut Profile) -> Result<()> {
        if !self.capabilities.history_sync {
            return self.upload_storage_profile(profile).await;
        }
        let dto = profile.to_dto().await?;
        let profile_id = format!("{}-{}", dto.profile_type, dto.hash);

        // 本地持久化，随后从历史记录同步元数据。
        let persistent = profile.persist(&self.paths.history_dir).await?;
        let _ = self
            .history
            .upsert_profile(profile, &persistent, None, true)?;

        let remote = match self.client.get_history_by_profile_id(&profile_id).await {
            Ok(remote) => remote,
            Err(error) => {
                tracing::debug!("读取远端历史记录失败（将按新记录上传）: {error}");
                None
            }
        };

        if let Some(remote) = remote {
            let mut local =
                self.history
                    .upsert_profile(profile, &persistent, Some(&remote), false)?;
            self.history.clear_dirty(&mut local)?;
        } else {
            let transfer = profile
                .prepare_transfer_data(&self.paths.history_dir)
                .await
                .context("准备传输数据失败")?;
            let persistent = profile.persist(&self.paths.history_dir).await?;
            let local = self
                .history
                .upsert_profile(profile, &persistent, None, true)?;
            let upload_dto = local.to_dto();
            match self
                .client
                .upload_history(&upload_dto, transfer.as_ref())
                .await?
            {
                UploadHistoryResult::Uploaded(record) => {
                    let _ = self
                        .history
                        .upsert_profile(profile, &persistent, Some(&record), false);
                }
                UploadHistoryResult::Conflict(update) => {
                    if let Some(update) = update {
                        let _ = self.history.apply_server_update(
                            upload_dto.profile_type,
                            &upload_dto.hash,
                            &update,
                        );
                    }
                }
            }
        }

        let current = profile.to_dto().await?;
        match self.client.set_current_profile(current.clone()).await {
            Ok(()) => {}
            Err(ClientApiError::HistoryNotFound) => {
                // 服务端历史被清理时，退回临时文件 + 当前 profile 的兼容路径。
                let transfer = profile
                    .prepare_transfer_data(&self.paths.history_dir)
                    .await
                    .context("准备传输数据失败")?;
                let transfer = transfer.ok_or_else(|| {
                    anyhow!("服务端历史记录不存在，且当前 profile 没有可上传的数据")
                })?;
                self.client
                    .push_current_with_data(profile, &transfer, false)
                    .await?;
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    async fn upload_storage_profile(&mut self, profile: &mut Profile) -> Result<()> {
        let transfer = profile
            .prepare_transfer_data(&self.paths.history_dir)
            .await
            .context("准备传输数据失败")?;
        let persistent = profile.persist(&self.paths.history_dir).await?;
        let mut local = self
            .history
            .upsert_profile(profile, &persistent, None, true)?;

        if self.config.server.delete_previous_files_on_push {
            self.client
                .cleanup_remote_temp_files()
                .await
                .map_err(|error| anyhow!("清理远端临时文件失败: {error}"))?;
        }
        if let Some(data) = &transfer {
            let file_name = data
                .path
                .file_name()
                .map(|value| value.to_string_lossy().to_string())
                .ok_or_else(|| anyhow!("传输数据文件名无效"))?;
            self.client
                .upload_file(&file_name, &data.path)
                .await
                .map_err(|error| anyhow!("上传传输数据失败: {error}"))?;
        }

        let dto = profile.to_dto().await?;
        self.client
            .set_current_profile(dto)
            .await
            .map_err(|error| anyhow!("设置远端 profile 失败: {error}"))?;
        self.history.clear_dirty(&mut local)?;
        Ok(())
    }
}
