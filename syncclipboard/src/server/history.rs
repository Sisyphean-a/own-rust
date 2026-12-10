//! 历史记录写入、查询、版本冲突、传输数据校验与自动清理。
use unicode_normalization::UnicodeNormalization;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, bail};
use chrono::Duration as ChronoDuration;

use crate::core::hash;
use crate::core::history_rules::{
    normalize_tag_names, normalize_tags, normalize_title, should_update,
};
use crate::core::model::{
    FileHashInfo, HistoryQueryDto, HistoryRecordDto, HistoryRecordUpdateDto, HistoryStatisticsDto,
    ProfileDto, ProfileType, ProfileTypeFilter, Timestamp, normalize_sha256,
};
use crate::core::profile::{Profile, working_dir};
use crate::server::db::{HARD_CODED_USER_ID, HistoryRecord};
use crate::server::state::{ServerState, validate_existing_file_name};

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

    async fn save_transfer_data(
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

    pub async fn get_record(
        &self,
        profile_type: ProfileType,
        hash: &str,
    ) -> Result<Option<HistoryRecordDto>, HistoryError> {
        Ok(self
            .state
            .db
            .get(profile_type, &hash.to_ascii_uppercase())?
            .map(|record| record.to_dto()))
    }

    pub async fn get_record_by_profile_id(
        &self,
        profile_id: &str,
    ) -> Result<Option<HistoryRecordDto>, HistoryError> {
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
        self.get_record(profile_type, &hash).await
    }

    pub async fn query(
        &self,
        query: HistoryQueryDto,
    ) -> Result<Vec<HistoryRecordDto>, HistoryError> {
        let mut query = query;
        if query.page < 1 {
            query.page = 1;
        }
        if let (Some(before), Some(after)) = (query.before, query.after)
            && after >= before
        {
            return Err(HistoryError::bad_request("after must be less than before"));
        }

        let tag_names = match query.tags.as_ref() {
            Some(tags) => normalize_tag_names(tags).map_err(HistoryError::BadRequest)?,
            None => Vec::new(),
        };
        if !tag_names.is_empty() && query.only_untagged {
            return Err(HistoryError::bad_request(
                "A tag and untagged filter cannot be combined.",
            ));
        }
        let tag_set: HashSet<String> = tag_names.into_iter().collect();

        let mut records = self.state.db.all_for_user(HARD_CODED_USER_ID)?;
        let included_types = query.types.included_types();
        if query.types != ProfileTypeFilter::ALL && included_types.is_empty() {
            return Ok(Vec::new());
        }

        let search_text = query
            .search_text
            .as_deref()
            .filter(|value| !value.is_empty());
        let folded_text = search_text.map(ascii_lower);
        let folded_title = search_text.map(|term| {
            let normalized: String = term.nfc().collect();
            ascii_lower(&normalized)
        });

        records.retain(|record| {
            if !query.types.contains(record.profile_type) {
                return false;
            }
            if !tag_set.is_empty() {
                let matches_tag = record
                    .tags
                    .as_ref()
                    .map(|tags| tags.iter().any(|tag| tag_set.contains(tag)))
                    .unwrap_or(false);
                if !matches_tag {
                    return false;
                }
            }
            if query.only_untagged
                && record
                    .tags
                    .as_ref()
                    .map(|tags| !tags.is_empty())
                    .unwrap_or(false)
            {
                return false;
            }
            if let Some(starred) = query.starred
                && record.starred != starred
            {
                return false;
            }
            if let Some(modified_after) = query.modified_after
                && record.last_modified < modified_after
            {
                return false;
            }
            let activity = if query.sort_by_last_accessed {
                record.last_accessed
            } else {
                record.create_time
            };
            if let Some(after) = query.after
                && activity < after
            {
                return false;
            }
            if let Some(before) = query.before
                && activity >= before
            {
                return false;
            }
            if let Some(folded) = &folded_text
                && !ascii_lower(&record.text).contains(folded)
            {
                let title_matches = query.search_titles
                    && folded_title.as_ref().is_some_and(|title_term| {
                        record
                            .title
                            .as_deref()
                            .map(ascii_lower)
                            .map(|title| title.contains(title_term))
                            .unwrap_or(false)
                    });
                if !title_matches {
                    return false;
                }
            }
            true
        });

        records.sort_by(|left, right| {
            let (left_time, right_time) = if query.sort_by_last_accessed {
                (left.last_accessed, right.last_accessed)
            } else {
                (left.create_time, right.create_time)
            };
            right_time
                .cmp(&left_time)
                .then_with(|| right.id.cmp(&left.id))
        });

        let page_size = 50i64;
        let skip = (query.page as i64 - 1) * page_size;
        Ok(records
            .into_iter()
            .skip(skip.max(0) as usize)
            .take(page_size as usize)
            .map(|record| record.to_dto())
            .collect())
    }

    pub async fn statistics(&self) -> Result<HistoryStatisticsDto, HistoryError> {
        let records = self.state.db.all_for_user(HARD_CODED_USER_ID)?;
        let total_count = records.len() as i32;
        let starred_count = records.iter().filter(|record| record.starred).count() as i32;
        let deleted_count = records.iter().filter(|record| record.is_deleted).count() as i32;
        let active_count = total_count - deleted_count;
        let total_file_size_bytes = self.state.history_data_size_bytes().await;
        let mut total_file_size_mb = total_file_size_bytes as f64 / (1024.0 * 1024.0);
        total_file_size_mb = (total_file_size_mb * 100.0).round_ties_even() / 100.0;
        if total_file_size_bytes > 0 && total_file_size_mb == 0.0 {
            total_file_size_mb = 0.01;
        }
        Ok(HistoryStatisticsDto {
            active_count,
            starred_count,
            deleted_count,
            total_count,
            total_file_size_mb,
        })
    }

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

    async fn delete_profile_data_if_needed(&self, record: &HistoryRecord) {
        if record.is_deleted {
            self.state
                .delete_profile_data(record.profile_type, &record.hash)
                .await;
        }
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
        let Ok(entries) = std::fs::read_dir(&root) else {
            return Ok(0);
        };
        let records = self.state.db.all_for_user(HARD_CODED_USER_ID)?;
        let known: HashSet<(ProfileType, String)> = records
            .iter()
            .filter(|record| !record.is_deleted)
            .map(|record| (record.profile_type, record.hash.clone()))
            .collect();
        let mut removed = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let Some((type_text, hash)) = name.split_once('_') else {
                continue;
            };
            let Some(profile_type) = ProfileType::parse(type_text) else {
                continue;
            };
            if !known.contains(&(profile_type, hash.to_string()))
                && tokio::fs::remove_dir_all(&path).await.is_ok()
            {
                removed += 1;
            }
        }
        Ok(removed)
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
    if !existing.is_deleted || incoming_deleted != Some(false) {
        return latest;
    }
    let now = Timestamp::utc_now();
    if now > latest { now } else { latest }
}

fn ascii_lower(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_uppercase() {
                character.to_ascii_lowercase()
            } else {
                character
            }
        })
        .collect()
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

async fn cleanup_rejected_data(path: &Path) {
    let _ = tokio::fs::remove_file(path).await;
    if let Some(directory) = path.parent() {
        let _ = tokio::fs::remove_dir(directory).await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_id_parsing_is_exact() {
        let (kind, hash) = parse_profile_id("Text-ABC-DEF").unwrap();
        assert_eq!(kind, ProfileType::Text);
        assert_eq!(hash, "ABC-DEF");
        assert!(parse_profile_id("text-ABC").is_none());
        assert!(parse_profile_id("Text").is_none());
    }
}
