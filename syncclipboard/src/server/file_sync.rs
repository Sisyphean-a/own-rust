//! 独立 SQLite 文件版本存储与内容寻址 blob 存储。
//!
//! 版本记录只追加不修改；内容按大写 SHA-256 去重，写入使用同目录临时文件
//! 原子替换并校验完整性。版本 CAS 在 SQLite `BEGIN IMMEDIATE` 事务中完成。

use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::core::file_sync::{Head, MAX_FILE_SIZE};
use crate::core::hash;

pub struct FileSyncStore {
    connection: Mutex<Connection>,
    blob_dir: std::path::PathBuf,
}

#[derive(Debug)]
pub enum ApplyOutcome {
    Applied(Head),
    Conflict(Option<Head>),
}

impl FileSyncStore {
    pub fn open(db_path: impl AsRef<Path>, blob_dir: impl AsRef<Path>) -> Result<Self> {
        let db_path = db_path.as_ref();
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("无法创建文件同步数据库目录 {}", parent.display()))?;
        }
        let blob_dir = blob_dir.as_ref().to_path_buf();
        fs::create_dir_all(&blob_dir)
            .with_context(|| format!("无法创建文件同步内容目录 {}", blob_dir.display()))?;
        let connection = Connection::open(db_path)
            .with_context(|| format!("无法打开文件同步数据库 {}", db_path.display()))?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "busy_timeout", 5000)?;
        connection.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS FileSyncVersions (
                Task TEXT NOT NULL,
                Path TEXT NOT NULL,
                Version INTEGER NOT NULL,
                Hash TEXT,
                Device TEXT NOT NULL,
                Time INTEGER NOT NULL,
                PRIMARY KEY (Task, Path, Version)
            );
            "#,
        )?;
        Ok(Self {
            connection: Mutex::new(connection),
            blob_dir,
        })
    }

    pub fn list_heads(&self) -> Result<Vec<Head>> {
        let connection = self.lock_connection()?;
        let mut statement = connection.prepare(
            r#"
            SELECT v.Task, v.Path, v.Version, v.Hash, v.Device, v.Time
            FROM FileSyncVersions v
            JOIN (
                SELECT Task, Path, MAX(Version) AS Version
                FROM FileSyncVersions
                GROUP BY Task, Path
            ) latest
              ON latest.Task = v.Task
             AND latest.Path = v.Path
             AND latest.Version = v.Version
            ORDER BY v.Task, v.Path
            "#,
        )?;
        let rows = statement.query_map([], row_to_head)?;
        let mut heads = Vec::new();
        for row in rows {
            heads.push(row?);
        }
        Ok(heads)
    }

    pub fn history(&self, task: &str, path: &str) -> Result<Vec<Head>> {
        let connection = self.lock_connection()?;
        let mut statement = connection.prepare(
            r#"
            SELECT Task, Path, Version, Hash, Device, Time
            FROM FileSyncVersions
            WHERE Task = ?1 AND Path = ?2
            ORDER BY Version ASC
            "#,
        )?;
        let rows = statement.query_map(params![task, path], row_to_head)?;
        let mut history = Vec::new();
        for row in rows {
            history.push(row?);
        }
        Ok(history)
    }

    /// 应用一个变更；`base` 必须等于当前最新版本（无历史时为 0）。
    pub fn apply_change(
        &self,
        task: &str,
        path: &str,
        base: i64,
        device: &str,
        data: Option<&[u8]>,
    ) -> Result<ApplyOutcome> {
        if let Some(data) = data
            && data.len() > MAX_FILE_SIZE
        {
            bail!("文件超过 4 MiB 上限");
        }

        let mut connection = self.lock_connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = current_head(&transaction, task, path)?;
        let current_version = current.as_ref().map(|head| head.version).unwrap_or(0);
        if base != current_version {
            return Ok(ApplyOutcome::Conflict(current));
        }
        let next_version = current_version.checked_add(1).context("文件版本号溢出")?;

        let file_hash = match data {
            Some(bytes) => {
                let file_hash = hash::sha256_hex_upper(bytes);
                self.write_blob(&file_hash, bytes)?;
                Some(file_hash)
            }
            None => None,
        };
        let time = unix_time();
        transaction.execute(
            r#"
            INSERT INTO FileSyncVersions (Task, Path, Version, Hash, Device, Time)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            "#,
            params![task, path, next_version, file_hash.as_deref(), device, time],
        )?;
        transaction.commit()?;
        Ok(ApplyOutcome::Applied(Head {
            task: task.to_string(),
            path: path.to_string(),
            version: next_version,
            hash: file_hash,
            device: device.to_string(),
            time,
        }))
    }

    /// 读取并校验内容；不存在返回 `None`，内容损坏返回错误。
    pub fn read_data(&self, hash: &str) -> Result<Option<Vec<u8>>> {
        if !hash::is_valid_sha256(hash) {
            bail!("Hash must be a 64-character SHA-256 hex string.");
        }
        let normalized = hash.to_ascii_uppercase();
        let path = self.blob_dir.join(&normalized);
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if metadata.len() > MAX_FILE_SIZE as u64 {
            bail!("存储内容 {normalized} 超过 4 MiB 上限");
        }
        let bytes = fs::read(&path).with_context(|| format!("无法读取内容 {normalized}"))?;
        let actual = hash::sha256_hex_upper(&bytes);
        if actual != normalized {
            bail!("存储内容 {normalized} 完整性校验失败");
        }
        Ok(Some(bytes))
    }

    fn lock_connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| anyhow::anyhow!("文件同步数据库锁已损坏"))
    }

    fn write_blob(&self, hash: &str, bytes: &[u8]) -> Result<()> {
        if !hash::is_valid_sha256(hash) {
            bail!("非法内容哈希");
        }
        let path = self.blob_dir.join(hash);
        if path.exists() {
            return self.verify_existing_blob(hash, &path);
        }
        let temporary = self
            .blob_dir
            .join(format!(".{hash}.{}.tmp", uuid::Uuid::new_v4().simple()));
        let write_result = (|| -> std::io::Result<()> {
            let mut file = File::create(&temporary)?;
            std::io::Write::write_all(&mut file, bytes)?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temporary);
            return Err(error)
                .with_context(|| format!("无法写入内容临时文件 {}", temporary.display()));
        }
        match fs::rename(&temporary, &path) {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = fs::remove_file(&temporary);
                if path.exists() {
                    // 并发写同一内容时由先完成者保留文件，这里只校验其完整性。
                    self.verify_existing_blob(hash, &path)
                } else {
                    Err(error).with_context(|| format!("无法提交内容文件 {}", path.display()))
                }
            }
        }
    }

    fn verify_existing_blob(&self, hash: &str, path: &Path) -> Result<()> {
        let metadata = fs::metadata(path)?;
        if metadata.len() > MAX_FILE_SIZE as u64 {
            bail!("存储内容 {hash} 超过 4 MiB 上限");
        }
        let existing = fs::read(path)?;
        let actual = hash::sha256_hex_upper(&existing);
        if actual != hash {
            bail!("存储内容 {hash} 完整性校验失败");
        }
        Ok(())
    }
}

