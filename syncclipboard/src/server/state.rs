//! 服务端共享状态：配置、数据库、当前 profile 缓存和 SignalR 广播。

use std::path::Path;
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result};
use tokio::sync::{Mutex, broadcast};

use crate::core::hash;
use crate::core::model::{HistoryRecordDto, ProfileDto, ProfileType};
use crate::core::profile::Profile;
use crate::server::config::ServerConfig;
use crate::server::db::{HARD_CODED_USER_ID, HistoryDb};
use crate::server::file_sync::FileSyncStore;
use crate::server::snippets::SnippetStore;

#[derive(Clone, Debug)]
pub enum ServerEvent {
    ProfileChanged(ProfileDto),
    HistoryChanged(HistoryRecordDto),
}

pub struct ServerState {
    pub config: Arc<ServerConfig>,
    pub db: Arc<HistoryDb>,
    pub file_sync: Arc<FileSyncStore>,
    pub snippets: Arc<SnippetStore>,
    pub events: broadcast::Sender<ServerEvent>,
    current_profile: RwLock<Option<ProfileDto>>,
    /// 历史写入串行化，等价于官方 SQLite 静态信号量。
    pub history_lock: Mutex<()>,
}

impl ServerState {
    pub async fn new(config: ServerConfig) -> Result<Arc<Self>> {
        config.ensure_directories()?;
        std::fs::create_dir_all(config.temp_dir())?;
        // 清理上次异常退出遗留的上传临时文件。
        if let Ok(entries) = std::fs::read_dir(config.temp_dir()) {
            for entry in entries.flatten() {
                if entry.path().is_file() {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let db = HistoryDb::open(config.db_path())?;
        let file_sync =
            FileSyncStore::open(config.file_sync_db_path(), config.file_sync_blob_dir())?;
        let snippets_db_path = config.file_sync_db_path().with_file_name("snippets.db");
        let snippets = SnippetStore::open(snippets_db_path)?;
        let (events, _) = broadcast::channel(512);
        Ok(Arc::new(Self {
            config: Arc::new(config),
            db: Arc::new(db),
            file_sync: Arc::new(file_sync),
            snippets: Arc::new(snippets),
            events,
            current_profile: RwLock::new(None),
            history_lock: Mutex::new(()),
        }))
    }

    pub fn empty_profile_dto() -> ProfileDto {
        ProfileDto {
            profile_type: ProfileType::Text,
            hash: hash::sha256_hex_upper(b""),
            text: String::new(),
            has_data: false,
            data_name: None,
            transfer_data_hash: None,
            size: Some(0),
            synced_at: None,
        }
    }

    pub async fn load_current_profile(&self) -> Result<ProfileDto> {
        if let Some(cached) = self.current_profile.read().expect("profile cache").clone() {
            return Ok(cached);
        }

        let path = self.config.current_profile_path();
        let dto = match tokio::fs::read_to_string(&path).await {
            Ok(text) => {
                ProfileDto::from_storage_json(&text).unwrap_or_else(|_| Self::empty_profile_dto())
            }
            Err(_) => Self::empty_profile_dto(),
        };
        *self.current_profile.write().expect("profile cache") = Some(dto.clone());
        Ok(dto)
    }

    pub async fn save_current_profile(&self, profile: &mut Profile) -> Result<ProfileDto> {
        let mut dto = profile.to_dto().await?;
        dto.synced_at = Some(crate::core::model::Timestamp::local_now());
        self.write_current_profile(dto.clone()).await?;
        self.broadcast_profile(dto.clone());
        Ok(dto)
    }

    pub async fn write_current_profile(&self, dto: ProfileDto) -> Result<()> {
        let path = self.config.current_profile_path();
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let text = dto.to_storage_json().context("序列化当前 profile 失败")?;
        let temporary = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4().simple()));
        tokio::fs::write(&temporary, text.as_bytes()).await?;
        tokio::fs::rename(&temporary, &path).await?;
        *self.current_profile.write().expect("profile cache") = Some(dto);
        Ok(())
    }

    pub fn invalidate_current_profile(&self) {
        *self.current_profile.write().expect("profile cache") = None;
    }

    pub fn broadcast_profile(&self, dto: ProfileDto) {
        let _ = self.events.send(ServerEvent::ProfileChanged(dto));
    }

    pub fn broadcast_history(&self, dto: HistoryRecordDto) {
        let _ = self.events.send(ServerEvent::HistoryChanged(dto));
    }

    pub fn transfer_file_path(&self, file_name: &str) -> Result<std::path::PathBuf> {
        validate_existing_file_name(file_name)?;
        Ok(self.config.file_dir().join(file_name))
    }

    pub fn history_working_dir(
        &self,
        profile_type: ProfileType,
        hash: &str,
    ) -> Result<std::path::PathBuf> {
        validate_profile_hash_for_path(hash)?;
        Ok(self
            .config
            .history_dir()
            .join(format!("{profile_type}_{hash}")))
    }

    pub async fn delete_profile_data(&self, profile_type: ProfileType, hash: &str) {
        if let Ok(directory) = self.history_working_dir(profile_type, hash) {
            let _ = tokio::fs::remove_dir_all(directory).await;
        }
    }

    pub fn user_id(&self) -> &'static str {
        HARD_CODED_USER_ID
    }

    /// 统计历史数据目录总字节数。
    pub async fn history_data_size_bytes(&self) -> u64 {
        let root = self.config.history_dir();
        tokio::task::spawn_blocking(move || directory_size(&root))
            .await
            .unwrap_or(0)
    }
}

fn directory_size(root: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            total += directory_size(&path);
        } else if let Ok(metadata) = entry.metadata() {
            total += metadata.len();
        }
    }
    total
}

pub fn validate_existing_file_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name == "."
        || name == ".."
        || name.contains('\0')
    {
        anyhow::bail!("文件名不合法");
    }
    Ok(())
}

pub fn validate_profile_hash_for_path(hash: &str) -> Result<()> {
    if hash.is_empty()
        || hash.contains('/')
        || hash.contains('\\')
        || hash.contains('\0')
        || hash == "."
        || hash == ".."
    {
        anyhow::bail!("Hash contains invalid path characters.");
    }
    if hash.len() > 256 {
        anyhow::bail!("Hash is too long.");
    }
    Ok(())
}
