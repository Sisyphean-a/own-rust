use std::path::Path;

use anyhow::Result;

use crate::core::model::{
    HistoryRecordDto, HistoryRecordUpdateDto, ProfilePersistentInfo, ProfileType, Timestamp,
};
use crate::core::profile::Profile;

#[derive(Clone, Debug)]
pub struct LocalRecord {
    pub id: i64,
    pub profile_type: ProfileType,
    pub hash: String,
    pub text: String,
    pub size: i64,
    pub transfer_data_file: Option<String>,
    pub transfer_data_hash: Option<String>,
    pub file_paths: Vec<String>,
    pub create_time: Timestamp,
    pub last_modified: Timestamp,
    pub last_accessed: Timestamp,
    pub starred: bool,
    pub pinned: bool,
    pub tags: Option<Vec<String>>,
    pub title: Option<String>,
    pub version: i32,
    pub is_deleted: bool,
    pub dirty: bool,
}

impl LocalRecord {
    pub fn profile_id(&self) -> String {
        format!("{}-{}", self.profile_type, self.hash)
    }

    pub fn to_dto(&self) -> HistoryRecordDto {
        HistoryRecordDto {
            tags: self.tags.clone(),
            title: self.title.clone(),
            hash: self.hash.clone(),
            text: self.text.clone(),
            profile_type: self.profile_type,
            create_time: self.create_time,
            last_modified: self.last_modified,
            last_accessed: self.last_accessed,
            starred: self.starred,
            pinned: self.pinned,
            size: self.size,
            has_data: self.transfer_data_file.is_some() || !self.file_paths.is_empty(),
            version: self.version,
            is_deleted: self.is_deleted,
        }
    }

    pub fn to_profile(&self, history_dir: &Path) -> Result<Profile> {
        Profile::from_persistent(
            &ProfilePersistentInfo {
                profile_type: self.profile_type,
                text: self.text.clone(),
                size: self.size,
                hash: self.hash.clone(),
                transfer_data_file: self.transfer_data_file.clone(),
                transfer_data_hash: self.transfer_data_hash.clone(),
                file_paths: self.file_paths.clone(),
            },
            history_dir,
        )
    }

    pub fn update_dto(&self) -> HistoryRecordUpdateDto {
        HistoryRecordUpdateDto {
            tags: self.tags.clone(),
            title: self.title.clone(),
            starred: Some(self.starred),
            pinned: Some(self.pinned),
            is_delete: Some(self.is_deleted),
            version: Some(self.version),
            last_modified: Some(self.last_modified),
            last_accessed: Some(self.last_accessed),
        }
    }
}
