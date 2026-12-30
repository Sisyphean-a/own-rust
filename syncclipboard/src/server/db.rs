//! 服务端历史记录持久化（SQLite）。
//!
//! 数据库结构与官方 EF Core 迁移保持字段语义一致，但时间以可排序的
//! ISO 文本存储，标签保留 `null` 与 `[]` 的区别。

mod record;
#[cfg(test)]
mod tests;

pub use record::HistoryRecord;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result};
use chrono::{NaiveDateTime, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json;

use crate::core::model::{ProfileType, Timestamp};

pub const HARD_CODED_USER_ID: &str = "default_user";

/// 简单历史查询（无标签/文本搜索）的下推参数。
#[derive(Clone, Debug)]
pub(crate) struct HistoryPageQuery {
    pub types: Vec<ProfileType>,
    pub starred: Option<bool>,
    pub before: Option<Timestamp>,
    pub after: Option<Timestamp>,
    pub modified_after: Option<Timestamp>,
    pub sort_by_last_accessed: bool,
    pub limit: i64,
    pub offset: i64,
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
            CREATE INDEX IF NOT EXISTS IX_History_User_LastAccessed_ID
                ON HistoryRecords(UserId, LastAccessed, ID);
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

    pub(super) fn active_profile_keys(&self) -> Result<HashSet<(i32, String)>> {
        let connection = self.lock()?;
        let mut statement = connection.prepare(
            "SELECT Type, UPPER(Hash) FROM HistoryRecords WHERE UserId = ?1 AND IsDeleted = 0",
        )?;
        let rows =
            statement.query_map([HARD_CODED_USER_ID], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 在 SQLite 内聚合统计，避免为计数把全部历史记录读入内存。
    /// 返回 `(总数, 星标数, 已删除数)`。
    pub fn counts(&self, user_id: &str) -> Result<(i64, i64, i64)> {
        let connection = self.lock()?;
        connection
            .query_row(
                "SELECT COUNT(*),
                        COALESCE(SUM(CASE WHEN Stared = 1 THEN 1 ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN IsDeleted = 1 THEN 1 ELSE 0 END), 0)
                 FROM HistoryRecords WHERE UserId = ?1",
                params![user_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .context("统计历史记录失败")
    }

    /// 把类型、星标、时间范围与分页下推到 SQLite，只读取当前页的记录。
    ///
    /// 仅用于不含标签/文本搜索的查询；含搜索条件时由调用方保留内存过滤。
    pub(crate) fn query_page(
        &self,
        user_id: &str,
        query: &HistoryPageQuery,
    ) -> Result<Vec<HistoryRecord>> {
        use rusqlite::params_from_iter;
        use rusqlite::types::Value;

        let activity = if query.sort_by_last_accessed {
            "LastAccessed"
        } else {
            "CreateTime"
        };
        let mut sql = String::from("SELECT * FROM HistoryRecords WHERE UserId = ?");
        let mut values = vec![Value::Text(user_id.to_string())];
        if !query.types.is_empty() {
            sql.push_str(" AND Type IN (");
            for (index, profile_type) in query.types.iter().enumerate() {
                if index > 0 {
                    sql.push(',');
                }
                sql.push('?');
                values.push(Value::Integer(*profile_type as i32 as i64));
            }
            sql.push(')');
        }
        if let Some(starred) = query.starred {
            sql.push_str(" AND Stared = ?");
            values.push(Value::Integer(starred as i64));
        }
        if let Some(after) = query.after {
            sql.push_str(&format!(" AND {activity} >= ?"));
            values.push(Value::Text(storage_time(after)));
        }
        if let Some(before) = query.before {
            sql.push_str(&format!(" AND {activity} < ?"));
            values.push(Value::Text(storage_time(before)));
        }
        if let Some(modified_after) = query.modified_after {
            sql.push_str(" AND LastModified >= ?");
            values.push(Value::Text(storage_time(modified_after)));
        }
        sql.push_str(&format!(
            " ORDER BY {activity} DESC, ID DESC LIMIT ? OFFSET ?"
        ));
        values.push(Value::Integer(query.limit));
        values.push(Value::Integer(query.offset));

        let connection = self.lock()?;
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(values.iter()), row_to_record)?;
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
