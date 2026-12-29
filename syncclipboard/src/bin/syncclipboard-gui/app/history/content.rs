use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result, ensure};
use gpui::{
    AnyElement, ClickEvent, Context, Div, RenderImage, SharedString, Window, div, img, prelude::*,
    px, rgb,
};
use gpui_component::{
    Disableable as _, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    tooltip::Tooltip,
};
use syncclipboard::client::clipboard::{Clipboard, ClipboardWrite, create_clipboard};
use syncclipboard::client::history::LocalRecord;
use syncclipboard::core::model::ProfileType;
use syncclipboard::core::profile::Profile;

use super::super::super::theme::colors;
use super::super::GuiApp;

// 只读当前页可见的本机图片；一次解码一张，翻页时释放不再使用的缓冲。
pub(super) struct Content {
    images: HashMap<String, Result<Arc<RenderImage>>>,
    loading: Option<String>,
    clipboard: Arc<dyn Clipboard>,
    copying: Option<i64>,
    copied: Option<(i64, Result<()>)>,
}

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

    pub(super) fn thumbnail(
        &mut self,
        record: &LocalRecord,
        dir: &Path,
        window: &mut Window,
        cx: &mut Context<GuiApp>,
    ) -> AnyElement {
        let container = div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .overflow_hidden()
            .bg(rgb(colors().canvas))
            .border_1()
            .border_color(rgb(colors().line));
        let existing = self.images.get(&record.hash).map(|result| match result {
            Ok(image) => Ok(image.clone()),
            Err(error) => Err(format!("{error:#}")),
        });
        if let Some(existing) = existing {
            return match existing {
                Ok(image) => {
                    let tile = container.child(
                        img(image.clone())
                            .size_full()
                            .object_fit(gpui::ObjectFit::Contain),
                    );
                    let record = record.clone();
                    let dir = dir.to_path_buf();
                    tile.id(("image-preview", record.id as u64))
                        .tooltip(move |window, cx| {
                            let profile = record.to_profile(&dir);
                            cx.new(|cx| ImagePreview::new(Some(image.clone()), profile, window, cx))
                                .into()
                        })
                        .into_any_element()
                }
                Err(message) => {
                    let tip = SharedString::from(message);
                    container
                        .id(SharedString::from(format!(
                            "history-image-error-{}",
                            record.id
                        )))
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .child(
                            div()
                                .px_2()
                                .text_center()
                                .text_xs()
                                .text_color(rgb(colors().muted))
                                .child("无预览"),
                        )
                        .into_any_element()
                }
            };
        }

        if !has_source(record) {
            return container
                .child(
                    div()
                        .px_2()
                        .text_center()
                        .text_xs()
                        .text_color(rgb(colors().muted))
                        .child("图片"),
                )
                .into_any_element();
        }

        if self.loading.is_none() {
            let hash = record.hash.clone();
            let profile = record.to_profile(dir);
            self.loading = Some(hash.clone());
            let task = cx.spawn_in(window, async move |view, cx| {
                let result = cx
                    .background_spawn(async move {
                        profile.and_then(|p| decode_preview(p, Some((720, 360))))
                    })
                    .await;
                let _ = view.update(cx, |app, cx| {
                    app.history.content.finish_image(hash, result);
                    cx.notify();
                });
            });
            task.detach();
        }

        container
            .child(
                div()
                    .px_2()
                    .text_center()
                    .text_xs()
                    .text_color(rgb(colors().muted))
                    .child("加载中…"),
            )
            .into_any_element()
    }

    fn finish_image(&mut self, hash: String, result: Result<Arc<RenderImage>>) {
        if self.loading.as_deref() == Some(hash.as_str()) {
            self.loading = None;
        }
        self.images.insert(hash, result);
    }

    pub(super) fn copy_button(
        &mut self,
        record: &LocalRecord,
        detail: bool,
        cx: &mut Context<GuiApp>,
    ) -> Div {
        if record.is_deleted {
            return h_flex();
        }
        let available = has_source(record);
        let result = self.copied.as_ref().filter(|(id, _)| *id == record.id);
        let copying_this = self.copying == Some(record.id);
        let label = if !available {
            "无原件"
        } else if copying_this {
            "复制中…"
        } else if matches!(result, Some((_, Ok(())))) {
            "已复制"
        } else if result.is_some() {
            "重试复制"
        } else {
            "复制"
        };
        let enabled = available && self.copying.is_none();
        let tooltip: SharedString = if !available {
            "本机没有原内容，无法复制".into()
        } else if self.copying.is_some() {
            "正在复制，请稍候".into()
        } else if let Some((_, Err(error))) = result {
            format!("复制失败：{error:#}").into()
        } else {
            "复制原内容到系统剪贴板，按当前设置自动同步".into()
        };

        let id = SharedString::from(format!("history-copy-{}", record.id));
        let mut button = Button::new(id)
            .label(label)
            .tooltip(tooltip)
            .disabled(!enabled);
        button = if detail {
            button.primary()
        } else {
            button.small().outline()
        };
        if available && !copying_this {
            if matches!(result, Some((_, Ok(())))) {
                button = button.icon(IconName::Check);
            } else {
                button = button.icon(IconName::Copy);
            }
        }

        let record_id = record.id;
        let button = button.on_click(cx.listener(
            move |app: &mut GuiApp, _: &ClickEvent, window, cx| {
                if let Some(record) = app.history.records.iter().find(|r| r.id == record_id) {
                    app.history
                        .content
                        .start_copy(record, &app.paths.history_dir, window, cx);
                }
            },
        ));

        let mut row = h_flex().flex_wrap().items_center().gap_2().child(button);
        if detail {
            if let Some((_, result)) = result {
                match result {
                    Err(error) => {
                        row = row.child(
                            div()
                                .text_xs()
                                .text_color(rgb(colors().danger))
                                .child(format!("复制失败：{error:#}")),
                        );
                    }
                    Ok(()) => {
                        row = row.child(
                            div()
                                .text_xs()
                                .text_color(rgb(colors().accent))
                                .child("可直接粘贴"),
                        );
                    }
                }
            } else if !available {
                row = row.child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors().muted))
                        .child("本机没有原件，暂时无法复制。"),
                );
            }
        }
        row
    }

    fn start_copy(
        &mut self,
        record: &LocalRecord,
        dir: &Path,
        window: &mut Window,
        cx: &mut Context<GuiApp>,
    ) {
        if !has_source(record) || self.copying.is_some() {
            return;
        }
        let id = record.id;
        let profile = record.to_profile(dir);
        let clipboard = self.clipboard.clone();
        self.copied = None;
        self.copying = Some(id);
        let task = cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    let content = tokio::runtime::Builder::new_current_thread()
                        .build()?
                        .block_on(original_content(profile?))?;
                    clipboard.write(&content)
                })
                .await;
            let _ = view.update(cx, |app, cx| {
                app.history.content.finish_copy(id, result);
                cx.notify();
            });
        });
        task.detach();
        cx.notify();
    }

    fn finish_copy(&mut self, id: i64, result: Result<()>) {
        self.copying = None;
        self.copied = Some((id, result));
    }
}

