use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use anyhow::{Context, Result, anyhow, bail, ensure};

use super::store::{MAX_IMAGE_PIXELS, PreviewInput, Store};

const SIZE: [usize; 2] = [256, 144];

pub(super) struct Thumbnail {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
}

pub(super) struct Thumbnails {
    path: PathBuf,
    visible: Vec<i64>,
    images: HashMap<i64, Result<Thumbnail, String>>,
    detail_request: Option<Request>,
    detail: Option<Result<Thumbnail, String>>,
    dirty: bool,
    worker: Option<Worker>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Request {
    Row(i64),
    Detail(i64, [usize; 2]),
}

struct Worker {
    requests: Sender<Vec<Request>>,
    results: Receiver<(Request, Result<Thumbnail>)>,
}

impl Thumbnails {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            visible: Vec::new(),
            images: HashMap::new(),
            detail_request: None,
            detail: None,
            dirty: false,
            worker: None,
        }
    }

    pub fn get(&self, id: i64) -> Option<&Result<Thumbnail, String>> {
        self.images.get(&id)
    }

    pub fn request_detail(&mut self, detail: Option<(i64, [usize; 2])>) {
        let request = detail.map(|(id, limit)| Request::Detail(id, limit));
        if self.detail_request != request {
            self.detail_request = request;
            self.detail = None;
            self.dirty = true;
        }
    }

    pub fn detail(&self) -> Option<&Result<Thumbnail, String>> {
        self.detail.as_ref()
    }

    pub fn refresh(&mut self, visible: Vec<i64>) -> Result<bool> {
        if self.visible != visible {
            self.images.retain(|id, _| visible.contains(id));
            self.visible = visible;
            self.dirty = true;
        }
        let mut changed = false;
        if let Some(worker) = &self.worker {
            for (request, result) in worker.results.try_iter() {
                let result = result.map_err(|error| format!("无法预览图片：{error:#}"));
                match request {
                    Request::Row(id) if self.visible.contains(&id) => {
                        self.images.insert(id, result);
                        changed = true;
                    }
                    Request::Detail(..) if self.detail_request == Some(request) => {
                        self.detail = Some(result);
                        changed = true;
                    }
                    _ => (),
                }
            }
        }
        if self.dirty {
            let mut pending = Vec::new();
            if self.detail.is_none() {
                pending.extend(self.detail_request);
            }
            pending.extend(
                self.visible
                    .iter()
                    .copied()
                    .filter(|id| !self.images.contains_key(id))
                    .map(Request::Row),
            );
            if self.worker.is_none() && !pending.is_empty() {
                self.worker = Some(Worker::start(self.path.clone())?);
            }
            if let Some(worker) = &self.worker {
                worker
                    .requests
                    .send(pending)
                    .context("图片预览线程已退出")?;
            }
            self.dirty = false;
        }
        Ok(changed)
    }
}

