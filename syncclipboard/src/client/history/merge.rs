use std::path::Path;

use anyhow::Result;

use crate::core::history_rules::{normalize_tags, normalize_title, should_update};
use crate::core::model::{
    HistoryRecordDto, HistoryRecordUpdateDto, ProfilePersistentInfo, ProfileType, Timestamp,
};
use crate::core::profile::{Profile, working_dir};

use super::{ClientHistoryStore, LocalRecord};

fn remote_is_unchanged(existing: &LocalRecord, dto: &HistoryRecordDto) -> bool {
    existing.profile_type == dto.profile_type
        && existing.hash.eq_ignore_ascii_case(&dto.hash)
        && existing.text == dto.text
        && existing.size == dto.size
        && existing.create_time == dto.create_time
        && existing.last_modified == dto.last_modified
        && existing.last_accessed == dto.last_accessed
        && existing.starred == dto.starred
        && existing.pinned == dto.pinned
        && existing.tags == dto.tags
        && existing.title == dto.title
        && existing.version == dto.version
        && existing.is_deleted == dto.is_deleted
}

#[derive(Default)]
pub(crate) struct HistoryChanges {
    pub added: usize,
    pub updated: usize,
}

impl ClientHistoryStore {
    pub fn upsert_remote(&self, dto: &HistoryRecordDto) -> Result<Option<LocalRecord>> {
        self.merge_remote(dto, &mut HistoryChanges::default())
    }

    pub(crate) fn merge_remote(
        &self,
        dto: &HistoryRecordDto,
        changes: &mut HistoryChanges,
    ) -> Result<Option<LocalRecord>> {
        let existing = self.get(dto.profile_type, &dto.hash)?;
        let Some(existing) = existing else {
            let record = LocalRecord {
                id: 0,
                profile_type: dto.profile_type,
                hash: dto.hash.to_ascii_uppercase(),
                text: dto.text.clone(),
                size: dto.size,
                transfer_data_file: None,
                transfer_data_hash: None,
                file_paths: Vec::new(),
                create_time: dto.create_time,
                last_modified: dto.last_modified,
                last_accessed: dto.last_accessed,
                starred: dto.starred,
                pinned: dto.pinned,
                tags: dto.tags.clone(),
                title: dto.title.clone(),
                version: dto.version,
                is_deleted: dto.is_deleted,
                dirty: false,
            };
            let inserted = self.insert_or_replace(&record)?;
            // 首次收到的删除标记不是用户能看到的新增记录。
            if !dto.is_deleted {
                changes.added += 1;
            }
            return Ok(Some(inserted));
        };

        if existing.dirty {
            // 本地有未推送的改动，等待推送后用服务端结果覆盖。
            return Ok(Some(existing));
        }
        if remote_is_unchanged(&existing, dto) {
            // 全量同步会反复看到相同记录，避免无意义地重写本地库。
            return Ok(Some(existing));
        }
        if !should_update(
            existing.version,
            dto.version,
            existing.last_modified,
            dto.last_modified,
        ) {
            return Ok(Some(existing));
        }

        let mut record = existing;
        record.text = dto.text.clone();
        record.size = dto.size;
        record.create_time = dto.create_time;
        record.last_modified = dto.last_modified;
        record.last_accessed = dto.last_accessed;
        record.starred = dto.starred;
        record.pinned = dto.pinned;
        record.tags = dto.tags.clone();
        record.title = dto.title.clone();
        record.version = dto.version;
        record.is_deleted = dto.is_deleted;
        let updated = self.insert_or_replace(&record)?;
        changes.updated += 1;
        Ok(Some(updated))
    }

    /// 把 profile 的本地数据写入历史记录；`remote` 提供时应用其元数据。
    pub fn upsert_profile(
        &self,
        profile: &mut Profile,
        persistent: &ProfilePersistentInfo,
        remote: Option<&HistoryRecordDto>,
        update_last_accessed: bool,
    ) -> Result<LocalRecord> {
        let profile_hash = profile.ensure_hash_sync_placeholder()?;
        let working = working_dir(&self.history_dir, profile.profile_type(), &profile_hash);
        let absolute = |value: &str| -> String {
            let path = Path::new(value);
            if path.is_absolute() {
                value.to_string()
            } else {
                working.join(path).to_string_lossy().to_string()
            }
        };
        let transfer_file = persistent.transfer_data_file.as_deref().map(absolute);
        let file_paths: Vec<String> = persistent
            .file_paths
            .iter()
            .map(|value| absolute(value))
            .collect();

        let now = Timestamp::utc_now();
        let existing = self.get(profile.profile_type(), &profile_hash)?;
        let mut record = existing.unwrap_or_else(|| LocalRecord {
            id: 0,
            profile_type: profile.profile_type(),
            hash: profile_hash.clone(),
            text: persistent.text.clone(),
            size: persistent.size,
            transfer_data_file: None,
            transfer_data_hash: None,
            file_paths: Vec::new(),
            create_time: now,
            last_modified: now,
            last_accessed: now,
            starred: false,
            pinned: false,
            tags: None,
            title: None,
            version: 0,
            is_deleted: false,
            dirty: false,
        });
        record.text = persistent.text.clone();
        record.size = persistent.size;
        record.transfer_data_file = transfer_file;
        record.transfer_data_hash = persistent.transfer_data_hash.clone();
        record.file_paths = file_paths;
        if update_last_accessed {
            record.last_accessed = now;
        }
        if let Some(remote) = remote {
            record.tags = remote.tags.clone();
            record.title = remote.title.clone();
            record.starred = remote.starred;
            record.pinned = remote.pinned;
            record.version = remote.version;
            record.is_deleted = remote.is_deleted;
            record.create_time = remote.create_time;
            record.last_modified = remote.last_modified;
            record.last_accessed = remote.last_accessed;
        }
        self.insert_or_replace(&record)
    }