pub(super) fn detail_image(
    record: &LocalRecord,
    dir: &Path,
    window: &mut Window,
    cx: &mut Context<GuiApp>,
) -> AnyElement {
    if !has_source(record) {
        return div()
            .text_color(rgb(colors().muted))
            .child("本机暂无原图")
            .into_any_element();
    }
    window
        .use_keyed_state(("history-original", record.id as u64), cx, |window, cx| {
            ImagePreview::new(None, record.to_profile(dir), window, cx)
        })
        .into_any_element()
}

// 大图仅随当前详情或浮层存活，不进入整页缩略图缓存。
struct ImagePreview {
    image: Option<Arc<RenderImage>>,
    error: Option<String>,
    mode: ViewMode,
}

enum ViewMode {
    Hover,
    Fit,
    Actual(gpui::ScrollHandle),
}

impl ImagePreview {
    fn new(
        thumbnail: Option<Arc<RenderImage>>,
        profile: Result<Profile>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // 悬停按屏幕物理像素解码，详情保留原始像素，切换 1:1 不需重读文件。
        let bounds = thumbnail.as_ref().map(|_| {
            let scale = window.scale_factor();
            let viewport = window.viewport_size();
            (
                (f32::from(viewport.width) * scale) as u32,
                (f32::from(viewport.height) * scale) as u32,
            )
        });
        cx.spawn(async move |view, cx| {
            let result = cx
                .background_spawn(async move { decode_preview(profile?, bounds) })
                .await;
            let _ = view.update(cx, |preview, cx| {
                match result {
                    Ok(image) => {
                        preview.image = Some(image.clone());
                        cx.on_release(move |_, cx| cx.defer(move |cx| cx.drop_image(image, None)))
                            .detach();
                    }
                    Err(error) => preview.error = Some(format!("无法读取原图：{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        Self {
            mode: if thumbnail.is_some() {
                ViewMode::Hover
            } else {
                ViewMode::Fit
            },
            image: thumbnail,
            error: None,
        }
    }
}

impl gpui::Render for ImagePreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let Some(image) = self.image.clone() else {
            return if let Some(error) = &self.error {
                div().text_color(rgb(colors().danger)).child(error.clone())
            } else {
                div().text_color(rgb(colors().muted)).child("正在读取原图…")
            };
        };
        let size = image.size(0);
        if !matches!(self.mode, ViewMode::Hover) {
            let actual = matches!(self.mode, ViewMode::Actual(_));
            let mut frame = div()
                .w_full()
                .h((viewport.height - px(352.)).max(px(180.)))
                .rounded_md()
                .bg(rgb(colors().canvas))
                .border_1()
                .border_color(rgb(colors().line))
                .overflow_hidden();
            frame = if let ViewMode::Actual(scroll) = &self.mode {
                use gpui_component::scroll::ScrollableElement as _;
                // GPUI 布局用逻辑像素，1:1 必须按当前屏幕缩放换算。
                let scale = window.scale_factor();
                let width = px(size.width.0 as f32 / scale);
                let height = px(size.height.0 as f32 / scale);
                frame
                    .relative()
                    .child(
                        div()
                            .id("original-scroll")
                            .size_full()
                            .overflow_scroll()
                            .track_scroll(scroll)
                            .child(
                                h_flex()
                                    .size_full()
                                    .min_w(width)
                                    .min_h(height)
                                    .justify_center()
                                    .child(img(image).flex_shrink_0().w(width).h(height)),
                            ),
                    )
                    .scrollbar(scroll, gpui_component::scroll::ScrollbarAxis::Both)
            } else {
                frame.flex().items_center().justify_center().child(
                    img(image)
                        .size_full()
                        .min_w_0()
                        .min_h_0()
                        .object_fit(gpui::ObjectFit::Contain),
                )
            };
            return gpui_component::v_flex()
                .w_full()
                .gap_1()
                .child(
                    h_flex()
                        .justify_between()
                        .child(
                            div()
                                .text_color(rgb(colors().muted))
                                .text_sm()
                                .child(format!("{} × {} 像素", size.width.0, size.height.0)),
                        )
                        .child(
                            Button::new("image-zoom")
                                .small()
                                .outline()
                                .label(if actual {
                                    "适应窗口"
                                } else {
                                    "原始大小 (1:1)"
                                })
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.mode = if matches!(view.mode, ViewMode::Actual(_)) {
                                        ViewMode::Fit
                                    } else {
                                        ViewMode::Actual(gpui::ScrollHandle::new())
                                    };
                                    cx.notify();
                                })),
                        ),
                )
                .child(frame);
        }
        let width = size.width.0 as f32;
        let height = size.height.0 as f32;
        // 为缩略图留出空间；靠近窗口底部时由 GPUI 将浮层上移。
        let available = f32::from(viewport.width - window.mouse_position().x) - 88.;
        let ratio = (available.min(960.) / width)
            .min((f32::from(viewport.height) - 48.) / height)
            .clamp(0., 1.);
        div().pl(px(68.)).child(
            gpui_component::v_flex()
                .p_1()
                .rounded_lg()
                .shadow_lg()
                .border_1()
                .border_color(rgb(colors().line))
                .bg(rgb(colors().canvas))
                .child(
                    img(image)
                        .w(px(width * ratio))
                        .h(px(height * ratio))
                        .object_fit(gpui::ObjectFit::Contain),
                )
                .when_some(self.error.clone(), |d, message| {
                    d.child(
                        div()
                            .text_sm()
                            .text_color(rgb(colors().danger))
                            .child(message),
                    )
                }),
        )
    }
}

fn decode_preview(profile: Profile, bounds: Option<(u32, u32)>) -> Result<Arc<RenderImage>> {
    let Profile::Image(image) = profile else {
        anyhow::bail!("不是图片记录");
    };
    let path = image.path.context("本机暂无原图")?;
    let reader = image::ImageReader::open(path)?.with_guessed_format()?;
    let decoder = reader.into_decoder()?;
    let (width, height) = image::ImageDecoder::dimensions(&decoder);
    ensure!(
        u64::from(width) * u64::from(height) <= 16_777_216,
        "图片超过本地预览尺寸限制"
    );
    let decoded = image::DynamicImage::from_decoder(decoder)?;
    let mut rgba = if let Some((max_width, max_height)) = bounds
        && (width > max_width || height > max_height)
    {
        decoded.thumbnail(max_width, max_height)
    } else {
        decoded
    }
    .into_rgba8();
    // GPUI 的 RenderImage 使用 BGRA 像素布局。
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}

pub(super) async fn original_content(mut profile: Profile) -> Result<ClipboardWrite> {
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
