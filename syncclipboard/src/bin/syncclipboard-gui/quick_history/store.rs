pub(super) mod compression;

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use image::{ImageEncoder, RgbaImage};
use rusqlite::{Connection, OpenFlags, OptionalExtension, blob::Blob, params};
use sha2::{Digest, Sha256};
use syncclipboard::client::clipboard::{ClipboardSnapshot, ClipboardWrite};
use syncclipboard::core::hash::is_image_extension;

const MAX_ENTRIES: usize = 100;
const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 16 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
pub(super) const MAX_IMAGE_PIXELS: usize = 50_331_648;

fn check_pixels(width: usize, height: usize) -> Result<()> {
    if width.saturating_mul(height) > MAX_IMAGE_PIXELS {
        bail!("图片 {width} × {height} 超过 {MAX_IMAGE_PIXELS} 像素上限，未收录");
    }
    Ok(())
}

pub(super) struct Store(Connection, std::cell::Cell<Option<Search>>);

struct Search {
    version: i64,
    changes: u64,
    query: String,
    matches: Vec<Entry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Text = 1,
    Image = 2,
    Files = 3,
    Folder = 4,
}

impl Kind {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Text => "文本",
            Self::Image => "图片",
            Self::Files => "文件",
            Self::Folder => "文件夹",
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
            4 => Ok(Self::Folder),
            _ => bail!("剪贴板条目类型无效：{value}"),
        }
    }
}

#[derive(Clone)]
pub(super) struct Entry {
    pub id: i64,
    pub kind: Kind,
    pub summary: String,
    /// 单文件且扩展名可预览的图片；保留文件类型以继续按文件粘贴。
    pub image_file: bool,
}

