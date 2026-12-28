use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};

use crate::client::api::ClientApiError;
use crate::core::hash;
use crate::core::model::{FileHashInfo, ProfileDto, ProfileType};
use crate::core::profile::Profile;

use super::{EngineEvent, SyncEngine};

impl SyncEngine {
    pub async fn pull_remote(&mut self, force: bool) -> Result<bool> {
        if !force && (!self.config.sync.sync_switch_on || !self.config.sync.pull_switch_on) {
            return Ok(false);
        }
        let Some(dto) = self.client.get_current_profile().await? else {
            return Ok(false);
        };
        self.apply_remote_profile(dto, force).await
    }

    pub(super) async fn apply_remote_profile(
        &mut self,
        dto: ProfileDto,
        force: bool,
    ) -> Result<bool> {
        let profile_id = format!("{}-{}", dto.profile_type, dto.hash);
        if dto.profile_type == ProfileType::Text
            && dto.text.is_empty()
            && !dto.has_data
            && dto.hash.eq_ignore_ascii_case(&hash::sha256_hex_upper(b""))
        {
            // 服务端尚未设置任何内容，不清空本地剪贴板。
            return Ok(false);
        }
        if !force
            && (self.state.last_remote_profile.as_deref() == Some(profile_id.as_str())
                || self.state.last_clipboard_profile.as_deref() == Some(profile_id.as_str()))
        {
            self.state.last_remote_profile = Some(profile_id);
            return Ok(false);
        }

        let mut profile = Profile::from_dto(&dto)?;
        let mut used_cache = false;

        if let Some(record) = self.history.get(dto.profile_type, &dto.hash)?
            && !record.is_deleted
            && (!record.file_paths.is_empty() || record.transfer_data_file.is_some())
        {
            match record.to_profile(&self.paths.history_dir) {
                Ok(mut cached) => {
                    if cached.try_localize(false).await.unwrap_or(false) {
                        used_cache = true;
                        profile = cached;
                    }
                }
                Err(error) => {
                    tracing::debug!("本地历史缓存不可用: {error}");
                }
            }
        }

        if !used_cache {
            if profile.has_transfer_data() {
                if self.capabilities.history_sync {
                    self.download_profile_data(&mut profile, &dto).await?;
                } else {
                    self.download_storage_profile_data(&mut profile, &dto)
                        .await?;
                }
            } else if !profile.is_local_data_valid(false).await.unwrap_or(false) {
                bail!("远端内联数据与 profile hash 不匹配");
            }
        }

        if !profile.try_localize(false).await.unwrap_or(false) {
            bail!("远端 profile 数据不完整");
        }
        let persistent = profile.persist(&self.paths.history_dir).await?;
        let remote_record = if self.capabilities.history_sync {
            match self.client.get_history_by_profile_id(&profile_id).await {
                Ok(record) => record,
                Err(error) => {
                    tracing::debug!("读取远端历史元数据失败: {error}");
                    None
                }
            }
        } else {
            None
        };
        let _ = self.history.upsert_profile(
            &mut profile,
            &persistent,
            remote_record.as_ref(),
            false,
        )?;

        self.write_profile_to_clipboard(&mut profile).await?;
        self.state.last_clipboard_profile = Some(profile_id.clone());
        self.state.last_remote_profile = Some(profile_id.clone());
        tokio::time::sleep(Duration::from_millis(100)).await;
        self.state.last_clipboard_sequence = self.clipboard.sequence();
        self.emit(EngineEvent::Downloaded {
            profile_id,
            profile_type: dto.profile_type,
            amount: super::transfer_amount(&profile),
        });
        Ok(true)
    }

    async fn download_profile_data(
        &mut self,
        profile: &mut Profile,
        dto: &ProfileDto,
    ) -> Result<()> {
        let profile_id = format!("{}-{}", dto.profile_type, dto.hash);
        let save_path = profile
            .get_transfer_data_save_path(&self.paths.history_dir)
            .await?
            .ok_or_else(|| anyhow!("profile 不支持传输数据"))?;
        if let Some(parent) = save_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let downloaded = self
            .client
            .download_history_data(&profile_id, &save_path)
            .await;
        let downloaded_hash = match downloaded {
            Ok(hash) => hash,
            Err(ClientApiError::HistoryNotFound) => {
                let data_name = dto
                    .data_name
                    .as_deref()
                    .ok_or_else(|| anyhow!("远端历史数据不存在"))?;
                self.client
                    .download_file(data_name, &save_path)
                    .await
                    .context("下载远端临时文件失败")?;
                Some(hash::sha256_file_upper(&save_path).await?)
            }
            Err(error) => return Err(error.into()),
        };
        let actual = match downloaded_hash {
            Some(value) => value,
            None => hash::sha256_file_upper(&save_path).await?,
        };
        let file = FileHashInfo::new(save_path, actual);
        profile
            .set_transfer_data(&file, false)
            .await
            .context("绑定下载的传输数据失败")?;
        Ok(())
    }

    async fn download_storage_profile_data(
        &mut self,
        profile: &mut Profile,
        dto: &ProfileDto,
    ) -> Result<()> {
        let save_path = profile
            .get_transfer_data_save_path(&self.paths.history_dir)
            .await?
            .ok_or_else(|| anyhow!("profile 不支持传输数据"))?;
        if let Some(parent) = save_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let data_name = dto
            .data_name
            .as_deref()
            .ok_or_else(|| anyhow!("远端 profile 缺少 DataName"))?;
        self.client
            .download_file(data_name, &save_path)
            .await
            .map_err(|error| anyhow!("下载远端传输数据失败: {error}"))?;
        let actual = hash::sha256_file_upper(&save_path).await?;
        profile
            .set_transfer_data(&FileHashInfo::new(save_path, actual), true)
            .await
            .context("校验远端传输数据失败")?;
        Ok(())
    }
}
