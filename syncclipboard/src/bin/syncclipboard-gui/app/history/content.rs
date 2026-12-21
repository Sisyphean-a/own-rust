use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, mpsc};

use anyhow::{Context, Result, ensure};
use eframe::egui;
use syncclipboard::client::clipboard::{Clipboard, ClipboardWrite, create_clipboard};
use syncclipboard::client::history::LocalRecord;
use syncclipboard::core::model::ProfileType;
use syncclipboard::core::profile::Profile;

use super::super::super::theme::{DANGER, MUTED, SUCCESS, primary};

// 只读当前页可见的本机图片；一次解码一张，翻页时释放不再使用的纹理。
pub(super) struct Content {
    images: HashMap<String, Result<egui::TextureHandle>>,
    loading: Option<(String, Task<egui::TextureHandle>)>,
    clipboard: Arc<dyn Clipboard>,
    copying: Option<(i64, Task<()>)>,
    copied: Option<(i64, Result<()>)>,
}

type Task<T> = mpsc::Receiver<Result<T>>;

impl Default for Content {
    fn default() -> Self {
        Self {
            images: HashMap::new(),
            loading: None,
            clipboard: create_clipboard(),
            copying: None,
            copied: None,
        }
    }
}

impl Content {
    pub(super) fn refresh(&mut self, records: &[LocalRecord]) {
        self.images.retain(|hash, result| {
            result.is_ok() && records.iter().any(|r| r.hash == *hash && !r.is_deleted)
        });
        self.copied = None;
    }

    pub(super) fn poll(&mut self) {
        if let Some((hash, task)) = &self.loading
            && let Some(result) = poll(task)
        {
            self.images.insert(hash.clone(), result);
            self.loading = None;
        }
        if let Some((id, task)) = &self.copying
            && let Some(result) = poll(task)
        {
            self.copied = Some((*id, result));
            self.copying = None;
        }
    }

    pub(super) fn image(
        &mut self,
        ui: &mut egui::Ui,
        record: &LocalRecord,
        dir: &Path,
        detail: bool,
    ) {
        let size = if detail {
            egui::vec2(ui.available_width(), 176.0)
        } else {
            egui::vec2(64.0, 44.0)
        };
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let message = match self.images.get(&record.hash) {
            Some(Ok(texture)) => {
                let image = egui::Image::new(texture).fit_to_exact_size(size);
                let original = texture.resolution_vec2();
                let scale = (size.x / original.x).min(size.y / original.y).min(1.0);
                image.paint_at(
                    ui,
                    egui::Rect::from_center_size(rect.center(), original * scale),
                );
                return;
            }
            Some(Err(error)) => {
                response.on_hover_text(format!("{error:#}"));
                if detail {
                    "无法预览本机图片"
                } else {
                    "无预览"
                }
            }
            None if !has_source(record) => {
                if detail {
                    "本机暂无原图"
                } else {
                    "图片"
                }
            }
            None => {
                if self.loading.is_none() {
                    let profile = record.to_profile(dir);
                    let ctx = ui.ctx().clone();
                    self.loading = Some((
                        record.hash.clone(),
                        spawn(ui.ctx(), move || {
                            let Profile::Image(image) = profile? else {
                                anyhow::bail!("不是图片记录")
                            };
                            let path = image.path.context("本机暂无原图")?;
                            let reader = image::ImageReader::open(path)?.with_guessed_format()?;
                            let decoder = reader.into_decoder()?;
                            let (width, height) = image::ImageDecoder::dimensions(&decoder);
                            ensure!(
                                u64::from(width) * u64::from(height) <= 16_777_216,
                                "图片超过本地预览尺寸限制"
                            );
                            let rgba = image::DynamicImage::from_decoder(decoder)?
                                .thumbnail(720, 360)
                                .into_rgba8();
                            let size = [rgba.width() as usize, rgba.height() as usize];
                            let pixels = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
                            Ok(ctx.load_texture(
                                "history_preview",
                                pixels,
                                egui::TextureOptions::LINEAR,
                            ))
                        }),
                    ));
                }
                "加载中…"
            }
        };
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            message,
            egui::TextStyle::Body.resolve(ui.style()),
            MUTED,
        );
    }

    pub(super) fn copy_button(
        &mut self,
        ui: &mut egui::Ui,
        record: &LocalRecord,
        dir: &Path,
        detail: bool,
    ) {
        if record.is_deleted {
            return;
        }
        let available = has_source(record);
        let result = self.copied.as_ref().filter(|(id, _)| *id == record.id);
        let label = if !available {
            "无原件"
        } else if self
            .copying
            .as_ref()
            .is_some_and(|(id, _)| *id == record.id)
        {
            "复制中…"
        } else if let Some((_, Ok(()))) = result {
            "已复制"
        } else if result.is_some() {
            "重试复制"
        } else {
            "复制"
        };
        let button = if detail {
            primary(label)
        } else {
            egui::Button::new(label)
        };
        let response = ui
            .add_enabled(available && self.copying.is_none(), button)
            .on_hover_text("复制原内容到系统剪贴板，按当前设置自动同步")
            .on_disabled_hover_text(if available {
                "正在复制，请稍候"
            } else {
                "本机没有原内容，无法复制"
            });
        if let Some((_, result)) = result {
            match result {
                Err(error) if detail => {
                    ui.colored_label(DANGER, format!("复制失败：{error:#}"));
                }
                Err(error) => {
                    response
                        .clone()
                        .on_hover_text(format!("复制失败：{error:#}"));
                }
                Ok(()) if detail => {
                    ui.colored_label(SUCCESS, "可直接粘贴");
                }
                _ => {}
            }
        } else if detail && !available {
            ui.colored_label(MUTED, "本机没有原件，暂时无法复制。");
        }
        if response.clicked() {
            let profile = record.to_profile(dir);
            let clipboard = self.clipboard.clone();
            self.copied = None;
            self.copying = Some((
                record.id,
                spawn(ui.ctx(), move || {
                    let content = tokio::runtime::Builder::new_current_thread()
                        .build()?
                        .block_on(original_content(profile?))?;
                    clipboard.write(&content)
                }),
            ));
        }
    }
}