pub(super) enum PreviewInput<'a> {
    Image(Blob<'a>),
    File(PathBuf),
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
        compression::init(&db)?;
        upgrade_folder_kinds(&db)?;
        Ok(Self(db, Default::default()))
    }

    pub fn record(&mut self, snapshot: ClipboardSnapshot) -> Result<()> {
        let (kind, summary, payload) = match snapshot {
            ClipboardSnapshot::Empty => return Ok(()),
            ClipboardSnapshot::Text(text) if text.is_empty() => return Ok(()),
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
                check_pixels(width, height)?;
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
                let kind = if files.len() == 1 && files[0].is_dir() {
                    Kind::Folder
                } else {
                    Kind::Files
                };
                (kind, summary, serde_json::to_vec(&files)?)
            }
        };
        self.insert(kind, summary, payload)
    }

    pub fn record_image(&mut self, bytes: Vec<u8>) -> Result<()> {
        let (width, height) = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()?
            .into_dimensions()?;
        check_pixels(width as usize, height as usize)?;
        self.insert(Kind::Image, format!("{width} × {height}"), bytes)
    }

    fn insert(&mut self, kind: Kind, summary: String, payload: Vec<u8>) -> Result<()> {
        let limit = if kind == Kind::Image {
            MAX_IMAGE_BYTES
        } else {
            MAX_ENTRY_BYTES
        };
        if payload.len() > limit {
            bail!(
                "{}大小 {} 字节，超过单条 {} MiB 上限，未收录",
                kind.label(),
                payload.len(),
                limit / 1024 / 1024
            );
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
        let tx = self.0.unchecked_transaction()?;
        touch(&tx, id)?;
        tx.commit()?;
        Ok(())
    }

    pub fn open_preview(path: &Path) -> Result<Self> {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_secs(1))?;
        Ok(Self(db, Default::default()))
    }

    pub fn payload(&self, id: i64) -> Result<Blob<'_>> {
        Ok(self.0.blob_open("main", "clips", "payload", id, true)?)
    }

    /// 预览来源：剪贴板图片直接读历史库，图片文件按路径读取。
    pub(super) fn preview_input(&self, id: i64) -> Result<PreviewInput<'_>> {
        let kind: i64 = self
            .0
            .query_row("SELECT kind FROM clips WHERE id = ?1", [id], |row| {
                row.get(0)
            })?;
        match Kind::try_from(kind)? {
            Kind::Image => Ok(PreviewInput::Image(self.payload(id)?)),
            Kind::Files => {
                let payload = self.payload(id)?;
                let paths: Vec<PathBuf> = serde_json::from_reader(payload)?;
                let path = paths
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow!("条目没有文件路径"))?;
                let name = path.to_string_lossy();
                if !is_image_extension(&name) {
                    bail!("不是可预览的图片文件");
                }
                Ok(PreviewInput::File(path))
            }
            other => bail!("{}不提供图片预览", other.label()),
        }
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
            Kind::Files | Kind::Folder => {
                let paths = match self.content(id)? {
                    ClipboardWrite::Files(paths) => paths,
                    ClipboardWrite::FilesWithImage { files, .. } => files,
                    _ => bail!("剪贴板条目不是文件"),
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
        // 摘要和正文必须来自同一快照，避免采集线程淘汰正在匹配的行。
        let tx = self.0.unchecked_transaction()?;
        let version = self.version()?;
        let changes = tx.total_changes();
        // data_version 只反映其他连接的提交；本连接也可能写入或置顶。
        let previous = self.1.take().filter(|last| {
            last.version == version && last.changes == changes && query.contains(&last.query)
        });
        let candidates = match previous {
            Some(last) => last.matches,
            None => self.summaries()?,
        };
        if query.is_empty() {
            tx.commit()?;
            return Ok(candidates);
        }
        let mut matches = Vec::with_capacity(candidates.len());
        {
            let mut body =
                tx.prepare_cached("SELECT CAST(payload AS TEXT) FROM clips WHERE id = ?1")?;
            for entry in candidates {
                if !summary_matches(&query, &entry.summary, entry.kind) {
                    if entry.kind == Kind::Image {
                        continue;
                    }
                    let mut rows = body.query([entry.id])?;
                    let row = rows.next()?.context("找不到剪贴板条目")?;
                    let text = row.get_ref(0)?.as_str()?;
                    if !matches_body(&query, entry.kind, text)? {
                        continue;
                    }
                }
                matches.push(entry);
            }
        }
        tx.commit()?;
        self.1.set(Some(Search {
            version,
            changes,
            query,
            matches: matches.clone(),
        }));
        Ok(matches)
    }

    fn summaries(&self) -> Result<Vec<Entry>> {
        let mut entries = Vec::new();
        let mut seen_text = HashSet::new();
        let mut seen_paths = HashSet::new();
        // 只对摘要相同的文本核对全文；按最近使用顺序保留第一份原文，不改写历史库。
        let mut statement = self.0.prepare_cached(
            "WITH repeated AS (
                 SELECT summary FROM clips WHERE kind = 1 GROUP BY summary HAVING COUNT(*) > 1
             )
             SELECT clips.id, kind, summary,
                    kind IN (3, 4) OR (kind = 1 AND summary IN repeated)
             FROM clips LEFT JOIN clip_recency ON clip_recency.clip_id = clips.id
             ORDER BY COALESCE(recency, clips.id) DESC, clips.id DESC",
        )?;
        // 排序只携带元数据，避免 SQLite 将大段正文写入临时排序文件。
        let mut payload = self
            .0
            .prepare_cached("SELECT CAST(payload AS TEXT) FROM clips WHERE id = ?1")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let kind = Kind::try_from(row.get::<_, i64>(1)?)?;
            let summary: String = row.get(2)?;
            let mut image_file = false;
            if row.get::<_, bool>(3)? {
                let mut bodies = payload.query([id])?;
                let body = bodies
                    .next()?
                    .context("找不到剪贴板条目")?
                    .get_ref(0)?
                    .as_str()?;
                if kind == Kind::Text {
                    // 不同来源可能附带末尾换行，或分别使用 CRLF 和 LF。保留缩进及正文空格。
                    let text = body.trim_end_matches(['\r', '\n']);
                    let normalized = text.replace("\r\n", "\n");
                    if !seen_text.insert(Sha256::digest(normalized.as_bytes())) {
                        continue;
                    }
                } else {
                    // 旧库的同一路径可能分别按文件列表和文件夹计算过标识。
                    if !seen_paths.insert(Sha256::digest(body.as_bytes())) {
                        continue;
                    }
                    image_file = kind == Kind::Files
                        && serde_json::from_str::<Vec<String>>(body)
                            .is_ok_and(|paths| paths.len() == 1 && is_image_extension(&paths[0]));
                }
            }
            entries.push(Entry {
                id,
                kind,
                summary,
                image_file,
            });
        }
        Ok(entries)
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
            Kind::Files => {
                let paths: Vec<PathBuf> = serde_json::from_slice(&record.1)?;
                if paths.len() == 1 {
                    let path = &paths[0];
                    let name = path.to_string_lossy();
                    if is_image_extension(&name)
                        && std::fs::metadata(path)
                            .is_ok_and(|metadata| metadata.len() <= MAX_ENTRY_BYTES as u64)
                        && let Ok(image) = std::fs::read(path)
                    {
                        return Ok(ClipboardWrite::FilesWithImage {
                            files: paths,
                            image,
                        });
                    }
                }
                Ok(ClipboardWrite::Files(paths))
            }
            Kind::Folder => Ok(ClipboardWrite::Files(serde_json::from_slice(&record.1)?)),
        }
    }
}

