use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::Duration as ChronoDuration;

use crate::core::model::{ProfileType, Timestamp};
use crate::server::db::{HARD_CODED_USER_ID, HistoryRecord};

use super::{HistoryError, HistoryService};

impl HistoryService {
    pub async fn clear_all(&self) -> Result<usize, HistoryError> {
        let _guard = self.state.history_lock.lock().await;
        let records = self.state.db.all_for_user(HARD_CODED_USER_ID)?;
        let count = records.len();
        let ids: Vec<i64> = records.iter().map(|record| record.id).collect();
        self.state.db.delete_ids(&ids)?;
        self.state.invalidate_current_profile();
        for record in records {
            self.state
                .delete_profile_data(record.profile_type, &record.hash)
                .await;
        }
        Ok(count)
    }

    pub async fn cleanup_deleted(&self) -> Result<usize> {
        let _guard = self.state.history_lock.lock().await;
        let cutoff = Timestamp::from_utc(chrono::Utc::now() - ChronoDuration::days(30));
        let records = self.state.db.all_for_user(HARD_CODED_USER_ID)?;
        let expired: Vec<HistoryRecord> = records
            .into_iter()
            .filter(|record| record.is_deleted && record.last_modified < cutoff)
            .collect();
        let ids: Vec<i64> = expired.iter().map(|record| record.id).collect();
        self.state.db.delete_ids(&ids)?;
        for record in &expired {
            self.state
                .delete_profile_data(record.profile_type, &record.hash)
                .await;
        }
        Ok(expired.len())
    }

    pub async fn cleanup_retention(&self) -> Result<usize> {
        let minutes = self.state.config.history_retention_minutes;
        if minutes == 0 {
            return Ok(0);
        }
        let _guard = self.state.history_lock.lock().await;
        let cutoff =
            Timestamp::from_utc(chrono::Utc::now() - ChronoDuration::minutes(minutes as i64));
        let records = self.state.db.all_for_user(HARD_CODED_USER_ID)?;
        let candidates: Vec<HistoryRecord> = records
            .into_iter()
            .filter(|record| {
                record.last_activity() < cutoff
                    && record.is_auto_deletable(
                        self.state.config.protect_tagged_records,
                        self.state.config.protect_titled_records,
                    )
            })
            .collect();
        self.soft_delete_and_notify(&candidates).await
    }

    pub async fn cleanup_max_count(&self) -> Result<usize> {
        let max_count = self.state.config.max_saved_history_count;
        if max_count == 0 {
            return Ok(0);
        }
        let _guard = self.state.history_lock.lock().await;
        let records = self.state.db.all_for_user(HARD_CODED_USER_ID)?;
        let active_count = records.iter().filter(|record| !record.is_deleted).count();
        if active_count as u32 <= max_count {
            return Ok(0);
        }
        let mut candidates: Vec<HistoryRecord> = records
            .into_iter()
            .filter(|record| {
                record.is_auto_deletable(
                    self.state.config.protect_tagged_records,
                    self.state.config.protect_titled_records,
                )
            })
            .collect();
        candidates.sort_by_key(|record| record.last_activity());
        let take = (active_count as u32 - max_count) as usize;
        candidates.truncate(take);
        self.soft_delete_and_notify(&candidates).await
    }

    async fn soft_delete_and_notify(&self, records: &[HistoryRecord]) -> Result<usize> {
        if records.is_empty() {
            return Ok(0);
        }
        let updated = self.state.db.mark_deleted(records)?;
        for record in &updated {
            self.state.broadcast_history(record.to_dto());
            self.state
                .delete_profile_data(record.profile_type, &record.hash)
                .await;
        }
        Ok(updated.len())
    }

    pub async fn cleanup_orphaned_folders(&self) -> Result<usize> {
        let root = self.state.config.history_dir();
        let known = self.state.db.active_profile_keys()?;
        let mut entries = tokio::fs::read_dir(&root)
            .await
            .with_context(|| format!("无法读取历史目录 {}", root.display()))?;
        let mut removed = 0;
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some((type_text, hash)) = name.split_once('_') else {
                continue;
            };
            let Some(profile_type) = ProfileType::parse(type_text) else {
                continue;
            };
            if known.contains(&(profile_type as i32, hash.to_ascii_uppercase())) {
                continue;
            }
            // 快照只用于跳过已知目录，删除前必须等落盘中的上传或恢复完成并重新查库。
            let _guard = self.state.history_lock.lock().await;
            if self
                .state
                .db
                .get(profile_type, hash)?
                .is_some_and(|record| !record.is_deleted)
            {
                continue;
            }
            let path = entry.path();
            match entry.file_type().await {
                Ok(kind) if kind.is_dir() => {}
                Ok(_) => continue,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            }
            match tokio::fs::remove_dir_all(&path).await {
                Ok(()) => removed += 1,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("无法清理历史目录 {}", path.display()));
                }
            }
        }
        Ok(removed)
    }
}

/// 供清理任务使用的时间窗口：返回文件系统目录的总大小。
pub async fn directory_size(root: PathBuf) -> u64 {
    tokio::task::spawn_blocking(move || {
        fn walk(root: &Path) -> u64 {
            let mut total = 0;
            let Ok(entries) = std::fs::read_dir(root) else {
                return 0;
            };
            for entry in entries.flatten() {
                if let Ok(metadata) = entry.metadata() {
                    if metadata.is_dir() {
                        total += walk(&entry.path());
                    } else {
                        total += metadata.len();
                    }
                }
            }
            total
        }
        walk(&root)
    })
    .await
    .unwrap_or(0)
}
