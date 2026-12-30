use std::path::PathBuf;

use anyhow::{Result, bail};

use crate::core::history_rules::{normalize_tags, normalize_title, should_update};
use crate::core::model::{
    HistoryRecordDto, HistoryRecordUpdateDto, ProfileType, Timestamp, normalize_sha256,
};
use crate::core::profile::Profile;
use crate::server::db::{HARD_CODED_USER_ID, HistoryRecord};

use super::{HistoryError, HistoryService, UpdateOutcome};

impl HistoryService {
    pub async fn add_profile_record(&self, profile: &mut Profile) -> Result<(), HistoryError> {
        let persistent = profile.persist(&self.state.config.history_dir()).await?;
        let profile_hash = profile.ensure_hash().await?;
        let profile_type = profile.profile_type();
        let now = Timestamp::utc_now();

        if let Some(mut existing) = self.state.db.get(profile_type, &profile_hash)? {
            existing.last_accessed = now;
            existing.is_deleted = false;
            existing.last_modified = now;
            existing.transfer_data_file = persistent.transfer_data_file.clone().unwrap_or_default();
            existing.transfer_data_hash = persistent.transfer_data_hash.clone();
            existing.file_paths = persistent.file_paths.clone();
            existing.version += 1;
            self.state.db.update(&existing)?;
            self.state.broadcast_history(existing.to_dto());
            return Ok(());
        }

        let mut record = HistoryRecord {
            id: 0,
            user_id: HARD_CODED_USER_ID.to_string(),
            profile_type,
            text: persistent.text,
            size: persistent.size,
            transfer_data_file: persistent.transfer_data_file.unwrap_or_default(),
            transfer_data_hash: persistent.transfer_data_hash,
            file_paths: persistent.file_paths,
            hash: profile_hash,
            create_time: now,
            last_accessed: now,
            last_modified: now,
            starred: false,
            pinned: false,
            from: String::new(),
            tags: None,
            title: None,
            extra_data: None,
            version: 0,
            is_deleted: false,
        };
        record = self.state.db.insert(&record)?;
        self.state.broadcast_history(record.to_dto());
        Ok(())
    }

    pub async fn add_record_dto(
        &self,
        incoming: HistoryRecordDto,
        declared_transfer_data_hash: Option<String>,
        uploaded_data: Option<PathBuf>,
    ) -> Result<HistoryRecordDto, HistoryError> {
        if !matches!(
            incoming.profile_type,
            ProfileType::Text | ProfileType::File | ProfileType::Image | ProfileType::Group
        ) {
            return Err(HistoryError::bad_request("Type is invalid or missing"));
        }
        if incoming.hash.trim().is_empty() {
            return Err(HistoryError::bad_request("hash is required"));
        }
        let tags = match incoming.tags.as_ref() {
            Some(tags) => Some(normalize_tags(tags).map_err(HistoryError::BadRequest)?),
            None => None,
        };
        let title = normalize_title(incoming.title.as_deref()).map_err(HistoryError::BadRequest)?;
        let declared = normalize_sha256(declared_transfer_data_hash.as_deref())
            .map_err(HistoryError::BadRequest)?;

        if uploaded_data.is_none() && declared.is_some() {
            return Err(HistoryError::bad_request(
                "X-SyncClipboard-Transfer-Data-Hash cannot be set without transfer data",
            ));
        }

        let mut incoming = incoming;
        incoming.hash = incoming.hash.to_ascii_uppercase();
        incoming.tags = tags;
        incoming.title = title;
        incoming.create_time = Timestamp::from_utc(incoming.create_time.utc());
        incoming.last_modified = Timestamp::from_utc(incoming.last_modified.utc());
        incoming.last_accessed = Timestamp::from_utc(incoming.last_accessed.utc());
        validate_hash_for_path(&incoming.hash)
            .map_err(|error| HistoryError::bad_request(error.to_string()))?;
        validate_profile_name(&incoming)
            .map_err(|error| HistoryError::bad_request(error.to_string()))?;

        let guard = self.state.history_lock.lock().await;
        let result = self
            .add_record_dto_locked(incoming, declared, uploaded_data)
            .await;
        drop(guard);
        result
    }

