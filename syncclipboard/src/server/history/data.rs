use std::path::{Path, PathBuf};

use crate::core::hash;
use crate::core::model::FileHashInfo;
use crate::core::profile::working_dir;
use crate::server::db::{HARD_CODED_USER_ID, HistoryRecord};

use super::{HistoryError, HistoryService, parse_profile_id};

impl HistoryService {
    pub(super) async fn save_transfer_data(
        &self,
        entity: &mut HistoryRecord,
        declared: Option<&str>,
        uploaded_path: &Path,
    ) -> Result<(), HistoryError> {
        entity.transfer_data_hash = None;
        let mut profile = entity.to_profile(&self.state.config.history_dir())?;
        let save_path = profile
            .get_transfer_data_save_path(&self.state.config.history_dir())
            .await?
            .ok_or_else(|| {
                HistoryError::Unprocessable("Profile does not support transfer data.".into())
            })?;

        if let Some(parent) = save_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        // 上传先写入临时文件，校验失败时不会留下半成品。
        let move_result = if uploaded_path == save_path {
            Ok(())
        } else {
            if save_path.exists() {
                let _ = tokio::fs::remove_file(&save_path).await;
            }
            match tokio::fs::rename(uploaded_path, &save_path).await {
                Ok(()) => Ok(()),
                Err(_) => tokio::fs::copy(uploaded_path, &save_path)
                    .await
                    .map(|_| ())
                    .map_err(HistoryError::from),
            }
        };
        if let Err(error) = move_result {
            cleanup_rejected_data(&save_path).await;
            return Err(error);
        }

        let actual_hash = match hash::sha256_file_upper(&save_path).await {
            Ok(value) => value,
            Err(error) => {
                cleanup_rejected_data(&save_path).await;
                return Err(HistoryError::from(error));
            }
        };
        if let Some(expected) = declared
            && !actual_hash.eq_ignore_ascii_case(expected)
        {
            cleanup_rejected_data(&save_path).await;
            return Err(HistoryError::Unprocessable(
                "History transfer data failed validation.".into(),
            ));
        }

        let set_result = profile
            .set_transfer_data(
                &FileHashInfo::new(save_path.clone(), actual_hash.clone()),
                true,
            )
            .await;
        if let Err(error) = set_result {
            cleanup_rejected_data(&save_path).await;
            return Err(HistoryError::Unprocessable(format!(
                "History transfer data failed validation. {error}"
            )));
        }

        let persistent = match profile.persist(&self.state.config.history_dir()).await {
            Ok(value) => value,
            Err(error) => {
                cleanup_rejected_data(&save_path).await;
                return Err(HistoryError::from(error));
            }
        };
        entity.update_local_data(&persistent, persistent.transfer_data_hash.clone());
        Ok(())
    }

    pub async fn get_transfer_data(
        &self,
        profile_id: &str,
    ) -> Result<Option<FileHashInfo>, HistoryError> {
        let Some((profile_type, hash)) = parse_profile_id(profile_id) else {
            return Err(HistoryError::bad_request(
                "Invalid profileId format. Expected format: 'Type-Hash'",
            ));
        };
        if hash.is_empty() {
            return Err(HistoryError::bad_request(
                "Invalid profileId format. Expected format: 'Type-Hash'",
            ));
        }
        let _guard = self.state.history_lock.lock().await;
        let Some(mut record) = self.state.db.get(profile_type, &hash)? else {
            return Ok(None);
        };
        let mut profile = record.to_profile(&self.state.config.history_dir())?;
        let transfer = match profile
            .prepare_transfer_data(&self.state.config.history_dir())
            .await
        {
            Ok(value) => value,
            Err(_) => {
                return Err(HistoryError::Unprocessable(
                    "Stored transfer data is invalid and cannot be regenerated.".into(),
                ));
            }
        };
        let Some(transfer) = transfer else {
            return Ok(None);
        };
        let persistent = profile.persist(&self.state.config.history_dir()).await?;
        record.update_local_data(&persistent, persistent.transfer_data_hash.clone());
        self.state.db.update(&record)?;
        Ok(Some(transfer))
    }

    pub async fn recent_transfer_file(
        &self,
        file_name: &str,
    ) -> Result<Option<PathBuf>, HistoryError> {
        let normalized = file_name.replace('\\', "/");
        let candidates = match normalized.rsplit('/').next() {
            Some(value) => value.to_string(),
            None => return Ok(None),
        };
        let mut records = self.state.db.all_for_user(HARD_CODED_USER_ID)?;
        records.sort_by_key(|record| std::cmp::Reverse(record.last_accessed));
        for record in records {
            if record.transfer_data_file.is_empty() {
                continue;
            }
            let stored = Path::new(&record.transfer_data_file);
            let stored_name = stored
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or_default();
            if stored_name != candidates {
                continue;
            }
            let directory = working_dir(
                &self.state.config.history_dir(),
                record.profile_type,
                &record.hash,
            );
            let path = if stored.is_absolute() {
                stored.to_path_buf()
            } else {
                directory.join(stored)
            };
            if path.is_file() {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }
}

async fn cleanup_rejected_data(path: &Path) {
    let _ = tokio::fs::remove_file(path).await;
    if let Some(directory) = path.parent() {
        let _ = tokio::fs::remove_dir(directory).await;
    }
}
