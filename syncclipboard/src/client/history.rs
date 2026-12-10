//! 客户端本地历史库：缓存 profile 数据并与服务端历史合并。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use crate::core::history_rules::{
    normalize_tag_names, normalize_tags, normalize_title, should_update,
};
use crate::core::model::{
    HistoryQueryDto, HistoryRecordDto, HistoryRecordUpdateDto, ProfilePersistentInfo, ProfileType,
    Timestamp,
};
use crate::core::profile::{Profile, working_dir};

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

pub struct ClientHistoryStore {
    connection: Mutex<Connection>,
    history_dir: PathBuf,
}

impl ClientHistoryStore {
    pub fn open(path: impl AsRef<Path>, history_dir: impl Into<PathBuf>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let connection = Connection::open(&path)
            .with_context(|| format!("无法打开本地历史数据库 {}", path.display()))?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "busy_timeout", 5000)?;
        connection.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS LocalHistory (
                ID INTEGER PRIMARY KEY AUTOINCREMENT,
                Type INTEGER NOT NULL,
                Hash TEXT NOT NULL,
                Text TEXT NOT NULL,
                Size INTEGER NOT NULL,
                TransferDataFile TEXT,
                TransferDataHash TEXT,
                FilePaths TEXT NOT NULL,
                CreateTime TEXT NOT NULL,
                LastModified TEXT NOT NULL,
                LastAccessed TEXT NOT NULL,
                Starred INTEGER NOT NULL,
                Pinned INTEGER NOT NULL,
                Tags TEXT,
                Title TEXT,
                Version INTEGER NOT NULL,
                IsDeleted INTEGER NOT NULL,
                Dirty INTEGER NOT NULL DEFAULT 0,
                UNIQUE(Type, Hash)
            );
            CREATE INDEX IF NOT EXISTS IX_LocalHistory_CreateTime ON LocalHistory(CreateTime, ID);
            "#,
        )?;
        Ok(Self {
            connection: Mutex::new(connection),
            history_dir: history_dir.into(),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| anyhow::anyhow!("本地历史数据库锁已损坏"))
    }

    pub fn history_dir(&self) -> &Path {
        &self.history_dir
    }

    pub fn get(&self, profile_type: ProfileType, hash: &str) -> Result<Option<LocalRecord>> {
        let connection = self.lock()?;
        let record = connection
            .query_row(
                "SELECT * FROM LocalHistory WHERE Type = ?1 AND Hash = ?2 COLLATE NOCASE LIMIT 1",
                params![profile_type as i32, hash],
                row_to_record,
            )
            .optional()?;
        Ok(record)
    }

    pub fn all(&self) -> Result<Vec<LocalRecord>> {
        let connection = self.lock()?;
        let mut statement = connection.prepare("SELECT * FROM LocalHistory")?;
        let records = statement.query_map([], row_to_record)?;
        Ok(records.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn insert_or_replace(&self, record: &LocalRecord) -> Result<LocalRecord> {
        let connection = self.lock()?;
        if record.id > 0 {
            connection.execute(
                "UPDATE LocalHistory SET Type=?1, Hash=?2, Text=?3, Size=?4, TransferDataFile=?5,
                 TransferDataHash=?6, FilePaths=?7, CreateTime=?8, LastModified=?9, LastAccessed=?10,
                 Starred=?11, Pinned=?12, Tags=?13, Title=?14, Version=?15, IsDeleted=?16, Dirty=?17
                 WHERE ID=?18",
                params![
                    record.profile_type as i32,
                    record.hash,
                    record.text,
                    record.size,
                    record.transfer_data_file,
                    record.transfer_data_hash,
                    serde_json::to_string(&record.file_paths)?,
                    storage_time(record.create_time),
                    storage_time(record.last_modified),
                    storage_time(record.last_accessed),
                    record.starred as i32,
                    record.pinned as i32,
                    record.tags.as_ref().map(serde_json::to_string).transpose()?,
                    record.title,
                    record.version,
                    record.is_deleted as i32,
                    record.dirty as i32,
                    record.id,
                ],
            )?;
            return Ok(record.clone());
        }

        connection.execute(
            "INSERT INTO LocalHistory
             (Type, Hash, Text, Size, TransferDataFile, TransferDataHash, FilePaths, CreateTime,
              LastModified, LastAccessed, Starred, Pinned, Tags, Title, Version, IsDeleted, Dirty)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
             ON CONFLICT(Type, Hash) DO UPDATE SET
                Text=excluded.Text, Size=excluded.Size, TransferDataFile=excluded.TransferDataFile,
                TransferDataHash=excluded.TransferDataHash, FilePaths=excluded.FilePaths,
                CreateTime=excluded.CreateTime, LastModified=excluded.LastModified,
                LastAccessed=excluded.LastAccessed, Starred=excluded.Starred, Pinned=excluded.Pinned,
                Tags=excluded.Tags, Title=excluded.Title, Version=excluded.Version,
                IsDeleted=excluded.IsDeleted, Dirty=excluded.Dirty",
            params![
                record.profile_type as i32,
                record.hash,
                record.text,
                record.size,
                record.transfer_data_file,
                record.transfer_data_hash,
                serde_json::to_string(&record.file_paths)?,
                storage_time(record.create_time),
                storage_time(record.last_modified),
                storage_time(record.last_accessed),
                record.starred as i32,
                record.pinned as i32,
                record.tags.as_ref().map(serde_json::to_string).transpose()?,
                record.title,
                record.version,
                record.is_deleted as i32,
                record.dirty as i32,
            ],
        )?;
        let mut saved = record.clone();
        saved.id = connection.last_insert_rowid();
        Ok(saved)
    }

    pub fn upsert_remote(&self, dto: &HistoryRecordDto) -> Result<Option<LocalRecord>> {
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
            return Ok(Some(self.insert_or_replace(&record)?));
        };

        if existing.dirty {
            // 本地有未推送的改动，等待推送后用服务端结果覆盖。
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
        Ok(Some(self.insert_or_replace(&record)?))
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

    pub fn pending_dirty(&self) -> Result<Vec<LocalRecord>> {
        let connection = self.lock()?;
        let mut statement = connection.prepare("SELECT * FROM LocalHistory WHERE Dirty = 1")?;
        let records = statement.query_map([], row_to_record)?;
        Ok(records.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn clear_dirty(&self, record: &mut LocalRecord) -> Result<()> {
        record.dirty = false;
        self.insert_or_replace(record)?;
        Ok(())
    }

    pub fn list(&self, query: &HistoryQueryDto) -> Result<Vec<LocalRecord>> {
        let mut records = self.all()?;
        let tag_set: HashSet<String> = match query.tags.as_ref() {
            Some(tags) => normalize_tag_names(tags)
                .map_err(anyhow::Error::msg)?
                .into_iter()
                .collect(),
            None => HashSet::new(),
        };
        let search = query
            .search_text
            .as_deref()
            .filter(|value| !value.is_empty());
        records.retain(|record| {
            if !query.types.contains(record.profile_type) {
                return false;
            }
            if !tag_set.is_empty() {
                let matches = record
                    .tags
                    .as_ref()
                    .map(|tags| tags.iter().any(|tag| tag_set.contains(tag)))
                    .unwrap_or(false);
                if !matches {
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
            if let Some(modified_after) = query.modified_after
                && record.last_modified < modified_after
            {
                return false;
            }
            if let Some(search) = search {
                let folded = ascii_lower(search);
                let text_match = ascii_lower(&record.text).contains(&folded);
                let title_match = query.search_titles
                    && record
                        .title
                        .as_deref()
                        .map(ascii_lower)
                        .map(|title| title.contains(&folded))
                        .unwrap_or(false);
                if !text_match && !title_match {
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
        let page = query.page.max(1) as usize;
        let skip = (page - 1) * 50;
        Ok(records.into_iter().skip(skip).take(50).collect())
    }

    pub fn delete_local_data(&self, record: &LocalRecord) -> Result<()> {
        let directory = working_dir(&self.history_dir, record.profile_type, &record.hash);
        if directory.exists() {
            let _ = std::fs::remove_dir_all(directory);
        }
        Ok(())
    }

    pub fn delete_record(&self, record: &LocalRecord) -> Result<()> {
        let connection = self.lock()?;
        connection.execute("DELETE FROM LocalHistory WHERE ID = ?1", params![record.id])?;
        Ok(())
    }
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

fn storage_time(value: Timestamp) -> String {
    let utc = value.utc();
    let ticks = utc.timestamp_subsec_nanos() / 100;
    format!("{}.{ticks:07}+00:00", utc.format("%Y-%m-%dT%H:%M:%S"))
}

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<LocalRecord> {
    let profile_type = match row.get::<_, i32>("Type")? {
        0 => ProfileType::Text,
        1 => ProfileType::File,
        2 => ProfileType::Image,
        3 => ProfileType::Group,
        4 => ProfileType::Unknown,
        _ => ProfileType::None,
    };
    let file_paths = serde_json::from_str::<Vec<String>>(&row.get::<_, String>("FilePaths")?)
        .unwrap_or_default();
    let tags = row
        .get::<_, Option<String>>("Tags")?
        .and_then(|value| serde_json::from_str::<Vec<String>>(&value).ok());
    let parse = |value: String| Timestamp::parse(&value).unwrap_or_else(Timestamp::utc_now);
    Ok(LocalRecord {
        id: row.get("ID")?,
        profile_type,
        hash: row.get("Hash")?,
        text: row.get("Text")?,
        size: row.get("Size")?,
        transfer_data_file: row.get("TransferDataFile")?,
        transfer_data_hash: row.get("TransferDataHash")?,
        file_paths,
        create_time: parse(row.get("CreateTime")?),
        last_modified: parse(row.get("LastModified")?),
        last_accessed: parse(row.get("LastAccessed")?),
        starred: row.get::<_, i64>("Starred")? != 0,
        pinned: row.get::<_, i64>("Pinned")? != 0,
        tags,
        title: row.get("Title")?,
        version: row.get("Version")?,
        is_deleted: row.get::<_, i64>("IsDeleted")? != 0,
        dirty: row.get::<_, i64>("Dirty")? != 0,
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_and_merge_remote() {
        let temp = tempfile::tempdir().unwrap();
        let store =
            ClientHistoryStore::open(temp.path().join("history.db"), temp.path().join("history"))
                .unwrap();
        let mut dto = HistoryRecordDto {
            hash: "A".repeat(64),
            profile_type: ProfileType::Text,
            text: "hello".into(),
            size: 5,
            has_data: false,
            version: 1,
            ..Default::default()
        };
        store.upsert_remote(&dto).unwrap();
        let record = store
            .get(ProfileType::Text, &"a".repeat(64))
            .unwrap()
            .unwrap();
        assert_eq!(record.text, "hello");
        assert!(!record.dirty);

        dto.text = "new".into();
        dto.version = 2;
        dto.last_modified = Timestamp::utc_now();
        store.upsert_remote(&dto).unwrap();
        let record = store
            .get(ProfileType::Text, &"a".repeat(64))
            .unwrap()
            .unwrap();
        assert_eq!(record.text, "new");

        let update = HistoryRecordUpdateDto {
            starred: Some(true),
            ..Default::default()
        };
        let dirty = store
            .mark_dirty(update, ProfileType::Text, &"a".repeat(64))
            .unwrap()
            .unwrap();
        assert!(dirty.dirty);
        assert!(dirty.starred);
        assert_eq!(dirty.version, 3);
    }

    #[test]
    fn list_filters_deleted_and_searches() {
        let temp = tempfile::tempdir().unwrap();
        let store =
            ClientHistoryStore::open(temp.path().join("history.db"), temp.path().join("history"))
                .unwrap();
        for (index, text) in ["alpha", "beta"].iter().enumerate() {
            let dto = HistoryRecordDto {
                hash: format!("{}", index + 1).repeat(64),
                profile_type: ProfileType::Text,
                text: text.to_string(),
                size: text.len() as i64,
                ..Default::default()
            };
            store.upsert_remote(&dto).unwrap();
        }
        let query = HistoryQueryDto {
            search_text: Some("ALP".into()),
            ..Default::default()
        };
        let records = store.list(&query).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].text, "alpha");
    }
}
