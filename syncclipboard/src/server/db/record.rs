use std::path::Path;

use anyhow::Result;

use crate::core::model::{HistoryRecordDto, ProfilePersistentInfo, ProfileType, Timestamp};
use crate::core::profile::Profile;

#[derive(Clone, Debug)]
pub struct HistoryRecord {
    pub id: i64,
    pub user_id: String,
    pub profile_type: ProfileType,
    pub text: String,
    pub size: i64,
    pub transfer_data_file: String,
    pub transfer_data_hash: Option<String>,
    pub file_paths: Vec<String>,
    pub hash: String,
    pub create_time: Timestamp,
    pub last_accessed: Timestamp,
    pub last_modified: Timestamp,
    pub starred: bool,
    pub pinned: bool,
    pub from: String,
    pub tags: Option<Vec<String>>,
    pub title: Option<String>,
    pub extra_data: Option<String>,
    pub version: i32,
    pub is_deleted: bool,
}

impl HistoryRecord {
    pub fn new_from_dto(dto: &HistoryRecordDto, user_id: &str) -> Self {
        Self {
            id: 0,
            user_id: user_id.to_string(),
            profile_type: dto.profile_type,
            text: dto.text.clone(),
            size: dto.size,
            transfer_data_file: String::new(),
            transfer_data_hash: None,
            file_paths: Vec::new(),
            hash: dto.hash.to_ascii_uppercase(),
            create_time: Timestamp::from_utc(dto.create_time.utc()),
            last_accessed: Timestamp::from_utc(dto.last_accessed.utc()),
            last_modified: Timestamp::from_utc(dto.last_modified.utc()),
            starred: dto.starred,
            pinned: dto.pinned,
            from: String::new(),
            tags: dto.tags.clone(),
            title: dto.title.clone(),
            extra_data: None,
            version: dto.version,
            is_deleted: dto.is_deleted,
        }
    }

    pub fn to_dto(&self) -> HistoryRecordDto {
        HistoryRecordDto {
            tags: self.tags.clone(),
            title: self.title.clone(),
            hash: self.hash.clone(),
            text: self.text.clone(),
            profile_type: self.profile_type,
            create_time: Timestamp::from_utc(self.create_time.utc()),
            last_modified: Timestamp::from_utc(self.last_modified.utc()),
            last_accessed: Timestamp::from_utc(self.last_accessed.utc()),
            starred: self.starred,
            pinned: self.pinned,
            size: self.size,
            has_data: !self.file_paths.is_empty() || !self.transfer_data_file.is_empty(),
            version: self.version,
            is_deleted: self.is_deleted,
        }
    }

    pub fn to_update_dto(&self) -> crate::core::model::HistoryRecordUpdateDto {
        crate::core::model::HistoryRecordUpdateDto {
            tags: self.tags.clone(),
            title: self.title.clone(),
            starred: Some(self.starred),
            pinned: Some(self.pinned),
            is_delete: Some(self.is_deleted),
            version: Some(self.version),
            last_modified: Some(Timestamp::from_utc(self.last_modified.utc())),
            last_accessed: Some(Timestamp::from_utc(self.last_accessed.utc())),
        }
    }

    pub fn to_profile(&self, persistent_dir: &Path) -> Result<Profile> {
        Profile::from_persistent(
            &ProfilePersistentInfo {
                profile_type: self.profile_type,
                text: self.text.clone(),
                size: self.size,
                hash: self.hash.clone(),
                transfer_data_file: if self.transfer_data_file.is_empty() {
                    None
                } else {
                    Some(self.transfer_data_file.clone())
                },
                transfer_data_hash: self.transfer_data_hash.clone(),
                file_paths: self.file_paths.clone(),
            },
            persistent_dir,
        )
    }

    pub fn update_local_data(
        &mut self,
        persistent: &ProfilePersistentInfo,
        transfer_hash: Option<String>,
    ) {
        self.transfer_data_file = persistent.transfer_data_file.clone().unwrap_or_default();
        self.transfer_data_hash = transfer_hash;
        self.file_paths = persistent.file_paths.clone();
        self.text = persistent.text.clone();
        self.size = persistent.size;
        self.hash = persistent.hash.clone();
    }

    pub fn last_activity(&self) -> Timestamp {
        if self.last_modified > self.last_accessed {
            self.last_modified
        } else {
            self.last_accessed
        }
    }

    pub fn is_auto_deletable(&self, protect_tagged: bool, protect_titled: bool) -> bool {
        !self.starred
            && !self.pinned
            && !self.is_deleted
            && (!protect_tagged
                || self
                    .tags
                    .as_deref()
                    .map(|tags| tags.is_empty())
                    .unwrap_or(true))
            && (!protect_titled || self.title.as_deref().map(str::is_empty).unwrap_or(true))
    }
}
