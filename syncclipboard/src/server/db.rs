//! 服务端历史记录持久化（SQLite）。
//!
//! 数据库结构与官方 EF Core 迁移保持字段语义一致，但时间以可排序的
//! ISO 文本存储，标签保留 `null` 与 `[]` 的区别。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result};
use chrono::{NaiveDateTime, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json;

use crate::core::model::{HistoryRecordDto, ProfilePersistentInfo, ProfileType, Timestamp};
use crate::core::profile::Profile;

pub const HARD_CODED_USER_ID: &str = "default_user";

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

pub struct HistoryDb {
    path: PathBuf,
    connection: Mutex<Connection>,
}

impl HistoryDb {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let connection = Connection::open(&path)
            .with_context(|| format!("无法打开历史数据库 {}", path.display()))?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "busy_timeout", 5000)?;
        connection.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS HistoryRecords (
                ID INTEGER PRIMARY KEY AUTOINCREMENT,
                UserId TEXT NOT NULL,
                Type INTEGER NOT NULL,
                Text TEXT NOT NULL,
                Size INTEGER NOT NULL,
                TransferDataFile TEXT NOT NULL,
                TransferDataSha256 TEXT NOT NULL DEFAULT '',
                TransferDataMd5 TEXT NOT NULL DEFAULT '',
                FilePaths TEXT NOT NULL,
                Hash TEXT NOT NULL,
                CreateTime TEXT NOT NULL,
                LastAccessed TEXT NOT NULL,
                LastModified TEXT NOT NULL,
                Stared INTEGER NOT NULL,
                Pinned INTEGER NOT NULL,
                "From" TEXT NOT NULL,
                Tags TEXT,
                Title TEXT,
                ExtraData TEXT,
                Version INTEGER NOT NULL,
                IsDeleted INTEGER NOT NULL,
                TransferDataHash TEXT
            );
            CREATE INDEX IF NOT EXISTS IX_History_User_CreateTime_ID
                ON HistoryRecords(UserId, CreateTime, ID);
            CREATE INDEX IF NOT EXISTS IX_History_User_Stared_CreateTime_ID
                ON HistoryRecords(UserId, Stared, CreateTime, ID);
            CREATE INDEX IF NOT EXISTS IX_History_User_Stared_Type_CreateTime_ID
                ON HistoryRecords(UserId, Stared, Type, CreateTime, ID);
            CREATE INDEX IF NOT EXISTS IX_History_User_Type_Hash
                ON HistoryRecords(UserId, Type, Hash);
            CREATE TABLE IF NOT EXISTS "__EFMigrationsHistory" (
                "MigrationId" TEXT NOT NULL CONSTRAINT "PK___EFMigrationsHistory" PRIMARY KEY,
                "ProductVersion" TEXT NOT NULL
            );
            "#,
        )?;
        // 兼容旧版本已存在的表。
        let columns: Vec<String> = {
            let mut statement = connection.prepare("PRAGMA table_info(HistoryRecords)")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(1))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        if !columns.iter().any(|column| column == "TransferDataHash") {
            connection.execute(
                "ALTER TABLE HistoryRecords ADD COLUMN TransferDataHash TEXT",
                [],
            )?;
        }
        // 兼容本包早期版本使用的列名；官方 EF 数据库使用 "From"。
        if columns.iter().any(|column| column == "FromField")
            && !columns.iter().any(|column| column == "From")
        {
            connection.execute(
                "ALTER TABLE HistoryRecords RENAME COLUMN FromField TO \"From\"",
                [],
            )?;
        }
        if !columns.iter().any(|column| column == "Title") {
            connection.execute("ALTER TABLE HistoryRecords ADD COLUMN Title TEXT", [])?;
        }
        // 让官方 EF Core 服务端可以把本项目的数据库视为已完成全部迁移，
        // 从而支持在 Rust 服务端与官方服务端之间切换。
        for migration in [
            "20251105014242_Init",
            "20260901065719_AddHistoryTransferDataHash",
            "20261110023906_PreserveUnknownHistoryTags",
            "20261110024320_InitializeLegacyHistoryTags",
            "20261117053700_AddHistoryTitle",
        ] {
            connection.execute(
                "INSERT OR IGNORE INTO \"__EFMigrationsHistory\" (\"MigrationId\", \"ProductVersion\") VALUES (?1, '10.0.0')",
                params![migration],
            )?;
        }
        Ok(Self {
            path,
            connection: Mutex::new(connection),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| anyhow::anyhow!("历史数据库锁已损坏"))
    }

    pub fn get(&self, profile_type: ProfileType, hash: &str) -> Result<Option<HistoryRecord>> {
        let connection = self.lock()?;
        let mut statement = connection.prepare(
            "SELECT * FROM HistoryRecords WHERE UserId = ?1 AND Type = ?2 AND Hash = ?3 COLLATE NOCASE LIMIT 1",
        )?;
        let record = statement
            .query_row(
                params![HARD_CODED_USER_ID, profile_type as i32, hash],
                row_to_record,
            )
            .optional()?;
        Ok(record)
    }

    pub fn get_by_id(&self, id: i64) -> Result<Option<HistoryRecord>> {
        let connection = self.lock()?;
        let record = connection
            .query_row(
                "SELECT * FROM HistoryRecords WHERE ID = ?1",
                params![id],
                row_to_record,
            )
            .optional()?;
        Ok(record)
    }

    pub fn all_for_user(&self, user_id: &str) -> Result<Vec<HistoryRecord>> {
        let connection = self.lock()?;
        let mut statement = connection.prepare("SELECT * FROM HistoryRecords WHERE UserId = ?1")?;
        let rows = statement.query_map(params![user_id], row_to_record)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn insert(&self, record: &HistoryRecord) -> Result<HistoryRecord> {
        let connection = self.lock()?;
        connection.execute(
            "INSERT INTO HistoryRecords
             (UserId, Type, Text, Size, TransferDataFile, FilePaths, Hash, CreateTime, LastAccessed,
              LastModified, Stared, Pinned, \"From\", Tags, Title, ExtraData, Version, IsDeleted,
              TransferDataHash, TransferDataSha256, TransferDataMd5)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, '', '')",
            params![
                record.user_id,
                record.profile_type as i32,
                record.text,
                record.size,
                record.transfer_data_file,
                serde_json::to_string(&record.file_paths)?,
                record.hash,
                storage_time(record.create_time),
                storage_time(record.last_accessed),
                storage_time(record.last_modified),
                record.starred as i32,
                record.pinned as i32,
                record.from,
                record.tags.as_ref().map(serde_json::to_string).transpose()?,
                record.title,
                record.extra_data,
                record.version,
                record.is_deleted as i32,
                record.transfer_data_hash,
            ],
        )?;
        let mut saved = record.clone();
        saved.id = connection.last_insert_rowid();
        Ok(saved)
    }

    pub fn update(&self, record: &HistoryRecord) -> Result<()> {
        let connection = self.lock()?;
        connection.execute(
            "UPDATE HistoryRecords SET
                UserId = ?1, Type = ?2, Text = ?3, Size = ?4, TransferDataFile = ?5,
                FilePaths = ?6, Hash = ?7, CreateTime = ?8, LastAccessed = ?9,
                LastModified = ?10, Stared = ?11, Pinned = ?12, \"From\" = ?13,
                Tags = ?14, Title = ?15, ExtraData = ?16, Version = ?17, IsDeleted = ?18,
                TransferDataHash = ?19
             WHERE ID = ?20",
            params![
                record.user_id,
                record.profile_type as i32,
                record.text,
                record.size,
                record.transfer_data_file,
                serde_json::to_string(&record.file_paths)?,
                record.hash,
                storage_time(record.create_time),
                storage_time(record.last_accessed),
                storage_time(record.last_modified),
                record.starred as i32,
                record.pinned as i32,
                record.from,
                record
                    .tags
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?,
                record.title,
                record.extra_data,
                record.version,
                record.is_deleted as i32,
                record.transfer_data_hash,
                record.id,
            ],
        )?;
        Ok(())
    }

    pub fn delete_ids(&self, ids: &[i64]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let connection = self.lock()?;
        let transaction = connection.unchecked_transaction()?;
        for id in ids {
            transaction.execute("DELETE FROM HistoryRecords WHERE ID = ?1", params![id])?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// 原子地把一批记录标记为已删除，返回更新后的记录。
    pub fn mark_deleted(&self, records: &[HistoryRecord]) -> Result<Vec<HistoryRecord>> {
        let connection = self.lock()?;
        let transaction = connection.unchecked_transaction()?;
        let now = Timestamp::utc_now();
        let stored_now = storage_time(now);
        let mut updated = Vec::with_capacity(records.len());
        for record in records {
            let version = record.version + 1;
            transaction.execute(
                "UPDATE HistoryRecords SET IsDeleted = 1, LastModified = ?1, Version = ?2 WHERE ID = ?3",
                params![stored_now, version, record.id],
            )?;
            let mut record = record.clone();
            record.is_deleted = true;
            record.last_modified = Timestamp::from_utc(now.utc());
            record.version = version;
            updated.push(record);
        }
        transaction.commit()?;
        Ok(updated)
    }
}

fn storage_time(value: Timestamp) -> String {
    let utc = value.utc();
    let ticks = utc.timestamp_subsec_nanos() / 100;
    if ticks == 0 {
        utc.format("%Y-%m-%d %H:%M:%S").to_string()
    } else {
        let mut fraction = format!("{ticks:07}");
        while fraction.ends_with('0') {
            fraction.pop();
        }
        format!("{}.{}", utc.format("%Y-%m-%d %H:%M:%S"), fraction)
    }
}

/// 官方 EF Core SQLite 存储的 UTC 时间没有时区后缀；兼容 ISO 与旧数据。
fn parse_storage_time(value: &str) -> Timestamp {
    if value.contains('T')
        || value.ends_with('Z')
        || value
            .get(19..)
            .map(|rest| rest.contains('+') || rest.contains('-'))
            .unwrap_or(false)
    {
        return Timestamp::parse(value).unwrap_or_else(Timestamp::utc_now);
    }
    let trimmed = value.trim().trim_end_matches('.');
    for format in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, format) {
            return Timestamp::from_utc(Utc.from_utc_datetime(&naive));
        }
    }
    Timestamp::parse(value).unwrap_or_else(Timestamp::utc_now)
}

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryRecord> {
    let profile_type_number: i32 = row.get("Type")?;
    let profile_type = match profile_type_number {
        0 => ProfileType::Text,
        1 => ProfileType::File,
        2 => ProfileType::Image,
        3 => ProfileType::Group,
        4 => ProfileType::Unknown,
        _ => ProfileType::None,
    };
    let file_paths_json: String = row.get("FilePaths")?;
    let file_paths = serde_json::from_str::<Vec<String>>(&file_paths_json).unwrap_or_default();
    let tags_json: Option<String> = row.get("Tags")?;
    let tags = tags_json.and_then(|value| serde_json::from_str::<Vec<String>>(&value).ok());
    let parse_time = |value: String| parse_storage_time(&value);
    Ok(HistoryRecord {
        id: row.get("ID")?,
        user_id: row.get("UserId")?,
        profile_type,
        text: row.get("Text")?,
        size: row.get("Size")?,
        transfer_data_file: row.get("TransferDataFile")?,
        transfer_data_hash: row.get("TransferDataHash")?,
        file_paths,
        hash: row.get("Hash")?,
        create_time: parse_time(row.get("CreateTime")?),
        last_accessed: parse_time(row.get("LastAccessed")?),
        last_modified: parse_time(row.get("LastModified")?),
        starred: row.get::<_, i64>("Stared")? != 0,
        pinned: row.get::<_, i64>("Pinned")? != 0,
        from: row.get("From")?,
        tags,
        title: row.get("Title")?,
        extra_data: row.get("ExtraData")?,
        version: row.get("Version")?,
        is_deleted: row.get::<_, i64>("IsDeleted")? != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> HistoryRecord {
        HistoryRecord {
            id: 0,
            user_id: HARD_CODED_USER_ID.into(),
            profile_type: ProfileType::Text,
            text: "hello".into(),
            size: 5,
            transfer_data_file: String::new(),
            transfer_data_hash: None,
            file_paths: vec![],
            hash: "A".repeat(64),
            create_time: Timestamp::utc_now(),
            last_accessed: Timestamp::utc_now(),
            last_modified: Timestamp::utc_now(),
            starred: false,
            pinned: false,
            from: String::new(),
            tags: None,
            title: None,
            extra_data: None,
            version: 0,
            is_deleted: false,
        }
    }

    #[test]
    fn reads_database_created_by_official_ef_core() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("history.db");
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    r#"
                    CREATE TABLE HistoryRecords (
                        ID INTEGER PRIMARY KEY AUTOINCREMENT,
                        UserId TEXT NOT NULL,
                        Type INTEGER NOT NULL,
                        Text TEXT NOT NULL,
                        Size INTEGER NOT NULL,
                        TransferDataFile TEXT NOT NULL,
                        TransferDataSha256 TEXT NOT NULL,
                        TransferDataMd5 TEXT NOT NULL,
                        FilePaths TEXT NOT NULL,
                        Hash TEXT NOT NULL,
                        CreateTime TEXT NOT NULL,
                        LastAccessed TEXT NOT NULL,
                        LastModified TEXT NOT NULL,
                        Stared INTEGER NOT NULL,
                        Pinned INTEGER NOT NULL,
                        "From" TEXT NOT NULL,
                        Tags TEXT,
                        ExtraData TEXT,
                        Version INTEGER NOT NULL,
                        IsDeleted INTEGER NOT NULL,
                        TransferDataHash TEXT,
                        Title TEXT
                    );
                    "#,
                )
                .unwrap();
            connection
                .execute(
                    r#"INSERT INTO HistoryRecords
                       (UserId, Type, Text, Size, TransferDataFile, TransferDataSha256, TransferDataMd5,
                        FilePaths, Hash, CreateTime, LastAccessed, LastModified, Stared, Pinned,
                        "From", Tags, ExtraData, Version, IsDeleted, TransferDataHash, Title)
                       VALUES ('default_user', 0, 'hello', 5, '', '', '', '[]', ?1,
                               '2026-12-09 15:40:00', '2026-12-09 15:41:00', '2026-12-09 15:42:00',
                               1, 0, '', '["tag"]', NULL, 3, 0, NULL, 'title')"#,
                    params!["A".repeat(64)],
                )
                .unwrap();
        }

        let db = HistoryDb::open(&path).unwrap();
        let record = db.get(ProfileType::Text, &"a".repeat(64)).unwrap().unwrap();
        assert_eq!(record.text, "hello");
        assert!(record.starred);
        assert_eq!(record.title.as_deref(), Some("title"));
        assert_eq!(record.tags, Some(vec!["tag".to_string()]));
        assert_eq!(record.version, 3);
        // EF 存储的 UTC 时间不带时区，必须按 UTC 解析。
        assert_eq!(
            record
                .create_time
                .utc()
                .format("%Y-%m-%dT%H:%M:%S")
                .to_string(),
            "2026-12-09T15:40:00"
        );
        let dto = record.to_dto();
        assert!(dto.create_time.format_dotnet().ends_with("+00:00"));

        // 写回同样使用官方列名。
        let mut record = record;
        record.title = Some("updated".into());
        db.update(&record).unwrap();
        let again = db.get(ProfileType::Text, &"a".repeat(64)).unwrap().unwrap();
        assert_eq!(again.title.as_deref(), Some("updated"));

        // 官方 EF Core 迁移历史被标记为已完成，可双向切换服务端。
        let connection = Connection::open(&path).unwrap();
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM \"__EFMigrationsHistory\"",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 5);
    }

    #[test]
    fn insert_get_and_update() {
        let temp = tempfile::tempdir().unwrap();
        let db = HistoryDb::open(temp.path().join("history.db")).unwrap();
        let saved = db.insert(&sample()).unwrap();
        assert!(saved.id > 0);
        let found = db.get(ProfileType::Text, &"a".repeat(64)).unwrap().unwrap();
        assert_eq!(found.text, "hello");

        let mut updated = found.clone();
        updated.tags = Some(vec!["a".into()]);
        updated.title = Some("t".into());
        updated.starred = true;
        db.update(&updated).unwrap();
        let again = db.get(ProfileType::Text, &"A".repeat(64)).unwrap().unwrap();
        assert_eq!(again.tags, Some(vec!["a".into()]));
        assert!(again.starred);
    }
}
