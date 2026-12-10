//! 剪贴板同步引擎：监听本地剪贴板、上传 profile、接收远端变更并写入历史。

use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use image::{ImageFormat, RgbaImage};
use tokio::sync::{broadcast, mpsc};

use crate::client::api::{ClientApiError, UpdateHistoryResult, UploadHistoryResult};
use crate::client::clipboard::{Clipboard, ClipboardContent, ClipboardSnapshot, ClipboardWrite};
use crate::client::config::{AppPaths, ClientConfig};
use crate::client::history::{ClientHistoryStore, LocalRecord};
use crate::client::remote::RemoteClient;
use crate::client::signalr::{self, RemoteEvent, SignalRSubscription};
use crate::core::hash;
use crate::core::model::{
    FileHashInfo, HistoryQueryDto, HistoryRecordDto, ProfileDto, ProfileType,
    ServerCapabilitiesDto, Timestamp,
};
use crate::core::profile::{Profile, file_name_string, working_dir};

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
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(
    feature = "desktop-agent",
    derive(serde::Serialize, serde::Deserialize)
)]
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
    },
    Downloaded {
        profile_id: String,
        profile_type: ProfileType,
    },
    HistorySynced {
        records: usize,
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

    pub async fn push_clipboard(&mut self, force: bool) -> Result<Option<String>> {
        let content = self.read_clipboard()?;
        let sequence = self.clipboard.sequence();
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
        if !force && self.state.last_clipboard_profile.as_deref() == Some(profile_id.as_str()) {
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

        self.upload_profile(&mut profile).await?;
        self.state.last_clipboard_profile = Some(profile_id.clone());
        self.state.last_remote_profile = Some(profile_id.clone());
        self.state.last_clipboard_sequence = self.clipboard.sequence();
        self.emit(EngineEvent::Uploaded {
            profile_id,
            profile_type: dto.profile_type,
        });
        Ok(Some(format!("{}-{}", dto.profile_type, dto.hash)))
    }

    async fn content_filter_reason(&self, profile: &mut Profile) -> Result<Option<String>> {
        match profile {
            Profile::Text(profile) => {
                let text = match &profile.full_text {
                    Some(text) => text.clone(),
                    None if profile.has_data => {
                        if let Some(path) = &profile.transfer_path {
                            tokio::fs::read_to_string(path).await?
                        } else {
                            profile.text.clone()
                        }
                    }
                    None => profile.text.clone(),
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

    pub async fn pull_remote(&mut self, force: bool) -> Result<bool> {
        if !force && (!self.config.sync.sync_switch_on || !self.config.sync.pull_switch_on) {
            return Ok(false);
        }
        let Some(dto) = self.client.get_current_profile().await? else {
            return Ok(false);
        };
        self.apply_remote_profile(dto, force).await
    }

    async fn apply_remote_profile(&mut self, dto: ProfileDto, force: bool) -> Result<bool> {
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

    async fn write_profile_to_clipboard(&self, profile: &mut Profile) -> Result<()> {
        let local = profile.localize().await?;
        let content = match profile {
            Profile::Text(_) => ClipboardWrite::Text(local.text),
            Profile::Image(_) => {
                let path = local
                    .file_paths
                    .first()
                    .ok_or_else(|| anyhow!("图片 profile 缺少本地文件"))?;
                let bytes = tokio::fs::read(path).await?;
                ClipboardWrite::ImagePng(bytes)
            }
            Profile::File(_) | Profile::Group(_) => {
                if local.file_paths.iter().any(|path| !path.exists()) {
                    bail!("写入剪贴板的文件不存在");
                }
                ClipboardWrite::Files(local.file_paths)
            }
        };
        let clipboard = self.clipboard.clone();
        let mut last_error = None;
        for attempt in 0..2 {
            let content = content.clone();
            let clipboard = clipboard.clone();
            match tokio::task::spawn_blocking(move || clipboard.write(&content)).await {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(error)) => last_error = Some(error),
                Err(error) => last_error = Some(error.into()),
            }
            if attempt == 0 {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow!("写入剪贴板失败")))
    }

    fn read_clipboard(&self) -> Result<ClipboardContent> {
        self.clipboard
            .read_content()
            .map_err(|error| anyhow!(error))
    }

    fn clipboard_filter_reason(&self, content: &ClipboardContent) -> Option<String> {
        if content.move_effect && self.config.sync.do_not_upload_when_cut {
            return Some("检测到剪切操作，按配置跳过上传".into());
        }
        if self
            .config
            .clipboard_owner_filter
            .should_filter(content.owner.as_ref())
        {
            return Some("剪贴板属主被过滤规则跳过".into());
        }
        None
    }

    async fn profile_from_snapshot(&self, snapshot: ClipboardSnapshot) -> Result<Option<Profile>> {
        match snapshot {
            ClipboardSnapshot::Empty => Ok(None),
            ClipboardSnapshot::Text(text) => {
                if text.is_empty() {
                    return Ok(None);
                }
                Ok(Some(Profile::from_text(text)))
            }
            ClipboardSnapshot::Image {
                rgba,
                width,
                height,
            } => {
                if width == 0 || height == 0 {
                    return Ok(None);
                }
                let image = RgbaImage::from_raw(width as u32, height as u32, rgba)
                    .ok_or_else(|| anyhow!("剪贴板图片尺寸与像素数据不匹配"))?;
                let mut buffer = Cursor::new(Vec::new());
                image::DynamicImage::ImageRgba8(image).write_to(&mut buffer, ImageFormat::Png)?;
                let png = buffer.into_inner();
                let content_hash = hash::sha256_hex_upper(&png);
                let name = hash::image_file_name(&content_hash);
                let profile_hash = crate::core::profile::combine_file_hash(&name, &content_hash)?;
                let working =
                    working_dir(&self.paths.history_dir, ProfileType::Image, &profile_hash);
                tokio::fs::create_dir_all(&working).await?;
                let path = working.join(&name);
                if !path.exists() {
                    tokio::fs::write(&path, &png).await?;
                }
                Ok(Some(
                    Profile::from_local_file(path, ProfileType::Image).await?,
                ))
            }
            ClipboardSnapshot::Files(files) => {
                if files.is_empty() {
                    return Ok(None);
                }
                if files.iter().any(|path| !path.exists()) {
                    return Ok(None);
                }
                if files
                    .iter()
                    .any(|path| path.is_dir() && path.parent().is_none())
                {
                    bail!("不支持同步根目录");
                }
                if files.len() == 1 && files[0].is_file() {
                    let path = files[0].clone();
                    if hash::is_image_extension(&file_name_string(&path)) {
                        return Ok(Some(
                            Profile::from_local_file(path, ProfileType::Image).await?,
                        ));
                    }
                    return Ok(Some(
                        Profile::from_local_file(path, ProfileType::File).await?,
                    ));
                }
                Ok(Some(
                    Profile::from_local_group(files, self.config.file_filter.clone()).await?,
                ))
            }
        }
    }

    pub async fn flush_dirty_history(&mut self) -> Result<usize> {
        let dirty = self.history.pending_dirty()?;
        if !self.capabilities.history_sync {
            let count = dirty.len();
            for mut record in dirty {
                self.history.clear_dirty(&mut record)?;
            }
            return Ok(count);
        }
        let mut synced = 0usize;
        for mut record in dirty {
            let mut update = record.update_dto();
            if !self.capabilities.history_tags {
                update.tags = None;
            }
            if !self.capabilities.history_title {
                update.title = None;
            }
            match self
                .client
                .update_history(record.profile_type, &record.hash, &update)
                .await
            {
                Ok(UpdateHistoryResult::Updated(server)) => {
                    if let Some(server) = server {
                        let _ = self.history.apply_server_update(
                            record.profile_type,
                            &record.hash,
                            &server,
                        )?;
                    } else {
                        self.history.clear_dirty(&mut record)?;
                    }
                    if record.is_deleted {
                        self.history.delete_local_data(&record)?;
                    }
                    synced += 1;
                }
                Ok(UpdateHistoryResult::Conflict(Some(server))) => {
                    let updated = self.history.apply_server_update(
                        record.profile_type,
                        &record.hash,
                        &server,
                    )?;
                    if updated.map(|record| record.is_deleted).unwrap_or(false) {
                        self.history.delete_local_data(&record)?;
                    }
                    synced += 1;
                }
                Ok(UpdateHistoryResult::Conflict(None)) => {
                    self.history.clear_dirty(&mut record)?;
                }
                Ok(UpdateHistoryResult::NotFound) => {
                    if record.is_deleted {
                        self.history.delete_local_data(&record)?;
                        self.history.delete_record(&record)?;
                    } else {
                        self.history.clear_dirty(&mut record)?;
                    }
                    synced += 1;
                }
                Err(error) => {
                    tracing::warn!("推送历史元数据失败: {error}");
                    return Err(error.into());
                }
            }
        }
        Ok(synced)
    }

    pub async fn sync_history(&mut self) -> Result<usize> {
        if !self.capabilities.history_sync {
            return self.flush_dirty_history().await;
        }
        let remote = self.client.get_all_history().await?;
        for dto in &remote {
            if dto.is_deleted
                && let Some(local) = self.history.get(dto.profile_type, &dto.hash)?
                && !local.dirty
            {
                self.history.delete_local_data(&local)?;
            }
            let _ = self.history.upsert_remote(dto)?;
        }
        let pushed = self.flush_dirty_history().await?;
        self.emit(EngineEvent::HistorySynced {
            records: remote.len() + pushed,
        });
        Ok(remote.len())
    }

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

    async fn apply_remote_history(&self, dto: HistoryRecordDto) -> Result<()> {
        if dto.is_deleted
            && let Some(local) = self.history.get(dto.profile_type, &dto.hash)?
            && !local.dirty
        {
            self.history.delete_local_data(&local)?;
        }
        let _ = self.history.upsert_remote(&dto)?;
        Ok(())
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

    async fn tick_clipboard(&mut self) -> Result<()> {
        if !self.config.sync.sync_switch_on || !self.config.sync.push_switch_on {
            return Ok(());
        }
        let sequence = self.clipboard.sequence();
        if sequence != 0 && sequence == self.state.last_clipboard_sequence {
            return Ok(());
        }
        // 先检查内容是否与最后一次上传/下载一致，避免本地写入回环。
        let content = self.read_clipboard()?;
        if let Some(reason) = self.clipboard_filter_reason(&content) {
            self.state.last_clipboard_sequence = sequence;
            self.emit(EngineEvent::Skipped(reason));
            return Ok(());
        }
        let profile = self.profile_from_snapshot(content.snapshot).await?;
        let Some(mut profile) = profile else {
            self.state.last_clipboard_sequence = sequence;
            return Ok(());
        };
        let dto = profile.to_dto().await?;
        let profile_id = format!("{}-{}", dto.profile_type, dto.hash);
        if self.state.last_clipboard_profile.as_deref() == Some(profile_id.as_str())
            || self.state.last_remote_profile.as_deref() == Some(profile_id.as_str())
        {
            self.state.last_clipboard_profile = Some(profile_id);
            self.state.last_clipboard_sequence = sequence;
            return Ok(());
        }
        self.push_snapshot_profile(profile).await
    }

    async fn push_snapshot_profile(&mut self, mut profile: Profile) -> Result<()> {
        let dto = profile.to_dto().await?;
        let profile_id = format!("{}-{}", dto.profile_type, dto.hash);
        if !self.config.sync.allows(dto.profile_type) {
            self.state.last_clipboard_profile = Some(profile_id);
            self.state.last_clipboard_sequence = self.clipboard.sequence();
            return Ok(());
        }
        if let Some(reason) = self.content_filter_reason(&mut profile).await? {
            self.emit(EngineEvent::Skipped(reason));
            self.state.last_clipboard_profile = Some(profile_id);
            self.state.last_clipboard_sequence = self.clipboard.sequence();
            return Ok(());
        }
        let size = profile.ensure_size().await?;
        if size > self.config.sync.max_file_bytes as i64 {
            self.emit(EngineEvent::Skipped(format!(
                "内容大小超过限制: {size} bytes"
            )));
            self.state.last_clipboard_profile = Some(profile_id);
            self.state.last_clipboard_sequence = self.clipboard.sequence();
            return Ok(());
        }
        self.upload_profile(&mut profile).await?;
        self.state.last_clipboard_profile = Some(profile_id.clone());
        self.state.last_remote_profile = Some(profile_id.clone());
        self.state.last_clipboard_sequence = self.clipboard.sequence();
        self.emit(EngineEvent::Uploaded {
            profile_id,
            profile_type: dto.profile_type,
        });
        Ok(())
    }

    fn emit(&self, event: EngineEvent) {
        match &event {
            EngineEvent::Uploaded {
                profile_id,
                profile_type,
            } => tracing::info!("已上传 {profile_type} {profile_id}"),
            EngineEvent::Downloaded {
                profile_id,
                profile_type,
            } => {
                tracing::info!("已下载 {profile_type} {profile_id}");
                if self.config.sync.notify_on_downloaded {
                    crate::client::notify::show("剪贴板同步", "已更新本机剪贴板");
                }
            }
            EngineEvent::HistorySynced { records } => {
                tracing::debug!("历史同步完成，共处理 {records} 条")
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

fn _record_debug(record: &LocalRecord) -> String {
    format!("{}-{}", record.profile_type, record.hash)
}

fn _timestamp(value: Timestamp) -> String {
    value.format_dotnet()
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