/// 旧库只有“文件”类型；把指向仍存在目录的条目一次升级为文件夹。
fn upgrade_folder_kinds(db: &Connection) -> Result<()> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version >= 1 {
        return Ok(());
    }
    let upgrades = {
        let mut statement =
            db.prepare("SELECT id, CAST(payload AS TEXT) FROM clips WHERE kind = 3")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut upgrades = Vec::new();
        for row in rows {
            let (id, payload) = row?;
            let Ok(paths) = serde_json::from_str::<Vec<PathBuf>>(&payload) else {
                continue;
            };
            if paths.len() == 1 && paths[0].is_dir() {
                upgrades.push(id);
            }
        }
        upgrades
    };
    for id in upgrades {
        db.execute(
            "UPDATE clips SET kind = ?1 WHERE id = ?2",
            params![Kind::Folder as i64, id],
        )?;
    }
    db.pragma_update(None, "user_version", 1)?;
    Ok(())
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
    db.execute(
        "INSERT INTO clip_images (clip_id, last_used)
         SELECT id, unixepoch() FROM clips WHERE id = ?1 AND kind = ?2
         ON CONFLICT(clip_id) DO UPDATE SET last_used = excluded.last_used",
        params![id, Kind::Image as i64],
    )?;
    Ok(())
}

fn summary_matches(query: &str, summary: &str, kind: Kind) -> bool {
    contains_case_insensitive(summary, query) || kind.label().contains(query)
}

fn matches_body(query: &str, kind: Kind, body: &str) -> Result<bool> {
    match kind {
        Kind::Text => Ok(contains_case_insensitive(body, query)),
        Kind::Files | Kind::Folder => {
            let paths: Vec<String> = serde_json::from_str(body)?;
            Ok(paths
                .iter()
                .any(|path| contains_case_insensitive(path, query)))
        }
        Kind::Image => Ok(false),
    }
}

