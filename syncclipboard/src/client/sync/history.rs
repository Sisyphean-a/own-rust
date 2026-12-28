use anyhow::Result;

use crate::client::api::UpdateHistoryResult;
use crate::core::model::HistoryRecordDto;

use super::{EngineEvent, SyncEngine};

impl SyncEngine {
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
        let mut changes = crate::client::history::HistoryChanges::default();
        for dto in &remote {
            if dto.is_deleted
                && let Some(local) = self.history.get(dto.profile_type, &dto.hash)?
                && !local.dirty
            {
                self.history.delete_local_data(&local)?;
            }
            self.history.merge_remote(dto, &mut changes)?;
        }
        let pushed = self.flush_dirty_history().await?;
        self.emit(EngineEvent::HistorySynced {
            checked: remote.len(),
            added: changes.added,
            updated: changes.updated,
            processed_local: pushed,
        });
        Ok(remote.len())
    }

    pub(super) async fn apply_remote_history(&self, dto: HistoryRecordDto) -> Result<()> {
        if dto.is_deleted
            && let Some(local) = self.history.get(dto.profile_type, &dto.hash)?
            && !local.dirty
        {
            self.history.delete_local_data(&local)?;
        }
        let _ = self.history.upsert_remote(&dto)?;
        Ok(())
    }
}
