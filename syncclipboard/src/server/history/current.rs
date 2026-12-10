use std::path::Path;

use crate::core::hash;
use crate::core::model::{FileHashInfo, ProfileDto, Timestamp, normalize_sha256};
use crate::core::profile::Profile;
use crate::server::db::HistoryRecord;
use crate::server::state::validate_existing_file_name;

use super::{HistoryError, HistoryService};

impl HistoryService {
    pub async fn get_current_profile_dto(&self) -> Result<ProfileDto, HistoryError> {
        Ok(self.state.load_current_profile().await?)
    }

    pub async fn put_current_profile(&self, dto: ProfileDto) -> Result<(), HistoryError> {
        let _guard = self.state.history_lock.lock().await;
        let transfer_hash = normalize_sha256(dto.transfer_data_hash.as_deref())
            .map_err(HistoryError::BadRequest)?;
        if !dto.has_data && transfer_hash.is_some() {
            return Err(HistoryError::bad_request(
                "TransferDataHash cannot be set when HasData is false",
            ));
        }

        let mut normalized = dto.clone();
        normalized.transfer_data_hash = transfer_hash.clone();

        if !normalized.hash.trim().is_empty()
            && let Some(mut existing) = self
                .state
                .db
                .get(normalized.profile_type, &normalized.hash)?
            && !existing.is_deleted
        {
            let now = Timestamp::utc_now();
            existing.last_modified = now;
            existing.last_accessed = now;
            existing.version += 1;
            self.state.db.update(&existing)?;
            self.state.broadcast_history(existing.to_dto());
            self.save_existing_profile_as_current(&existing).await?;
            return Ok(());
        }

        let mut create_dto = normalized.clone();
        create_dto.transfer_data_hash = None;
        let mut profile = Profile::from_dto(&create_dto)
            .map_err(|error| HistoryError::bad_request(error.to_string()))?;

        if !normalized.has_data && !profile.is_local_data_valid(false).await.unwrap_or(false) {
            return Err(HistoryError::bad_request(
                "Inline data does not match the profile hash.",
            ));
        }

        if normalized.has_data {
            let data_name = normalized
                .data_name
                .as_deref()
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    HistoryError::bad_request(
                        "DataName cannot be null or empty when HasData is true",
                    )
                })?;
            let file_name = Path::new(data_name)
                .file_name()
                .and_then(|value| value.to_str())
                .ok_or_else(|| HistoryError::bad_request("Invalid data name."))?;
            validate_existing_file_name(file_name)
                .map_err(|_| HistoryError::bad_request("Invalid data name."))?;
            let source = self.state.config.file_dir().join(file_name);
            if !source.is_file() {
                return Err(HistoryError::NotFound);
            }
            let actual_hash = hash::sha256_file_upper(&source).await?;
            if let Some(expected) = &transfer_hash
                && !actual_hash.eq_ignore_ascii_case(expected)
            {
                return Err(HistoryError::bad_request("Hash is not match data."));
            }
            profile
                .set_and_move_transfer_data(
                    &self.state.config.history_dir(),
                    &FileHashInfo::new(source, actual_hash),
                    true,
                )
                .await
                .map_err(|_| HistoryError::bad_request("Hash is not match data."))?;
        }

        self.add_profile_record(&mut profile).await?;
        self.state.save_current_profile(&mut profile).await?;
        Ok(())
    }

    async fn save_existing_profile_as_current(
        &self,
        record: &HistoryRecord,
    ) -> Result<(), HistoryError> {
        let mut profile = record.to_profile(&self.state.config.history_dir())?;
        self.state.save_current_profile(&mut profile).await?;
        Ok(())
    }
}
