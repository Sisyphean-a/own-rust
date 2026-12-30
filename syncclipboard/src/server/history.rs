//! 历史服务的入口、错误和 profile ID 解析。

mod current;
mod data;
mod query;
mod retention;
mod write;

use std::sync::Arc;

use crate::core::model::{HistoryRecordDto, HistoryRecordUpdateDto, ProfileType};
use crate::server::state::ServerState;

pub use retention::directory_size;

#[derive(Debug)]
pub enum HistoryError {
    BadRequest(String),
    NotFound,
    Conflict(HistoryRecordUpdateDto),
    Unprocessable(String),
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for HistoryError {
    fn from(value: anyhow::Error) -> Self {
        Self::Internal(value)
    }
}

impl From<std::io::Error> for HistoryError {
    fn from(value: std::io::Error) -> Self {
        Self::Internal(value.into())
    }
}

impl HistoryError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self::BadRequest(message.into())
    }
}

pub struct UpdateOutcome {
    pub updated: bool,
    pub server: HistoryRecordDto,
}

pub struct HistoryService {
    state: Arc<ServerState>,
}

impl HistoryService {
    pub fn new(state: Arc<ServerState>) -> Self {
        Self { state }
    }
}

pub fn parse_profile_id(profile_id: &str) -> Option<(ProfileType, String)> {
    let (type_text, hash) = profile_id.split_once('-')?;
    let profile_type = match type_text {
        "Text" => ProfileType::Text,
        "File" => ProfileType::File,
        "Image" => ProfileType::Image,
        "Group" => ProfileType::Group,
        "Unknown" => ProfileType::Unknown,
        "None" => ProfileType::None,
        "0" => ProfileType::Text,
        "1" => ProfileType::File,
        "2" => ProfileType::Image,
        "3" => ProfileType::Group,
        "4" => ProfileType::Unknown,
        "5" => ProfileType::None,
        _ => return None,
    };
    Some((profile_type, hash.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::core::model::Timestamp;
    use crate::server::config::{ConfigOverrides, ServerConfig};
    use crate::server::db::{HARD_CODED_USER_ID, HistoryRecord};

    async fn test_state(temp: &tempfile::TempDir) -> Arc<ServerState> {
        let config = ServerConfig::load(ConfigOverrides {
            content_root: Some(temp.path().to_owned()),
            username: Some("user".into()),
            password: Some("pass".into()),
            ..Default::default()
        })
        .unwrap();
        ServerState::new(config).await.unwrap()
    }

    #[tokio::test]
    async fn orphan_cleanup_preserves_pending_write_and_removes_unreferenced_folder() {
        let temp = tempfile::tempdir().unwrap();
        let state = test_state(&temp).await;
        let service = HistoryService::new(state.clone());
        let record = HistoryRecordDto {
            profile_type: ProfileType::File,
            hash: "A".repeat(64),
            ..Default::default()
        };
        let pending = state
            .history_working_dir(record.profile_type, &record.hash)
            .unwrap();
        let orphan = state
            .history_working_dir(ProfileType::File, &"B".repeat(64))
            .unwrap();

        // 模拟文件已落盘、数据库尚未提交的写入，在此窗口让清理先运行。
        let guard = state.history_lock.lock().await;
        std::fs::create_dir(&pending).unwrap();
        std::fs::create_dir(&orphan).unwrap();
        let (removed, ()) = tokio::join!(
            biased;
            service.cleanup_orphaned_folders(),
            async {
                state.db.insert(&HistoryRecord::new_from_dto(&record, HARD_CODED_USER_ID)).unwrap();
                drop(guard);
            }
        );
        assert!(pending.is_dir());
        assert!(!orphan.exists());
        assert_eq!(removed.unwrap(), 1);
    }

    #[tokio::test]
    async fn deleting_old_history_keeps_a_fresh_tombstone() {
        let temp = tempfile::tempdir().unwrap();
        let state = test_state(&temp).await;
        let service = HistoryService::new(state.clone());
        let old = Timestamp::from_utc(chrono::Utc::now() - chrono::Duration::days(60));
        let record = HistoryRecordDto {
            profile_type: ProfileType::Text,
            hash: crate::core::hash::sha256_hex_upper(b"old"),
            text: "old".into(),
            last_modified: old,
            ..Default::default()
        };
        service
            .add_record_dto(record.clone(), None, None)
            .await
            .unwrap();
        let outcome = service
            .update_record(
                record.profile_type,
                &record.hash,
                HistoryRecordUpdateDto {
                    is_delete: Some(true),
                    last_modified: Some(old),
                    version: Some(record.version + 1),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert!(outcome.updated);
        assert_eq!(service.cleanup_deleted().await.unwrap(), 0);
        assert!(
            state
                .db
                .get(record.profile_type, &record.hash)
                .unwrap()
                .unwrap()
                .is_deleted
        );
    }

    #[test]
    fn profile_id_parsing_is_exact() {
        let (kind, hash) = parse_profile_id("Text-ABC-DEF").unwrap();
        assert_eq!(kind, ProfileType::Text);
        assert_eq!(hash, "ABC-DEF");
        assert!(parse_profile_id("text-ABC").is_none());
        assert!(parse_profile_id("Text").is_none());
    }
}
