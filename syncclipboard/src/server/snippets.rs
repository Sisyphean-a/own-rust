//! 密文快照的单记录 CAS 存储（独立 SQLite）。
//!
//! 客户端提交的密文字节作为不透明 BLOB 保存；写操作在 `BEGIN IMMEDIATE`
//! 事务中比较版本并原子替换，失败时不修改当前快照。

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, TransactionBehavior, params};

pub use crate::core::MAX_SNIPPET_BYTES;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub revision: u64,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwapOutcome {
    Updated { revision: u64 },
    Conflict { revision: u64 },
}

pub struct SnippetStore {
    connection: Mutex<Connection>,
}

impl SnippetStore {
    pub fn open(db_path: impl AsRef<Path>) -> Result<Self> {
        let db_path = db_path.as_ref();
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("无法创建快照数据库目录 {}", parent.display()))?;
        }
        let connection = Connection::open(db_path)
            .with_context(|| format!("无法打开快照数据库 {}", db_path.display()))?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "busy_timeout", 5000)?;
        connection.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS SnippetSnapshots (
                Id INTEGER PRIMARY KEY CHECK (Id = 1),
                Revision INTEGER NOT NULL CHECK (Revision >= 0),
                Data BLOB NOT NULL
            );
            INSERT OR IGNORE INTO SnippetSnapshots (Id, Revision, Data)
            VALUES (1, 0, X'');
            "#,
        )?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    pub fn snapshot(&self, known: Option<u64>) -> Result<Snapshot> {
        let connection = self.lock_connection()?;
        let (revision, data) = connection
            .query_row(
                "SELECT Revision, CASE WHEN Revision=? THEN X'' ELSE Data END FROM SnippetSnapshots WHERE Id = 1",
                [known.and_then(|v|i64::try_from(v).ok())],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
            .context("读取快照失败")?;
        Ok(Snapshot {
            revision: revision_from_i64(revision)?,
            data,
        })
    }

    /// 仅当当前版本等于 `expected_revision` 时替换为 `data` 并使版本递增。
    pub fn compare_and_swap(&self, expected_revision: u64, data: &[u8]) -> Result<SwapOutcome> {
        if data.is_empty() {
            bail!("快照内容不能为空");
        }
        if data.len() > MAX_SNIPPET_BYTES {
            bail!("快照超过 4 MiB 上限");
        }

        let mut connection = self.lock_connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current_raw = transaction
            .query_row(
                "SELECT Revision FROM SnippetSnapshots WHERE Id = 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .context("读取快照版本失败")?;
        let current = revision_from_i64(current_raw)?;
        if current != expected_revision {
            return Ok(SwapOutcome::Conflict { revision: current });
        }
        let next = current.checked_add(1).context("快照版本号溢出")?;
        let next_raw =
            i64::try_from(next).map_err(|_| anyhow::anyhow!("快照版本号超出数据库整数范围"))?;
        let updated = transaction.execute(
            "UPDATE SnippetSnapshots SET Revision = ?1, Data = ?2 WHERE Id = 1 AND Revision = ?3",
            params![next_raw, data, current_raw],
        )?;
        if updated != 1 {
            bail!("快照版本更新未命中唯一记录");
        }
        transaction.commit()?;
        Ok(SwapOutcome::Updated { revision: next })
    }

    fn lock_connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| anyhow::anyhow!("快照数据库锁已损坏"))
    }
}

fn revision_from_i64(value: i64) -> Result<u64> {
    if value < 0 {
        bail!("快照版本号不能为负数");
    }
    Ok(value as u64)
}