    pub fn mark_dirty(
        &self,
        update: HistoryRecordUpdateDto,
        profile_type: ProfileType,
        hash: &str,
    ) -> Result<Option<LocalRecord>> {
        let Some(mut record) = self.get(profile_type, hash)? else {
            return Ok(None);
        };
        let tags = match update.tags {
            Some(tags) => Some(normalize_tags(&tags).map_err(anyhow::Error::msg)?),
            None => None,
        };
        let title = normalize_title(update.title.as_deref()).map_err(anyhow::Error::msg)?;
        let now = Timestamp::utc_now();
        if let Some(tags) = tags {
            record.tags = Some(tags);
        }
        if update.title.is_some() {
            record.title = title;
        }
        if let Some(value) = update.starred {
            record.starred = value;
        }
        if let Some(value) = update.pinned {
            record.pinned = value;
        }
        if let Some(value) = update.is_delete {
            record.is_deleted = value;
        }
        if let Some(value) = update.last_accessed {
            record.last_accessed = value;
        }
        record.last_modified = now;
        record.version += 1;
        record.dirty = true;
        Ok(Some(self.insert_or_replace(&record)?))
    }

    pub fn apply_server_update(
        &self,
        profile_type: ProfileType,
        hash: &str,
        update: &HistoryRecordUpdateDto,
    ) -> Result<Option<LocalRecord>> {
        let Some(mut record) = self.get(profile_type, hash)? else {
            return Ok(None);
        };
        if let Some(tags) = &update.tags {
            record.tags = Some(tags.clone());
        }
        if let Some(title) = &update.title {
            record.title = Some(title.clone());
        }
        if let Some(value) = update.starred {
            record.starred = value;
        }
        if let Some(value) = update.pinned {
            record.pinned = value;
        }
        if let Some(value) = update.is_delete {
            record.is_deleted = value;
        }
        if let Some(value) = update.version {
            record.version = value;
        }
        if let Some(value) = update.last_modified {
            record.last_modified = value;
        }
        if let Some(value) = update.last_accessed {
            record.last_accessed = value;
        }
        record.dirty = false;
        Ok(Some(self.insert_or_replace(&record)?))
    }

    pub fn apply_server_record(&self, dto: &HistoryRecordDto) -> Result<LocalRecord> {
        let update = HistoryRecordUpdateDto {
            tags: dto.tags.clone(),
            title: dto.title.clone(),
            starred: Some(dto.starred),
            pinned: Some(dto.pinned),
            is_delete: Some(dto.is_deleted),
            version: Some(dto.version),
            last_modified: Some(dto.last_modified),
            last_accessed: Some(dto.last_accessed),
        };
        if let Some(record) = self.apply_server_update(dto.profile_type, &dto.hash, &update)? {
            return Ok(record);
        }
        let record = LocalRecord {
            id: 0,
            profile_type: dto.profile_type,
            hash: dto.hash.to_ascii_uppercase(),
            text: dto.text.clone(),
            size: dto.size,
            transfer_data_file: None,
            transfer_data_hash: None,
            file_paths: Vec::new(),
            create_time: dto.create_time,
            last_modified: dto.last_modified,
            last_accessed: dto.last_accessed,
            starred: dto.starred,
            pinned: dto.pinned,
            tags: dto.tags.clone(),
            title: dto.title.clone(),
            version: dto.version,
            is_deleted: dto.is_deleted,
            dirty: false,
        };
        self.insert_or_replace(&record)
    }
}

// 供 profile 同步调用；保持本地导入最小化。
trait ProfileHashExt {
    fn ensure_hash_sync_placeholder(&self) -> Result<String>;
}

impl ProfileHashExt for Profile {
    fn ensure_hash_sync_placeholder(&self) -> Result<String> {
        self.hash()
            .map(ToString::to_string)
            .ok_or_else(|| anyhow::anyhow!("profile 尚未计算 hash"))
    }
}