async fn original_content(mut profile: Profile) -> Result<ClipboardWrite> {
    ensure!(
        profile.is_local_data_valid(false).await?,
        "本机内容已变更或缺失，请检查原文件"
    );
    ClipboardWrite::from_profile(&mut profile).await
}

fn has_source(record: &LocalRecord) -> bool {
    match record.profile_type {
        ProfileType::Group => !record.file_paths.is_empty(),
        ProfileType::Text if record.size <= record.text.encode_utf16().count() as i64 => true,
        ProfileType::Text | ProfileType::Image | ProfileType::File => {
            !record.file_paths.is_empty() || record.transfer_data_file.is_some()
        }
        _ => false,
    }
}

fn spawn<T: Send + 'static>(
    ctx: &egui::Context,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Task<T> {
    let (tx, rx) = mpsc::channel();
    let repaint = ctx.clone();
    let sender = tx.clone();
    if let Err(error) = std::thread::Builder::new().spawn(move || {
        let _ = sender.send(work());
        repaint.request_repaint();
    }) {
        let _ = tx.send(Err(error.into()));
        ctx.request_repaint();
    }
    rx
}

fn poll<T>(task: &Task<T>) -> Option<Result<T>> {
    match task.try_recv() {
        Ok(result) => Some(result),
        Err(mpsc::TryRecvError::Empty) => None,
        Err(mpsc::TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!("后台任务异常结束"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn copies_full_text_or_reports_missing_original() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let text = "剪贴板原文".repeat(syncclipboard::core::profile::TEXT_TRANSFER_THRESHOLD);
        let info = Profile::from_text(&text).persist(dir.path()).await?;
        assert_ne!(info.text, text);
        let base = dir.path().to_owned();
        let load = || Profile::from_persistent(&info, &base);
        assert_eq!(original_content(load()?).await?, ClipboardWrite::Text(text));
        dir.close()?;
        assert!(original_content(load()?).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn copies_image_bytes_and_rejects_replaced_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("screenshot.png");
        image::RgbaImage::new(2, 2).save(&path)?;
        let profile = Profile::from_local_file(path.clone(), ProfileType::Image).await?;
        assert_eq!(
            original_content(profile.clone()).await?,
            ClipboardWrite::ImagePng(std::fs::read(&path)?)
        );
        std::fs::write(&path, b"changed")?;
        assert!(original_content(profile).await.is_err());
        Ok(())
    }
}
