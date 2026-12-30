//! 独立 SQLite 文件版本存储与内容寻址 blob 存储。
//!
//! 同源普通编辑按固定窗口保留最新记录；内容按大写 SHA-256 去重，写入使用同目录临时文件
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
            CREATE INDEX IF NOT EXISTS FileSyncHash ON FileSyncVersions(Hash);
            CREATE TABLE IF NOT EXISTS FileSyncGarbage (Hash TEXT PRIMARY KEY NOT NULL);
            CREATE TABLE IF NOT EXISTS FileSyncWindows (
                Task TEXT NOT NULL, Path TEXT NOT NULL, Version INTEGER NOT NULL,
                Source TEXT NOT NULL, Started INTEGER NOT NULL,
                PRIMARY KEY (Task, Path)
            );
            "#,
        )?;
        let store = Self {
            connection: Mutex::new(connection),
            blob_dir,
        };
        store.collect_garbage(&mut *store.lock_connection()?);
        Ok(store)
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
        self.apply_edit(task, path, base, device, data, None)
    }

    pub(crate) fn apply_edit(
        &self,
        task: &str,
        path: &str,
        base: i64,
        device: &str,
        data: Option<&[u8]>,
        edit_source: Option<&str>,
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
        let mut retired = false;
        // 窗口只属于紧邻的上一版。旧客户端、恢复、删除及重建都会截断窗口。
        let window = transaction.query_row(
            "DELETE FROM FileSyncWindows WHERE Task=?1 AND Path=?2 RETURNING Version, Source, Started",
            params![task, path],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?)),
        ).optional()?;
        if let Some(source) = edit_source.filter(|s| !s.is_empty())
            && file_hash.is_some()
            && let Some(previous) = current.filter(|h| h.hash.is_some())
        {
            let mut started = time;
            if let Some((version, owner, start)) = window
                && version == base
                && owner == source
                && previous.device == device
                && time >= previous.time
                && (0..1800).contains(&(time - start))
            {
                transaction.execute(
                    "INSERT OR IGNORE INTO FileSyncGarbage(Hash) VALUES (?1)",
                    params![previous.hash],
                )?;
                retired = true;
                transaction.execute(
                    "DELETE FROM FileSyncVersions WHERE Task=?1 AND Path=?2 AND Version=?3",
                    params![task, path, base],
                )?;
                started = start;
            }
            transaction.execute(
                "INSERT INTO FileSyncWindows (Task, Path, Version, Source, Started) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![task, path, next_version, source, started],
            )?;
        }
        transaction.execute(
            r#"
            INSERT INTO FileSyncVersions (Task, Path, Version, Hash, Device, Time)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            "#,
            params![task, path, next_version, file_hash.as_deref(), device, time],
        )?;
        transaction.commit()?;
        if retired {
            self.collect_garbage(&mut connection);
        }
        Ok(ApplyOutcome::Applied(Head {
            task: task.to_string(),
            path: path.to_string(),
            version: next_version,
            hash: file_hash,
            device: device.to_string(),
            time,
        }))
    }

    // 历史已提交，回收失败不能让客户端误判提交结果。队列随版本事务持久化。
    fn collect_garbage(&self, connection: &mut Connection) {
        if let Err(error) = self.drain_garbage(connection) {
            tracing::warn!(%error, "文件同步内容回收失败，将在下次合并或启动时重试");
        }
    }

    fn drain_garbage(&self, connection: &mut Connection) -> Result<()> {
        // 在写锁内重查所有任务的引用，避免并发提交重新使用相同内容。
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut query = tx.prepare("SELECT Hash FROM FileSyncGarbage")?;
        let hashes = query
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(query);
        for hash in hashes {
            if !hash::is_valid_sha256(&hash) {
                bail!("无效的待回收内容标识");
            }
            let used: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM FileSyncVersions WHERE Hash=?1)",
                [&hash],
                |row| row.get(0),
            )?;
            if !used {
                match fs::remove_file(self.blob_dir.join(&hash)) {
                    Ok(()) => (),
                    Err(e) if e.kind() == ErrorKind::NotFound => (),
                    Err(e) => {
                        tracing::warn!(%e, %hash, "文件同步内容暂未回收，将重试");
                        continue;
                    }
                }
            }
            tx.execute("DELETE FROM FileSyncGarbage WHERE Hash=?1", [&hash])?;
        }
        tx.commit()?;
        Ok(())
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
    fn edit_windows_keep_recovery_points_and_advance_cas() {
        let temp = tempfile::tempdir().unwrap();
        let store = open_store(temp.path());
        let edit = |base, source| {
            applied(
                store
                    .apply_edit("t", "p", base, "pc", Some(&[base as u8]), source)
                    .unwrap(),
            )
        };
        let initial = edit(0, Some("a"));
        let middle = edit(1, Some("a"));
        let latest = edit(2, Some("a"));
        assert_eq!(latest.version, 3);
        assert_eq!(store.history("t", "p").unwrap(), vec![initial, latest]);
        assert_eq!(
            store.read_data(middle.hash.as_ref().unwrap()).unwrap(),
            None
        );
        assert!(matches!(
            store
                .apply_edit("t", "p", 2, "pc", Some(b"old"), Some("a"))
                .unwrap(),
            ApplyOutcome::Conflict(_)
        ));
        // 窗口起点已满半小时，即使前一次保存刚完成也要留下恢复点。
        store
            .lock_connection()
            .unwrap()
            .execute(
                "UPDATE FileSyncWindows SET Started=?1",
                [unix_time() - 1800],
            )
            .unwrap();
        edit(3, Some("a"));
        edit(4, Some("b"));
        edit(5, Some("a"));
        edit(6, None);
        edit(7, Some("a"));
        edit(8, Some("a"));
        let versions: Vec<_> = store
            .history("t", "p")
            .unwrap()
            .iter()
            .map(|h| h.version)
            .collect();
        assert_eq!(versions, [1, 3, 4, 5, 6, 7, 9]);
    }

    #[test]
    fn retiring_a_blob_preserves_other_tasks_history() {
        let temp = tempfile::tempdir().unwrap();
        let store = open_store(temp.path());
        let shared = applied(
            store
                .apply_change("other", "file", 0, "pc", Some(b"shared"))
                .unwrap(),
        );
        store.apply_change("other", "file", 1, "pc", None).unwrap();
        for (base, bytes) in [b"first".as_slice(), b"shared", b"latest"]
            .into_iter()
            .enumerate()
        {
            applied(
                store
                    .apply_edit("t", "p", base as i64, "pc", Some(bytes), Some("a"))
                    .unwrap(),
            );
        }
        assert_eq!(
            store
                .read_data(shared.hash.as_ref().unwrap())
                .unwrap()
                .as_deref(),
            Some(b"shared".as_slice())
        );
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
