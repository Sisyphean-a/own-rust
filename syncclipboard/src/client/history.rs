//! 客户端本地历史库：缓存 profile 数据并与服务端历史合并。

mod merge;
mod query;
mod record;

pub(crate) use merge::HistoryChanges;
pub use record::LocalRecord;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use crate::core::model::{ProfileType, Timestamp};
use crate::core::profile::working_dir;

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
            CREATE INDEX IF NOT EXISTS IX_LocalHistory_LastAccessed ON LocalHistory(LastAccessed, ID);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::{
        HistoryQueryDto, HistoryRecordDto, HistoryRecordUpdateDto, ProfileTypeFilter,
    };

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
        let mut changes = HistoryChanges::default();
        store.merge_remote(&dto, &mut changes).unwrap();
        store.merge_remote(&dto, &mut changes).unwrap();
        assert_eq!((changes.added, changes.updated), (1, 0));
        let record = store
            .get(ProfileType::Text, &"a".repeat(64))
            .unwrap()
            .unwrap();
        assert_eq!(record.text, "hello");
        assert!(!record.dirty);

        dto.text = "new".into();
        dto.version = 2;
        dto.last_modified = Timestamp::utc_now();
        store.merge_remote(&dto, &mut changes).unwrap();
        assert_eq!((changes.added, changes.updated), (1, 1));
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

    #[test]
    fn list_pages_and_filters_in_sql() {
        let temp = tempfile::tempdir().unwrap();
        let store =
            ClientHistoryStore::open(temp.path().join("history.db"), temp.path().join("history"))
                .unwrap();
        for index in 0..55u32 {
            let dto = HistoryRecordDto {
                hash: format!("{index:064X}"),
                profile_type: ProfileType::Text,
                text: format!("item {index}"),
                size: 1,
                starred: index.is_multiple_of(2),
                create_time: Timestamp::from_unix_seconds(1_000 + index as i64),
                last_accessed: Timestamp::from_unix_seconds(2_000 + index as i64),
                last_modified: Timestamp::from_unix_seconds(1_000 + index as i64),
                ..Default::default()
            };
            store.upsert_remote(&dto).unwrap();
        }

        let query = HistoryQueryDto {
            page: 2,
            sort_by_last_accessed: true,
            ..Default::default()
        };
        let records = store.list(&query).unwrap();
        assert_eq!(records.len(), 5);
        assert_eq!(records[0].text, "item 4");
        assert_eq!(records[4].text, "item 0");

        let starred = store
            .list(&HistoryQueryDto {
                starred: Some(true),
                sort_by_last_accessed: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(starred.len(), 28);
        assert_eq!(starred[0].text, "item 54");

        // `only_untagged` 会关闭 SQL 下推；结果应与快速路径一致。
        let in_memory = store
            .list(&HistoryQueryDto {
                starred: Some(true),
                only_untagged: true,
                sort_by_last_accessed: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            starred.iter().map(|record| record.id).collect::<Vec<_>>(),
            in_memory.iter().map(|record| record.id).collect::<Vec<_>>()
        );

        let images = store
            .list(&HistoryQueryDto {
                types: ProfileTypeFilter::IMAGE,
                ..Default::default()
            })
            .unwrap();
        assert!(images.is_empty());
    }
}