    async fn add_record_dto_locked(
        &self,
        incoming: HistoryRecordDto,
        declared: Option<String>,
        uploaded_data: Option<PathBuf>,
    ) -> Result<HistoryRecordDto, HistoryError> {
        if let Some(mut existing) = self.state.db.get(incoming.profile_type, &incoming.hash)? {
            let restoring = existing.is_deleted && !incoming.is_deleted;
            if restoring {
                if let Some(path) = uploaded_data.as_deref() {
                    self.save_transfer_data(&mut existing, declared.as_deref(), path)
                        .await?;
                } else {
                    let mut profile = existing.to_profile(&self.state.config.history_dir())?;
                    if !profile.is_local_data_valid(true).await.unwrap_or(false) {
                        return Err(HistoryError::bad_request("Needs tranfer data."));
                    }
                }
            }

            let should_update = restoring
                || should_update(
                    existing.version,
                    incoming.version,
                    existing.last_modified,
                    incoming.last_modified,
                );

            let mut backfilled = false;
            if should_update {
                let version = incoming.version.max(existing.version + 1);
                let last_modified = resolve_modification_time(
                    &existing,
                    Some(incoming.is_deleted),
                    incoming.last_modified,
                );
                existing.create_time = Timestamp::from_utc(incoming.create_time.utc());
                existing.last_accessed = Timestamp::from_utc(incoming.last_accessed.utc());
                existing.last_modified = last_modified;
                existing.starred = incoming.starred;
                existing.pinned = incoming.pinned;
                existing.version = version;
                existing.is_deleted = incoming.is_deleted;
                if incoming.title.is_some() {
                    existing.title = incoming.title.clone();
                }
                if incoming.tags.is_some() {
                    existing.tags = incoming.tags.clone();
                }
            } else {
                if existing.tags.is_none()
                    && let Some(tags) = incoming.tags.as_ref().filter(|tags| !tags.is_empty())
                {
                    existing.tags = Some(tags.clone());
                    backfilled = true;
                }
                if existing.title.is_none()
                    && let Some(title) = incoming.title.as_ref().filter(|title| !title.is_empty())
                {
                    existing.title = Some(title.clone());
                    backfilled = true;
                }
            }

            if should_update || backfilled {
                self.state.db.update(&existing)?;
                self.state.broadcast_history(existing.to_dto());
                if should_update {
                    self.delete_profile_data_if_needed(&existing).await;
                }
            }
            return Ok(existing.to_dto());
        }

        let mut entity = HistoryRecord::new_from_dto(&incoming, HARD_CODED_USER_ID);
        if let Some(path) = uploaded_data.as_deref() {
            self.save_transfer_data(&mut entity, declared.as_deref(), path)
                .await?;
        } else {
            entity.transfer_data_hash = None;
            let mut profile = entity.to_profile(&self.state.config.history_dir())?;
            if !profile.is_local_data_valid(false).await.unwrap_or(false) {
                return Err(HistoryError::bad_request(
                    "Local data is missing or does not match the profile hash.",
                ));
            }
        }

        let saved = self.state.db.insert(&entity)?;
        self.state.broadcast_history(saved.to_dto());
        self.delete_profile_data_if_needed(&saved).await;
        Ok(saved.to_dto())
    }

    pub async fn update_record(
        &self,
        profile_type: ProfileType,
        hash_text: &str,
        dto: HistoryRecordUpdateDto,
    ) -> Result<Option<UpdateOutcome>, HistoryError> {
        let tags = match dto.tags.as_ref() {
            Some(tags) => Some(normalize_tags(tags).map_err(HistoryError::BadRequest)?),
            None => None,
        };
        let title = normalize_title(dto.title.as_deref()).map_err(HistoryError::BadRequest)?;

        let _guard = self.state.history_lock.lock().await;
        let hash = hash_text.to_ascii_uppercase();
        let Some(mut existing) = self.state.db.get(profile_type, &hash)? else {
            return Ok(None);
        };

        let version = dto.version.unwrap_or(existing.version + 1);
        let last_modified = dto.last_modified.unwrap_or_else(Timestamp::utc_now);
        let should = should_update(
            existing.version,
            version,
            existing.last_modified,
            last_modified,
        );
        if !should {
            let mut backfilled = false;
            if existing.tags.is_none()
                && let Some(tags) = tags.as_ref().filter(|tags| !tags.is_empty())
            {
                existing.tags = Some(tags.clone());
                backfilled = true;
            }
            if existing.title.is_none()
                && let Some(title) = title.as_ref().filter(|title| !title.is_empty())
            {
                existing.title = Some(title.clone());
                backfilled = true;
            }
            if backfilled {
                self.state.db.update(&existing)?;
                self.state.broadcast_history(existing.to_dto());
            }
            return Ok(Some(UpdateOutcome {
                updated: false,
                server: existing.to_dto(),
            }));
        }

        if dto.is_delete == Some(false)
            && existing.is_deleted
            && !existing.transfer_data_file.is_empty()
        {
            return Ok(None);
        }

        existing.last_modified = resolve_modification_time(&existing, dto.is_delete, last_modified);
        if tags.is_some() {
            existing.tags = tags;
        }
        if title.is_some() {
            existing.title = title;
        }
        if let Some(value) = dto.starred {
            existing.starred = value;
        }
        if let Some(value) = dto.pinned {
            existing.pinned = value;
        }
        if let Some(value) = dto.is_delete {
            existing.is_deleted = value;
        }
        if let Some(value) = dto.last_accessed {
            existing.last_accessed = Timestamp::from_utc(value.utc());
        }
        existing.version = version;
        self.state.db.update(&existing)?;
        self.state.broadcast_history(existing.to_dto());
        self.delete_profile_data_if_needed(&existing).await;
        Ok(Some(UpdateOutcome {
            updated: true,
            server: existing.to_dto(),
        }))
    }

    async fn delete_profile_data_if_needed(&self, record: &HistoryRecord) {
        if record.is_deleted {
            self.state
                .delete_profile_data(record.profile_type, &record.hash)
                .await;
        }
    }
}

fn resolve_modification_time(
    existing: &HistoryRecord,
    incoming_deleted: Option<bool>,
    incoming: Timestamp,
) -> Timestamp {
    let latest = if existing.last_modified > incoming {
        existing.last_modified
    } else {
        incoming
    };
    // 删除标记的保留期从服务端接受状态切换时起算，不能沿用离线客户端的旧时间。
    if incoming_deleted.is_none_or(|deleted| deleted == existing.is_deleted) {
        return latest;
    }
    let now = Timestamp::utc_now();
    if now > latest { now } else { latest }
}

fn validate_hash_for_path(hash: &str) -> Result<()> {
    if hash.contains('/') || hash.contains('\\') || hash.contains('\0') {
        bail!("Hash contains invalid path characters.");
    }
    Ok(())
}

fn validate_profile_name(dto: &HistoryRecordDto) -> Result<()> {
    match dto.profile_type {
        ProfileType::File | ProfileType::Image
            if dto.text.is_empty()
                || dto.text == "."
                || dto.text == ".."
                || dto.text.contains('/')
                || dto.text.contains('\\')
                || dto.text.contains('\0') =>
        {
            bail!("Invalid file name.");
        }
        _ => {}
    }
    Ok(())
}