impl Worker {
    fn start(path: PathBuf) -> Result<Self> {
        let (requests, work) = mpsc::channel::<Vec<Request>>();
        let (ready, results) = mpsc::channel();
        thread::Builder::new()
            .name("clipboard-thumbnails".into())
            .spawn(move || {
                let store = Store::open_preview(&path);
                let mut pending = Vec::new();
                loop {
                    if pending.is_empty() {
                        let Ok(next) = work.recv() else {
                            break;
                        };
                        pending = next.into_iter().rev().collect();
                    }
                    // 滚动只保留最近的可见区域，避免预览请求积压。
                    if let Some(next) = work.try_iter().last() {
                        pending = next.into_iter().rev().collect();
                    }
                    let Some(request) = pending.pop() else {
                        continue;
                    };
                    let (id, limit) = match request {
                        Request::Row(id) => (id, SIZE),
                        Request::Detail(id, limit) => (id, limit),
                    };
                    let image = match &store {
                        Ok(store) => store.preview_input(id).and_then(|input| match input {
                            PreviewInput::Image(blob) => {
                                stored_thumbnail(BufReader::with_capacity(16 * 1024, blob), limit)
                            }
                            PreviewInput::File(path) => file_thumbnail(&path, limit),
                        }),
                        Err(error) => Err(anyhow!("无法打开本地预览库：{error:#}")),
                    };
                    if ready.send((request, image)).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self { requests, results })
    }
}

fn stored_thumbnail(mut input: impl BufRead + Seek, limit: [usize; 2]) -> Result<Thumbnail> {
    let header = input.fill_buf()?;
    // 旧记录和非交错 PNG 保留逐行采样；原始 JPEG、交错 PNG 使用对应解码器。
    if image::guess_format(header)? == image::ImageFormat::Png && header.get(28) == Some(&0) {
        return thumbnail(input, limit);
    }
    let decoder = image::ImageReader::new(input)
        .with_guessed_format()?
        .into_decoder()?;
    let (width, height) = image::ImageDecoder::dimensions(&decoder);
    ensure!(
        u64::from(width) * u64::from(height) <= MAX_IMAGE_PIXELS as u64,
        "图片尺寸过大"
    );
    dynamic_thumbnail(image::DynamicImage::from_decoder(decoder)?, limit)
}

fn file_thumbnail(path: &Path, limit: [usize; 2]) -> Result<Thumbnail> {
    let is_png = path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("png"));
    let (width, height) = image::ImageReader::open(path)?
        .with_guessed_format()?
        .into_dimensions()?;
    if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS as u64 {
        bail!("图片尺寸过大");
    }
    if is_png {
        let file = File::open(path).with_context(|| format!("无法打开图片 {}", path.display()))?;
        if let Ok(image) = thumbnail(BufReader::with_capacity(16 * 1024, file), limit) {
            return Ok(image);
        }
        // 交错 PNG 不能逐行采样，退回完整解码。
    }
    dynamic_thumbnail(image::open(path)?, limit)
}

fn dynamic_thumbnail(
    image: image::DynamicImage,
    [max_width, max_height]: [usize; 2],
) -> Result<Thumbnail> {
    // image::thumbnail 会按比例放大，这里先收窄到原图尺寸以保持小图不放大。
    let max_width = max_width.min(image.width() as usize) as u32;
    let max_height = max_height.min(image.height() as usize) as u32;
    let image = image.thumbnail(max_width, max_height).to_rgba8();
    let (width, height) = image.dimensions();
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for pixel in image.pixels() {
        let [r, g, b, alpha] = pixel.0;
        let alpha = u32::from(alpha);
        let on_white =
            |channel: u8| ((u32::from(channel) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
        pixels.extend_from_slice(&[on_white(b), on_white(g), on_white(r), alpha as u8]);
    }
    Ok(Thumbnail {
        width: width as i32,
        height: height as i32,
        pixels,
    })
}

fn thumbnail(input: impl BufRead + Seek, [max_width, max_height]: [usize; 2]) -> Result<Thumbnail> {
    let mut decoder = png::Decoder::new(input);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    let source = reader.info();
    let (width, height) = (source.width as usize, source.height as usize);
    ensure!(
        width.saturating_mul(height) <= MAX_IMAGE_PIXELS,
        "图片尺寸过大"
    );
    ensure!(!source.interlaced, "本地预览只读取非交错 PNG");
    let (mut out_width, mut out_height) = (width, height);
    if out_width > max_width {
        out_height = (height * max_width / width).max(1);
        out_width = max_width;
    }
    if out_height > max_height {
        out_width = (out_width * max_height / out_height).max(1);
        out_height = max_height;
    }
    let channels = reader.output_color_type().0.samples();
    let mut pixels = Vec::with_capacity(out_width * out_height * 4);
    let mut y = 0;
    // 逐行解码并采样，只保留小图，而不是分配一份全尺寸 RGBA。
    for source_y in 0..height {
        let row = reader.next_row()?.context("PNG 提前结束")?;
        if source_y != (2 * y + 1) * height / (2 * out_height) {
            continue;
        }
        for x in 0..out_width {
            let offset = ((2 * x + 1) * width / (2 * out_width)) * channels;
            let source = &row.data()[offset..offset + channels];
            let pixel = match source {
                [gray] => [*gray, *gray, *gray, 255],
                [gray, alpha] => [*gray, *gray, *gray, *alpha],
                [r, g, b] => [*r, *g, *b, 255],
                [r, g, b, a] => [*r, *g, *b, *a],
                _ => unreachable!("PNG 输出的通道数受格式约束"),
            };
            let [r, g, b, alpha] = pixel.map(u16::from);
            let on_white = |c| ((c * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
            pixels.extend_from_slice(&[on_white(b), on_white(g), on_white(r), alpha as u8]);
        }
        y += 1;
        if y == out_height {
            break;
        }
    }
    Ok(Thumbnail {
        width: out_width as i32,
        height: out_height as i32,
        pixels,
    })
}

#[cfg(test)]
#[test]
fn jpeg_history_preserves_original_and_previews_without_png_conversion() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(&dir.path().join("jpeg.db"))?;
    let mut data = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut data)
        .encode_image(&image::RgbImage::new(360, 480))?;
    store.record_image(data.clone())?;
    let id = store.entries("")?[0].id;
    assert_eq!(
        store.content(id)?,
        syncclipboard::client::clipboard::ClipboardWrite::ImagePng(data)
    );
    let preview = stored_thumbnail(BufReader::new(store.payload(id)?), [90, 120])?;
    assert_eq!((preview.width, preview.height), (90, 120));
    Ok(())
}

#[cfg(test)]
#[test]
fn hover_uses_original_resolution_independent_of_row_thumbnail() -> Result<()> {
    use std::time::{Duration, Instant};
    use syncclipboard::client::clipboard::ClipboardSnapshot;

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("history.db");
    let (width, height) = (1177, 197);
    let mut store = Store::open(&path)?;
    store.record(ClipboardSnapshot::Image {
        width,
        height,
        rgba: [0, 80, 220, 255].repeat(width * height),
    })?;
    let id = store.entries("")?[0].id;
    let mut previews = Thumbnails::new(path);
    previews.request_detail(Some((id, [1920, 1080])));
    let deadline = Instant::now() + Duration::from_secs(3);
    while (previews.detail().is_none() || previews.get(id).is_none()) && Instant::now() < deadline {
        previews.refresh(vec![id])?;
        thread::sleep(Duration::from_millis(10));
    }
    let preview = previews
        .detail()
        .and_then(|image| image.as_ref().ok())
        .context("没有生成详细预览")?;
    let row = previews
        .get(id)
        .and_then(|image| image.as_ref().ok())
        .context("没有生成行内缩略图")?;
    assert_eq!(
        (preview.width, preview.height),
        (width as i32, height as i32)
    );
    assert_eq!(row.width, SIZE[0] as i32);
    previews.request_detail(None);
    assert!(previews.detail().is_none());
    assert!(previews.get(id).is_some());
    Ok(())
}

#[cfg(test)]
#[test]
fn previews_image_files_from_disk_by_path() -> Result<()> {
    use image::ImageEncoder;
    use std::time::{Duration, Instant};
    use syncclipboard::client::clipboard::ClipboardSnapshot;

    let dir = tempfile::tempdir()?;
    let image_path = dir.path().join("screenshot.png");
    let mut data = Vec::new();
    let pixels = [255, 0, 0, 255]
        .into_iter()
        .cycle()
        .take(4 * 4 * 4)
        .collect::<Vec<_>>();
    image::codecs::png::PngEncoder::new(&mut data).write_image(
        &pixels,
        4,
        4,
        image::ExtendedColorType::Rgba8,
    )?;
    std::fs::write(&image_path, &data)?;

    let database = dir.path().join("history.db");
    let mut store = Store::open(&database)?;
    store.record(ClipboardSnapshot::Files(vec![image_path]))?;
    let entry = store.entries("")?.remove(0);
    assert!(entry.image_file);
    drop(store);

    let mut previews = Thumbnails::new(database);
    let deadline = Instant::now() + Duration::from_secs(3);
    while previews.get(entry.id).is_none() && Instant::now() < deadline {
        previews.refresh(vec![entry.id])?;
        thread::sleep(Duration::from_millis(10));
    }
    let image = previews
        .get(entry.id)
        .and_then(|image| image.as_ref().ok())
        .context("没有生成图片文件缩略图")?;
    assert_eq!((image.width, image.height), (4, 4));
    Ok(())
}

#[cfg(test)]
#[test]
fn thumbnail_preserves_shape_order_and_blends_alpha_for_gdi() -> Result<()> {
    use image::ImageEncoder;
    let mut data = Vec::new();
    let pixels = [
        255, 0, 0, 255, 255, 0, 0, 128, 0, 0, 255, 255, 0, 0, 255, 64,
    ];
    image::codecs::png::PngEncoder::new(&mut data).write_image(
        &pixels.into_iter().cycle().take(32).collect::<Vec<_>>(),
        4,
        2,
        image::ExtendedColorType::Rgba8,
    )?;
    let image = thumbnail(std::io::Cursor::new(data), [2, 4])?;
    assert_eq!((image.width, image.height), (2, 1));
    assert_eq!(image.pixels, [127, 127, 255, 128, 255, 191, 191, 64]);
    Ok(())
}

#[cfg(test)]
#[test]
fn small_jpeg_preview_is_not_enlarged() -> Result<()> {
    let mut data = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut data).encode_image(&image::RgbImage::new(40, 20))?;
    let preview = stored_thumbnail(BufReader::new(std::io::Cursor::new(data)), [400, 400])?;
    assert_eq!((preview.width, preview.height), (40, 20));
    Ok(())
}