fn current_head(connection: &Connection, task: &str, path: &str) -> Result<Option<Head>> {
    let head = connection
        .query_row(
            r#"
            SELECT Task, Path, Version, Hash, Device, Time
            FROM FileSyncVersions
            WHERE Task = ?1 AND Path = ?2
            ORDER BY Version DESC
            LIMIT 1
            "#,
            params![task, path],
            row_to_head,
        )
        .optional()?;
    Ok(head)
}

fn row_to_head(row: &rusqlite::Row<'_>) -> rusqlite::Result<Head> {
    Ok(Head {
        task: row.get(0)?,
        path: row.get(1)?,
        version: row.get(2)?,
        hash: row.get(3)?,
        device: row.get(4)?,
        time: row.get(5)?,
    })
}

fn unix_time() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    fn open_store(root: &Path) -> FileSyncStore {
        FileSyncStore::open(root.join("file_sync.db"), root.join("blobs")).unwrap()
    }

    fn applied(outcome: ApplyOutcome) -> Head {
        match outcome {
            ApplyOutcome::Applied(head) => head,
            other => panic!("期望应用成功，实际为 {other:?}"),
        }
    }

    #[test]
    fn stores_immutable_history_and_deduplicates_content() {
        let temp = tempfile::tempdir().unwrap();
        let store = open_store(temp.path());
        assert!(store.list_heads().unwrap().is_empty());

        let start = unix_time();
        let bytes = b"hello config";
        let first = applied(
            store
                .apply_change("default", "profiles/app.json", 0, "pc-a", Some(bytes))
                .unwrap(),
        );
        assert_eq!(first.version, 1);
        let first_hash = hash::sha256_hex_upper(bytes);
        assert_eq!(first.hash.as_deref(), Some(first_hash.as_str()));
        assert_eq!(first.device, "pc-a");
        assert!(first.time >= start && first.time <= unix_time());
        assert_eq!(store.list_heads().unwrap(), vec![first.clone()]);
        assert_eq!(
            store.history("default", "profiles/app.json").unwrap(),
            vec![first.clone()]
        );
        assert_eq!(
            store.read_data(&first_hash).unwrap().as_deref(),
            Some(bytes.as_slice())
        );

        let second = applied(
            store
                .apply_change("default", "profiles/app.json", 1, "pc-b", Some(bytes))
                .unwrap(),
        );
        assert_eq!(second.version, 2);
        assert_eq!(second.hash, first.hash);
        assert_eq!(second.device, "pc-b");
        assert_eq!(store.list_heads().unwrap(), vec![second.clone()]);
        assert_eq!(
            store.history("default", "profiles/app.json").unwrap(),
            vec![first.clone(), second.clone()]
        );
        let blob_count = fs::read_dir(temp.path().join("blobs"))
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.path().is_file())
            .count();
        assert_eq!(blob_count, 1);
    }

    #[test]
    fn rejects_stale_base_without_touching_history_or_blobs() {
        let temp = tempfile::tempdir().unwrap();
        let store = open_store(temp.path());
        let first = applied(
            store
                .apply_change("default", "config.json", 0, "pc-a", Some(b"v1"))
                .unwrap(),
        );
        let outcome = store
            .apply_change("default", "config.json", 0, "pc-b", Some(b"stale"))
            .unwrap();
        let current = match outcome {
            ApplyOutcome::Conflict(Some(current)) => current,
            other => panic!("期望返回当前版本冲突: {other:?}"),
        };
        assert_eq!(current, first);
        assert_eq!(
            store.history("default", "config.json").unwrap(),
            vec![first]
        );
        let stale_hash = hash::sha256_hex_upper(b"stale");
        assert!(store.read_data(&stale_hash).unwrap().is_none());

        let missing = store
            .apply_change("default", "missing.json", 3, "pc-b", None)
            .unwrap();
        assert!(matches!(missing, ApplyOutcome::Conflict(None)));
        assert!(store.history("default", "missing.json").unwrap().is_empty());
    }

    #[test]
    fn supports_deletion_tombstones_recreation_and_reopen() {
        let temp = tempfile::tempdir().unwrap();
        let (first, second, third) = {
            let store = open_store(temp.path());
            let first = applied(
                store
                    .apply_change("task", "a/b.json", 0, "pc-a", Some(b"content"))
                    .unwrap(),
            );
            let second = applied(
                store
                    .apply_change("task", "a/b.json", 1, "pc-b", None)
                    .unwrap(),
            );
            assert_eq!(second.version, 2);
            assert_eq!(second.hash, None);
            assert_eq!(second.device, "pc-b");
            assert_eq!(store.list_heads().unwrap(), vec![second.clone()]);

            let third = applied(
                store
                    .apply_change("task", "a/b.json", 2, "pc-a", Some(b"content"))
                    .unwrap(),
            );
            assert_eq!(third.version, 3);
            assert_eq!(third.hash, first.hash);

            let history = store.history("task", "a/b.json").unwrap();
            assert_eq!(history, vec![first.clone(), second.clone(), third.clone()]);
            let blob_count = fs::read_dir(temp.path().join("blobs"))
                .unwrap()
                .map(|entry| entry.unwrap())
                .filter(|entry| entry.path().is_file())
                .count();
            assert_eq!(blob_count, 1);
            (first, second, third)
        };

        let reopened = open_store(temp.path());
        assert_eq!(reopened.list_heads().unwrap(), vec![third.clone()]);
        assert_eq!(
            reopened.history("task", "a/b.json").unwrap(),
            vec![first, second, third]
        );
    }

    #[test]
    fn concurrent_cas_across_connections_accepts_only_one_change() {
        let temp = tempfile::tempdir().unwrap();
        let store_a = Arc::new(open_store(temp.path()));
        let store_b = Arc::new(open_store(temp.path()));
        let barrier = Arc::new(Barrier::new(2));

        let handles = [(store_a, "pc-a", &b"a"[..]), (store_b, "pc-b", &b"b"[..])]
            .into_iter()
            .map(|(store, device, payload)| {
                let barrier = barrier.clone();
                let device = device.to_string();
                let payload = payload.to_vec();
                std::thread::spawn(move || {
                    barrier.wait();
                    store
                        .apply_change("task", "config.json", 0, &device, Some(&payload))
                        .unwrap()
                })
            })
            .collect::<Vec<_>>();

        let mut applied_count = 0;
        let mut conflict_count = 0;
        for handle in handles {
            match handle.join().unwrap() {
                ApplyOutcome::Applied(_) => applied_count += 1,
                ApplyOutcome::Conflict(Some(head)) => {
                    assert_eq!(head.version, 1);
                    conflict_count += 1;
                }
                other => panic!("意外的并发结果: {other:?}"),
            }
        }
        assert_eq!(applied_count, 1);
        assert_eq!(conflict_count, 1);

        let reopened = open_store(temp.path());
        assert_eq!(reopened.list_heads().unwrap().len(), 1);
        assert_eq!(reopened.history("task", "config.json").unwrap().len(), 1);
    }

    #[test]
    fn enforces_size_limit_and_detects_corrupted_content() {
        let temp = tempfile::tempdir().unwrap();
        let store = open_store(temp.path());
        let oversized = vec![0u8; MAX_FILE_SIZE + 1];
        assert!(
            store
                .apply_change("task", "big.bin", 0, "pc", Some(&oversized))
                .is_err()
        );
        assert!(store.history("task", "big.bin").unwrap().is_empty());

        let head = applied(
            store
                .apply_change("task", "config.json", 0, "pc", Some(b"original"))
                .unwrap(),
        );
        let hash = head.hash.clone().unwrap();
        let blob_path = temp.path().join("blobs").join(&hash);
        fs::write(&blob_path, b"corrupted").unwrap();
        assert!(store.read_data(&hash).is_err());
        assert!(
            store
                .apply_change("task", "config.json", 1, "pc", Some(b"original"))
                .is_err()
        );
        assert_eq!(store.history("task", "config.json").unwrap(), vec![head]);
    }
}
