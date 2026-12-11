use std::io::Read;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use image::{ImageEncoder, RgbaImage};
use rusqlite::{Connection, OpenFlags, OptionalExtension, blob::Blob, params};
use sha2::{Digest, Sha256};
use syncclipboard::client::clipboard::{ClipboardSnapshot, ClipboardWrite};

const MAX_ENTRIES: usize = 100;
const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 16 * 1024 * 1024;
const MAX_IMAGE_PIXELS: usize = 16_777_216;

pub(super) struct Store(Connection);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Text = 1,
    Image = 2,
    Files = 3,
}

impl Kind {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Text => "文本",
            Self::Image => "图片",
            Self::Files => "文件",
        }
    }
}

impl TryFrom<i64> for Kind {
    type Error = anyhow::Error;

    fn try_from(value: i64) -> Result<Self> {
        match value {
            1 => Ok(Self::Text),
            2 => Ok(Self::Image),
            3 => Ok(Self::Files),
            _ => bail!("剪贴板条目类型无效：{value}"),
        }
    }
}

pub(super) struct Entry {
    pub id: i64,
    pub kind: Kind,
    pub summary: String,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path).context("无法打开本地剪贴板历史")?;
        db.busy_timeout(Duration::from_secs(1))?;
        db.execute_batch(
            "PRAGMA secure_delete = ON;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS clips (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 digest BLOB NOT NULL UNIQUE,
                 kind INTEGER NOT NULL,
                 summary TEXT NOT NULL,
                 payload BLOB NOT NULL
             );
             CREATE TABLE IF NOT EXISTS clip_recency (
                 clip_id INTEGER PRIMARY KEY REFERENCES clips(id) ON DELETE CASCADE,
                 recency INTEGER NOT NULL
             );",
        )?;
        Ok(Self(db))
    }

    pub fn record(&mut self, snapshot: ClipboardSnapshot) -> Result<()> {
        let (kind, summary, payload) = match snapshot {
            ClipboardSnapshot::Empty => return Ok(()),
            ClipboardSnapshot::Text(text) if text.is_empty() || text.len() > MAX_ENTRY_BYTES => {
                return Ok(());
            }
            ClipboardSnapshot::Text(text) => (
                Kind::Text,
                text.split_whitespace()
                    .flat_map(|word| word.chars().chain([' ']))
                    .take(160)
                    .collect::<String>()
                    .trim_end()
                    .to_owned(),
                text.into_bytes(),
            ),
            ClipboardSnapshot::Image {
                rgba,
                width,
                height,
            } => {
                if width.saturating_mul(height) > MAX_IMAGE_PIXELS {
                    return Ok(());
                }
                let (width, height) = (u32::try_from(width)?, u32::try_from(height)?);
                let image = RgbaImage::from_raw(width, height, rgba)
                    .ok_or_else(|| anyhow!("剪贴板图片尺寸与数据不匹配"))?;
                let mut png = Vec::new();
                image::codecs::png::PngEncoder::new(&mut png).write_image(
                    image.as_raw(),
                    width,
                    height,
                    image::ExtendedColorType::Rgba8,
                )?;
                (Kind::Image, format!("{width} × {height}"), png)
            }
            ClipboardSnapshot::Files(files) if files.is_empty() => return Ok(()),
            ClipboardSnapshot::Files(files) => {
                let first = files[0]
                    .file_name()
                    .unwrap_or(files[0].as_os_str())
                    .to_string_lossy();
                let name: String = first.chars().take(160).collect();
                let summary = if files.len() > 1 {
                    format!("{name} 等 {} 项", files.len())
                } else {
                    name
                };
                (Kind::Files, summary, serde_json::to_vec(&files)?)
            }
        };
        if payload.len() > MAX_ENTRY_BYTES {
            return Ok(());
        }
        let mut digest = Sha256::new();
        digest.update([kind as u8]);
        digest.update(&payload);
        let digest = digest.finalize();
        let tx = self.0.transaction()?;
        tx.execute("DELETE FROM clips WHERE digest = ?1", [digest.as_slice()])?;
        tx.execute(
            "INSERT INTO clips (digest, kind, summary, payload) VALUES (?1, ?2, ?3, ?4)",
            params![digest.as_slice(), kind as i64, summary, payload],
        )?;
        touch(&tx, tx.last_insert_rowid())?;
        tx.execute(
            "DELETE FROM clips WHERE id IN (
                 SELECT id FROM (
                     SELECT clips.id, row_number() OVER recent AS position,
                         sum(length(payload)) OVER recent AS bytes
                     FROM clips LEFT JOIN clip_recency ON clip_recency.clip_id = clips.id
                     WINDOW recent AS (ORDER BY COALESCE(recency, clips.id) DESC, clips.id DESC)
                 ) WHERE position > ?1 OR bytes > ?2
             )",
            params![MAX_ENTRIES, MAX_TOTAL_BYTES],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn promote(&self, id: i64) -> Result<()> {
        touch(&self.0, id)
    }

    pub fn open_preview(path: &Path) -> Result<Self> {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_secs(1))?;
        Ok(Self(db))
    }

    pub fn payload(&self, id: i64) -> Result<Blob<'_>> {
        Ok(self.0.blob_open("main", "clips", "payload", id, true)?)
    }

    pub fn text_preview(&self, id: i64, kind: Kind) -> Result<String> {
        match kind {
            Kind::Text => {
                const CHARACTERS: usize = 700;
                let mut prefix = Vec::new();
                self.payload(id)?
                    .take((4 * CHARACTERS) as u64)
                    .read_to_end(&mut prefix)?;
                Ok(String::from_utf8_lossy(&prefix)
                    .chars()
                    .take(CHARACTERS)
                    .collect())
            }
            Kind::Files => {
                let ClipboardWrite::Files(paths) = self.content(id)? else {
                    bail!("剪贴板条目不是文件");
                };
                let mut text = paths
                    .iter()
                    .take(5)
                    .map(|path| path.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("\n");
                if paths.len() > 5 {
                    text.push_str(&format!("\n另有 {} 项", paths.len() - 5));
                }
                Ok(text)
            }
            Kind::Image => bail!("图片不提供文本预览"),
        }
    }

    pub fn version(&self) -> Result<i64> {
        Ok(self
            .0
            .query_row("PRAGMA data_version", [], |row| row.get(0))?)
    }

    pub fn entries(&self, query: &str) -> Result<Vec<Entry>> {
        let query = query.trim().to_lowercase();
        let mut statement = self.0.prepare_cached(
            "SELECT clips.id, kind, summary,
                 CASE WHEN ?1 <> '' AND kind IN (1, 3) THEN CAST(payload AS TEXT) END
             FROM clips LEFT JOIN clip_recency ON clip_recency.clip_id = clips.id
             ORDER BY COALESCE(recency, clips.id) DESC, clips.id DESC",
        )?;
        let mut rows = statement.query([&query])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            let kind = Kind::try_from(row.get::<_, i64>(1)?)?;
            let summary: String = row.get(2)?;
            let body = row.get_ref(3)?.as_str_or_null()?;
            if query.is_empty() || matches_query(&query, &summary, kind, body)? {
                result.push(Entry {
                    id: row.get(0)?,
                    kind,
                    summary,
                });
            }
        }
        Ok(result)
    }

    pub fn content(&self, id: i64) -> Result<ClipboardWrite> {
        let record = self
            .0
            .query_row(
                "SELECT kind, payload FROM clips WHERE id = ?1",
                [id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
            .optional()?
            .ok_or_else(|| anyhow!("条目已不在本地历史中，请重新选择"))?;
        match Kind::try_from(record.0)? {
            Kind::Text => Ok(ClipboardWrite::Text(String::from_utf8(record.1)?)),
            Kind::Image => Ok(ClipboardWrite::ImagePng(record.1)),
            Kind::Files => Ok(ClipboardWrite::Files(serde_json::from_slice(&record.1)?)),
        }
    }
}

fn touch(db: &Connection, id: i64) -> Result<()> {
    // 最近使用的顺序独立存储；提升一个图片条目不需要重写原图载荷。
    db.execute(
        "INSERT INTO clip_recency (clip_id, recency)
         VALUES (?1, MAX(COALESCE((SELECT MAX(recency) FROM clip_recency), 0),
                        COALESCE((SELECT MAX(id) FROM clips), 0)) + 1)
         ON CONFLICT(clip_id) DO UPDATE SET recency = excluded.recency",
        [id],
    )?;
    Ok(())
}

fn matches_query(query: &str, summary: &str, kind: Kind, body: Option<&str>) -> Result<bool> {
    if summary.to_lowercase().contains(query) || kind.label().contains(query) {
        return Ok(true);
    }
    match (kind, body) {
        (Kind::Text, Some(text)) => Ok(text.to_lowercase().contains(query)),
        (Kind::Files, Some(paths)) => {
            let paths: Vec<String> = serde_json::from_str(paths)?;
            Ok(paths.iter().any(|path| path.to_lowercase().contains(query)))
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_payloads_searches_full_content_and_promotes_copies() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.db");
        let mut store = Store::open(&path)?;
        let full_text = format!("{}末尾 Needle", "开头".repeat(500));
        let files = vec![
            r"C:\模拟资料\First.txt".into(),
            r"D:\别处\Second.txt".into(),
        ];
        store.record(ClipboardSnapshot::Text(full_text.clone()))?;
        store.record(ClipboardSnapshot::Files(files.clone()))?;
        store.record(ClipboardSnapshot::Text(full_text.clone()))?;
        drop(store);

        let store = Store::open(&path)?;
        let all = store.entries("")?;
        assert_eq!(all.len(), 2);
        assert_eq!(store.entries("末尾 NEEDLE")?[0].id, all[0].id);
        assert_eq!(
            store.text_preview(all[0].id, Kind::Text)?,
            "开头".repeat(350)
        );
        assert_eq!(store.content(all[0].id)?, ClipboardWrite::Text(full_text));
        assert_eq!(store.entries(r"别处\second.txt")?[0].id, all[1].id);
        assert_eq!(store.content(all[1].id)?, ClipboardWrite::Files(files));
        Ok(())
    }

    #[test]
    fn promotes_existing_rows_without_rewriting_or_duplicating_payloads() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.db");
        let old = Connection::open(&path)?;
        old.execute_batch(
            "CREATE TABLE clips (
                id INTEGER PRIMARY KEY AUTOINCREMENT, digest BLOB NOT NULL UNIQUE,
                kind INTEGER NOT NULL, summary TEXT NOT NULL, payload BLOB NOT NULL
            );
            INSERT INTO clips (digest, kind, summary, payload) VALUES
                (X'01', 1, 'first', X'6669727374'),
                (X'02', 1, 'second', X'7365636f6e64');",
        )?;
        drop(old);

        let mut store = Store::open(&path)?;
        assert_eq!(store.entries("")?[0].id, 2);
        store.promote(1)?;
        store.promote(1)?;
        assert_eq!(
            store
                .entries("")?
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(store.content(1)?, ClipboardWrite::Text("first".into()));
        assert_eq!(store.content(2)?, ClipboardWrite::Text("second".into()));
        store.record(ClipboardSnapshot::Text("third".into()))?;
        drop(store);
        let store = Store::open(&path)?;
        assert_eq!(
            store
                .entries("")?
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            [3, 1, 2]
        );
        Ok(())
    }

    #[test]
    fn retention_keeps_recently_pasted_entries_without_exceeding_the_cap() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(&dir.path().join("local.db"))?;
        for i in 0..MAX_ENTRIES {
            store.record(ClipboardSnapshot::Text(format!("clip-{i:03}")))?;
        }
        store.promote(store.entries("clip-000")?[0].id)?;
        store.record(ClipboardSnapshot::Text(format!("clip-{MAX_ENTRIES:03}")))?;
        let entries = store.entries("")?;
        assert_eq!(entries.len(), MAX_ENTRIES);
        assert_eq!(entries[0].summary, format!("clip-{MAX_ENTRIES:03}"));
        assert_eq!(entries[1].summary, "clip-000");
        assert!(store.entries("clip-001")?.is_empty());
        Ok(())
    }
}
