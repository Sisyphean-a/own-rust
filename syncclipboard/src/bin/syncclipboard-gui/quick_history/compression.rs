use std::io::Cursor;
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use image::{ImageDecoder, ImageFormat};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use syncclipboard::client::config::{AppPaths, ClientConfig};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

use super::super::db_path;
use super::{Kind, check_pixels};

const DAY: i64 = 24 * 60 * 60;

pub(super) fn init(db: &Connection) -> Result<()> {
    // 老库只有排序序号，不能据此猜测时间；从首次升级起保留完整的 24 小时。
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS clip_images (
        clip_id INTEGER PRIMARY KEY REFERENCES clips(id) ON DELETE CASCADE,
        last_used INTEGER NOT NULL,
        saved_bytes INTEGER
    );",
    )?;
    db.execute(
        "INSERT OR IGNORE INTO clip_images (clip_id, last_used)
        SELECT id, unixepoch() FROM clips WHERE kind = ?1",
        [Kind::Image as i64],
    )?;
    Ok(())
}

pub(crate) fn saved_bytes(root: &Path) -> Result<u64> {
    let db = Connection::open_with_flags(db_path(root), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::ZERO)?;
    Ok(db.query_row(
        "SELECT COALESCE(SUM(saved_bytes), 0) FROM clip_images",
        [],
        |row| row.get(0),
    )?)
}