/// 未折叠文本先做精确匹配；只有大小写不同时才分配小写副本。
fn contains_case_insensitive(haystack: &str, folded: &str) -> bool {
    haystack.contains(folded) || haystack.to_lowercase().contains(folded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refined_search_tracks_writes_promotions_and_backspace() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.db");
        let mut reader = Store::open(&path)?;
        let mut writer = Store::open(&path)?;
        reader.record(ClipboardSnapshot::Text("alpha".into()))?;
        reader.record(ClipboardSnapshot::Text("alpine".into()))?;
        let first = reader.entries("AL")?[1].id;
        reader.promote(first)?;
        assert_eq!(reader.entries("alp")?[0].id, first);
        assert_eq!(reader.entries("alph")?.len(), 1);
        assert!(reader.entries("alphabet")?.is_empty());

        writer.record(ClipboardSnapshot::Text("alphabetical".into()))?;
        assert_eq!(reader.entries("alphabetic")?.len(), 1);
        assert_eq!(reader.entries("al")?.len(), 3);
        reader.record(ClipboardSnapshot::Text("alps".into()))?;
        assert_eq!(reader.entries("alp")?.len(), 4);
        Ok(())
    }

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
    fn lists_one_copy_across_line_endings_without_merging_similar_text() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.db");
        let mut store = Store::open(&path)?;
        let prefix = "前缀".repeat(90);
        let latest = format!("{prefix}\r\n正文\r\n");
        for text in [
            format!("{prefix}\n正文"),
            format!("{prefix}\n正文补充"),
            latest.clone(),
        ] {
            store.record(ClipboardSnapshot::Text(text))?;
        }
        drop(store);
        let store = Store::open(&path)?;
        let all = store.entries("")?;
        assert_eq!(all.len(), 2);
        assert_eq!(store.content(all[0].id)?, ClipboardWrite::Text(latest));
        assert_eq!(store.entries("正文")?.len(), 2);
        assert_eq!(store.entries("正文补充")?[0].id, all[1].id);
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
    fn large_image_is_kept_and_oversized_input_is_reported() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(&dir.path().join("images.db"))?;
        let mut state = 123u32;
        let rgba = (0..(2048 * 2050 * 4))
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();
        store.record(ClipboardSnapshot::Image {
            rgba,
            width: 2048,
            height: 2050,
        })?;
        let entries = store.entries("")?;
        assert_eq!(entries.len(), 1);
        assert!(store.payload(entries[0].id)?.len() > 16 * 1024 * 1024);
        let error = store
            .record(ClipboardSnapshot::Image {
                rgba: Vec::new(),
                width: usize::MAX,
                height: 2,
            })
            .unwrap_err();
        assert!(error.to_string().contains("像素"));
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

    #[test]
    fn detects_image_files_without_changing_paste_semantics() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let image = dir.path().join("shot.png");
        std::fs::write(&image, [0u8; 8])?;
        let mut store = Store::open(&dir.path().join("local.db"))?;
        store.record(ClipboardSnapshot::Files(vec![image.clone()]))?;
        let entry = store.entries("")?.remove(0);
        assert_eq!(entry.kind, Kind::Files);
        assert!(entry.image_file);
        match store.content(entry.id)? {
            ClipboardWrite::FilesWithImage {
                files,
                image: bytes,
            } => {
                assert_eq!(files, vec![image.clone()]);
                assert_eq!(bytes, vec![0u8; 8]);
            }
            _ => bail!("图片文件应以文件+图片形式回贴"),
        }
        match store.preview_input(entry.id)? {
            PreviewInput::File(path) => assert_eq!(path, image),
            PreviewInput::Image(_) => bail!("图片文件不应当作内嵌图片"),
        }
        Ok(())
    }

    #[test]
    fn records_directories_as_folders_and_upgrades_old_rows() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = dir.path().join("资料");
        std::fs::create_dir(&folder)?;
        let path = dir.path().join("local.db");

        let mut store = Store::open(&path)?;
        store.record(ClipboardSnapshot::Files(vec![folder.clone()]))?;
        let entries = store.entries("")?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, Kind::Folder);
        assert_eq!(entries[0].summary, "资料");
        assert_eq!(
            store.content(entries[0].id)?,
            ClipboardWrite::Files(vec![folder.clone()])
        );
        assert_eq!(store.entries("文件夹")?[0].id, entries[0].id);
        drop(store);

        // 模拟旧库：同一目录被记录为 Files，且迁移版本未推进。
        let connection = Connection::open(&path)?;
        connection.execute("DELETE FROM clip_recency", [])?;
        connection.execute("DELETE FROM clips", [])?;
        connection.execute(
            "INSERT INTO clips (digest, kind, summary, payload) VALUES (X'01', 3, '资料', ?1)",
            [serde_json::to_vec(&[&folder])?],
        )?;
        connection.pragma_update(None, "user_version", 0)?;
        drop(connection);

        let mut store = Store::open(&path)?;
        let entries = store.entries("")?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, Kind::Folder);
        store.record(ClipboardSnapshot::Files(vec![folder]))?;
        assert_eq!(store.entries("")?.len(), 1);
        Ok(())
    }
}
