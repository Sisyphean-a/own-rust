use std::collections::HashMap;
use std::io::{BufRead, BufReader, Seek};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use anyhow::{Context, Result, anyhow, ensure};
use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};

use super::store::Store;

const SIZE: [usize; 2] = [256, 144];

pub(super) struct Thumbnails {
    path: PathBuf,
    visible: Vec<i64>,
    images: HashMap<i64, Result<TextureHandle, String>>,
    worker: Option<Worker>,
}

type Thumbnail = (i64, Result<ColorImage>);

struct Worker {
    requests: Sender<Vec<i64>>,
    results: Receiver<Thumbnail>,
}

impl Thumbnails {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            visible: Vec::new(),
            images: HashMap::new(),
            worker: None,
        }
    }

    pub fn get(&self, id: i64) -> Option<&Result<TextureHandle, String>> {
        self.images.get(&id)
    }

    pub fn show_rows(&mut self, visible: Vec<i64>, ctx: &egui::Context) -> Result<()> {
        if self.visible != visible {
            self.images.retain(|id, _| visible.contains(id));
            let pending: Vec<_> = visible
                .iter()
                .copied()
                .filter(|id| !self.images.contains_key(id))
                .collect();
            if self.worker.is_none() && !pending.is_empty() {
                self.worker = Some(Worker::start(self.path.clone(), ctx.clone())?);
            }
            if let Some(worker) = &self.worker {
                worker
                    .requests
                    .send(pending)
                    .context("图片预览线程已退出")?;
            }
            self.visible = visible;
        }
        if let Some(worker) = &self.worker {
            for (id, result) in worker.results.try_iter() {
                if self.visible.contains(&id) {
                    self.images.insert(
                        id,
                        result
                            .map(|image| {
                                ctx.load_texture("local-clip-thumb", image, TextureOptions::LINEAR)
                            })
                            .map_err(|error| format!("无法预览图片：{error:#}")),
                    );
                }
            }
        }
        Ok(())
    }
}

impl Worker {
    fn start(path: PathBuf, ctx: egui::Context) -> Result<Self> {
        let (requests, work) = mpsc::channel::<Vec<i64>>();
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
                    let Some(id) = pending.pop() else {
                        continue;
                    };
                    let image = match &store {
                        Ok(store) => store.payload(id).and_then(|blob| {
                            thumbnail(BufReader::with_capacity(16 * 1024, blob), SIZE)
                        }),
                        Err(error) => Err(anyhow!("无法打开本地预览库：{error:#}")),
                    };
                    if ready.send((id, image)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            })?;
        Ok(Self { requests, results })
    }
}

fn thumbnail(
    input: impl BufRead + Seek,
    [max_width, max_height]: [usize; 2],
) -> Result<ColorImage> {
    let mut decoder = png::Decoder::new(input);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    let source = reader.info();
    let (width, height) = (source.width as usize, source.height as usize);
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
    let mut rgba = Vec::with_capacity(out_width * out_height * 4);
    let mut y = 0;
    // 逐行解码并采样，只保留小图，而不是分配一份全尺寸 RGBA。
    for source_y in 0..height {
        let row = reader.next_row()?.context("PNG 提前结束")?;
        if source_y != (2 * y + 1) * height / (2 * out_height) {
            continue;
        }
        for x in 0..out_width {
            let offset = ((2 * x + 1) * width / (2 * out_width)) * channels;
            let pixels = &row.data()[offset..offset + channels];
            let pixel = match pixels {
                [gray] => [*gray, *gray, *gray, 255],
                [gray, alpha] => [*gray, *gray, *gray, *alpha],
                [r, g, b] => [*r, *g, *b, 255],
                [r, g, b, a] => [*r, *g, *b, *a],
                _ => unreachable!("PNG 输出的通道数受格式约束"),
            };
            rgba.extend_from_slice(&pixel);
        }
        y += 1;
        if y == out_height {
            break;
        }
    }
    Ok(ColorImage::from_rgba_unmultiplied(
        [out_width, out_height],
        &rgba,
    ))
}

#[cfg(test)]
#[test]
fn thumbnail_preserves_shape_order_and_alpha() -> Result<()> {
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
    assert_eq!(image.resolution(), [2, 1]);
    assert_eq!(
        image.pixels(),
        [
            egui::Color32::from_rgba_unmultiplied(255, 0, 0, 128),
            egui::Color32::from_rgba_unmultiplied(0, 0, 255, 64)
        ]
    );
    Ok(())
}