pub(in crate::quick_history) struct Worker {
    stop: Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub(in crate::quick_history) fn start(paths: AppPaths, errors: Sender<String>) -> Result<Self> {
        let (stop, wait) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("local-image-compression".into())
            .spawn(move || {
                let mut reclaim = false;
                while let Err(RecvTimeoutError::Timeout) =
                    wait.recv_timeout(Duration::from_secs(60))
                {
                    if let Err(error) = maintain(&paths, &mut reclaim) {
                        let _ = errors.send(format!("本地图片压缩失败：{error:#}"));
                    }
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }

    pub(in crate::quick_history) fn stop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn idle() -> Result<bool> {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        GetLastInputInfo(&mut info).ok()?;
    }
    Ok((unsafe { GetTickCount64() } as u32).wrapping_sub(info.dwTime) >= 60_000)
}

fn maintain(paths: &AppPaths, reclaim: &mut bool) -> Result<()> {
    if !idle()? || !ClientConfig::load(paths)?.sync.compress_local_images {
        return Ok(());
    }
    let mut db =
        Connection::open_with_flags(db_path(&paths.root), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_secs(1))?;
    db.pragma_update(None, "secure_delete", true)?;
    let now = chrono::Utc::now().timestamp();
    match compress_next(&mut db, now, || {
        Ok(idle()? && ClientConfig::load(paths)?.sync.compress_local_images)
    })? {
        Some(saved) => *reclaim |= saved > 0,
        None if *reclaim => {
            // 批次结束后才归还空页，避免逐张重写整个库。
            db.execute_batch("VACUUM")?;
            *reclaim = false;
        }
        _ => {}
    }
    Ok(())
}

fn compress_next(
    db: &mut Connection,
    now: i64,
    still_enabled: impl FnOnce() -> Result<bool>,
) -> Result<Option<usize>> {
    let cutoff = now - DAY;
    let item = db
        .query_row(
            "SELECT id, payload FROM clips JOIN clip_images ON id = clip_id
        WHERE kind = ?1 AND saved_bytes IS NULL AND last_used <= ?2
        ORDER BY last_used, id LIMIT 1",
            params![Kind::Image as i64, cutoff],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    let Some((id, original)) = item else {
        return Ok(None);
    };
    // 编码不占用数据库锁；回贴、重新复制、淘汰或者关闭开关均优先于压缩。
    let result = encode(&original);
    if !still_enabled()? {
        return Ok(Some(0));
    }
    let tx = db.transaction()?;
    let saved = match &result {
        Ok(Some(bytes)) => original.len() - bytes.len(),
        _ => 0,
    };
    if tx.execute(
        "UPDATE clip_images SET saved_bytes = ?1 WHERE clip_id = ?2
        AND last_used <= ?3 AND saved_bytes IS NULL",
        params![saved, id, cutoff],
    )? == 0
    {
        return Ok(Some(0));
    }
    if let Ok(Some(bytes)) = &result {
        // digest 仍标识原始复制内容，重复复制原图时应替换旧副本。
        ensure!(
            tx.execute(
                "UPDATE clips SET payload = ?1 WHERE id = ?2 AND kind = ?3",
                params![bytes, id, Kind::Image as i64]
            )? == 1,
            "图片记录已失效"
        );
    }
    tx.commit()?;
    result.with_context(|| format!("记录 {id} 已保留原图"))?;
    Ok(Some(saved))
}

fn encode(original: &[u8]) -> Result<Option<Vec<u8>>> {
    let format = image::guess_format(original)?;
    let mut decoder: Box<dyn ImageDecoder> = match format {
        ImageFormat::Png => {
            let png = image::codecs::png::PngDecoder::new(Cursor::new(original))?;
            if png.is_apng()? {
                return Ok(None);
            }
            Box::new(png)
        }
        ImageFormat::Jpeg => Box::new(image::codecs::jpeg::JpegDecoder::new(Cursor::new(
            original,
        ))?),
        _ => return Ok(None),
    };
    let (width, height) = decoder.dimensions();
    check_pixels(width as usize, height as usize)?;
    // WebP 单边最大 16383；高位深、带方向信息的照片不能静默丢精度或旋转。
    if width > 16383
        || height > 16383
        || decoder.color_type().bytes_per_pixel() > decoder.color_type().channel_count()
        || decoder.orientation()? != image::metadata::Orientation::NoTransforms
    {
        return Ok(None);
    }
    let pixels = image::DynamicImage::from_decoder(decoder)?.into_rgba8();
    let lossless = format == ImageFormat::Png;
    let mut config = webp::WebPConfig::new().map_err(|_| anyhow!("无法初始化 WebP 编码器"))?;
    config.lossless = lossless.into();
    config.quality = if lossless { 75.0 } else { 90.0 };
    config.exact = 1;
    let encoded = webp::Encoder::from_rgba(&pixels, width, height)
        .encode_advanced(&config)
        .map_err(|error| anyhow!("WebP 编码失败：{error:?}"))?;
    if encoded.len() as u64 * 10 > original.len() as u64 * 9 {
        return Ok(None);
    }
    let decoded = image::load_from_memory_with_format(&encoded, ImageFormat::WebP)?.into_rgba8();
    ensure!(decoded.dimensions() == (width, height), "压缩后尺寸不一致");
    ensure!(!lossless || pixels == decoded, "无损校验未通过");
    Ok(Some(encoded.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::super::Store;
    use super::*;
    use syncclipboard::client::clipboard::{ClipboardSnapshot, ClipboardWrite};

    fn add_image(store: &mut Store) -> Result<i64> {
        store.record(ClipboardSnapshot::Image {
            width: 512,
            height: 256,
            rgba: [255, 80, 70, 0, 30, 190, 65, 128].repeat(512 * 128),
        })?;
        Ok(store.entries("")?[0].id)
    }

    fn bytes(store: &Store, id: i64) -> Result<Vec<u8>> {
        let ClipboardWrite::ImagePng(bytes) = store.content(id)? else {
            anyhow::bail!("应为图片")
        };
        Ok(bytes)
    }

    #[test]
    fn old_images_get_a_full_day_then_shrink_once_without_pixel_loss() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir(dir.path().join("data"))?;
        let path = db_path(dir.path());
        let mut store = Store::open(&path)?;
        let id = add_image(&mut store)?;
        let original = bytes(&store, id)?;
        store.0.execute_batch("DROP TABLE clip_images")?;
        drop(store);
        let mut store = Store::open(&path)?;
        let start: i64 = store
            .0
            .query_row("SELECT last_used FROM clip_images", [], |row| row.get(0))?;
        assert_eq!(
            compress_next(&mut store.0, start + DAY - 1, || Ok(true))?,
            None
        );
        let saved = compress_next(&mut store.0, start + DAY, || Ok(true))?.unwrap();
        store.0.execute_batch("VACUUM")?;
        drop(store);
        let mut store = Store::open(&path)?;
        let compressed = bytes(&store, id)?;
        assert_eq!(image::guess_format(&compressed)?, ImageFormat::WebP);
        assert_eq!(
            image::load_from_memory(&original)?.into_rgba8(),
            image::load_from_memory(&compressed)?.into_rgba8()
        );
        assert_eq!(original.len() - compressed.len(), saved);
        assert_eq!(saved_bytes(dir.path())?, saved as u64);
        store.promote(id)?;
        assert_eq!(
            compress_next(&mut store.0, start + 2 * DAY, || Ok(true))?,
            None
        );
        add_image(&mut store)?;
        assert_eq!(store.entries("")?.len(), 1);
        assert_eq!(saved_bytes(dir.path())?, 0);
        Ok(())
    }

    #[test]
    fn failed_replacement_rolls_back_both_payload_and_savings() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(&dir.path().join("history.db"))?;
        let id = add_image(&mut store)?;
        let original = bytes(&store, id)?;
        store.0.execute_batch(
            "UPDATE clip_images SET last_used=0;
            CREATE TRIGGER reject_write BEFORE UPDATE OF payload ON clips
            BEGIN SELECT RAISE(ABORT, '模拟写入失败'); END;",
        )?;
        let error = compress_next(&mut store.0, DAY, || Ok(true)).unwrap_err();
        assert!(error.to_string().contains("模拟写入失败"));
        assert_eq!(bytes(&store, id)?, original);
        store.0.execute_batch("DROP TRIGGER reject_write")?;
        assert!(compress_next(&mut store.0, DAY, || Ok(true))?.is_some_and(|saved| saved > 0));
        Ok(())
    }

    #[test]
    fn reuse_or_disable_during_encoding_keeps_original() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("history.db");
        let mut store = Store::open(&path)?;
        let id = add_image(&mut store)?;
        let original = bytes(&store, id)?;
        store.0.execute("UPDATE clip_images SET last_used=0", [])?;
        compress_next(&mut store.0, DAY, || Ok(false))?;
        assert_eq!(bytes(&store, id)?, original);
        let panel = Store::open(&path)?;
        compress_next(&mut store.0, DAY, || {
            panel.promote(id)?;
            Ok(true)
        })?;
        assert_eq!(bytes(&store, id)?, original);
        assert_eq!(compress_next(&mut store.0, DAY, || Ok(true))?, None);
        Ok(())
    }

    #[test]
    fn jpeg_retains_resolution_and_webp_is_not_recompressed() -> Result<()> {
        let mut jpg = Vec::new();
        let image = image::RgbImage::from_fn(640, 480, |x, y| {
            image::Rgb([x as u8, y as u8, (x + y) as u8])
        });
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 99).encode_image(&image)?;
        let webp = encode(&jpg)?.context("预期高质量照片可缩小")?;
        assert!(webp.len() * 10 <= jpg.len() * 9);
        let decoded = image::load_from_memory(&webp)?.into_rgb8();
        assert_eq!(decoded.dimensions(), image.dimensions());
        assert!(encode(&webp)?.is_none());
        Ok(())
    }
}
