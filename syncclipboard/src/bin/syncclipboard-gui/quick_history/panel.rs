use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use eframe::egui::{self, Event, ImeEvent, Key, Modifiers, ViewportCommand};
use syncclipboard::client::clipboard::{
    ClipboardWrite, create_clipboard, write_local_history_replay,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
    SetForegroundWindow,
};

use super::store::{Entry, Kind, Store};
use super::thumbnails::Thumbnails;
use crate::theme::install_fonts;

const ROW_HEIGHT: f32 = 45.0;

pub fn run_panel(root: &Path, window: isize) -> Result<()> {
    let target = PasteTarget::new(HWND(window as *mut _))?;
    let database = super::db_path(root);
    let store = Store::open(&database)?;
    eframe::run_native(
        "SyncClipboard 本地历史",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title("本地剪贴板历史")
                .with_inner_size([370.0, 400.0])
                .with_min_inner_size([310.0, 290.0])
                .with_decorations(false)
                .with_taskbar(false)
                .with_active(true)
                .with_always_on_top(),
            centered: true,
            persist_window: false,
            ..Default::default()
        },
        Box::new(move |cc| {
            install_fonts(&cc.egui_ctx);
            cc.egui_ctx.set_theme(egui::Theme::Light);
            let mut visuals = egui::Visuals::light();
            visuals.selection.bg_fill = egui::Color32::from_rgb(219, 232, 249);
            visuals.selection.stroke.color = egui::Color32::from_rgb(30, 71, 119);
            cc.egui_ctx.set_visuals(visuals);
            cc.egui_ctx.send_viewport_cmd(ViewportCommand::Focus);
            Ok(Box::new(Panel {
                store,
                target,
                entries: Vec::new(),
                selected: None,
                query: String::new(),
                version: None,
                thumbnails: Thumbnails::new(database),
                details: None,
                scroll_offset: 0.0,
                paste: None,
                error: None,
                focus_search: true,
                scroll_selected: false,
                was_focused: false,
                composing: false,
            }))
        }),
    )
    .map_err(|error| anyhow::anyhow!("无法显示本地剪贴板面板：{error}"))
}

struct Panel {
    store: Store,
    target: PasteTarget,
    entries: Vec<Entry>,
    selected: Option<usize>,
    query: String,
    version: Option<i64>,
    thumbnails: Thumbnails,
    details: Option<(i64, Result<String, String>)>,
    scroll_offset: f32,
    paste: Option<(ClipboardWrite, Instant)>,
    error: Option<String>,
    focus_search: bool,
    scroll_selected: bool,
    was_focused: bool,
    composing: bool,
}

impl Panel {
    fn reload(&mut self, preserve_selection: bool) -> Result<()> {
        let selected = preserve_selection.then(|| self.selected_id()).flatten();
        let version = self.store.version()?;
        self.entries = self.store.entries(&self.query)?;
        self.version = Some(version);
        self.selected = selected
            .and_then(|id| self.entries.iter().position(|entry| entry.id == id))
            .or_else(|| (!self.entries.is_empty()).then_some(0));
        self.scroll_selected = true;
        Ok(())
    }

    fn selected_id(&self) -> Option<i64> {
        self.entries.get(self.selected?).map(|entry| entry.id)
    }

    fn hover_text(&mut self, id: i64, kind: Kind) -> &str {
        if self
            .details
            .as_ref()
            .is_none_or(|(cached, _)| *cached != id)
        {
            self.details = Some((
                id,
                self.store
                    .text_preview(id, kind)
                    .map_err(|error| format!("无法预览：{error:#}")),
            ));
        }
        match &self.details.as_ref().expect("预览已加载").1 {
            Ok(text) | Err(text) => text,
        }
    }

    fn start_paste(&mut self) -> Result<()> {
        let Some(id) = self.selected_id() else {
            return Ok(());
        };
        let content = self.store.content(id)?;
        if let ClipboardWrite::Files(paths) = &content {
            ensure!(
                paths.iter().all(|path| path.exists()),
                "剪贴板中的一个或多个文件已不存在"
            );
        }
        self.target.activate()?;
        self.paste = Some((content, Instant::now() + Duration::from_millis(600)));
        Ok(())
    }

    fn finish_paste(&mut self, ctx: &egui::Context) -> Result<()> {
        let Some((_, deadline)) = self.paste.as_ref() else {
            return Ok(());
        };
        if self.target.is_active() && !modifiers_held() {
            let (content, _) = self.paste.take().expect("粘贴已进入执行阶段");
            let clipboard = create_clipboard();
            write_local_history_replay(&content).context("无法把条目写入剪贴板")?;
            let sequence = clipboard.sequence();
            ensure!(
                clipboard.is_local_history_replay()?,
                "剪贴板已被其他程序更新，未发送粘贴"
            );
            ensure!(
                self.target.is_active() && !modifiers_held() && clipboard.sequence() == sequence,
                "焦点、修饰键或剪贴板已变化，未发送粘贴"
            );
            send_paste()?;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        } else if Instant::now() >= *deadline {
            self.paste = None;
            bail!("未能恢复原窗口焦点，或修饰键仍按住，未执行粘贴");
        } else {
            ctx.request_repaint_after(Duration::from_millis(20));
        }
        Ok(())
    }
}

impl eframe::App for Panel {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.paste.is_some() {
            if let Err(error) = self.finish_paste(ctx) {
                self.error = Some(format!("{error:#}"));
                ctx.send_viewport_cmd(ViewportCommand::Focus);
            }
            return;
        }
        let focused = ctx.input(|input| input.focused);
        if focused {
            self.was_focused = true;
        } else if self.was_focused && self.error.is_none() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        let updated = self.store.version().and_then(|version| {
            if self.version != Some(version) {
                self.reload(true)?;
            }
            Ok(())
        });
        if let Err(error) = updated {
            self.error = Some(format!("无法读取本地历史：{error:#}"));
            self.selected = None;
            self.entries.clear();
            self.version = None;
        }
        ctx.request_repaint_after(Duration::from_millis(220));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let (escape, up, down, enter) = ui.input_mut(|input| {
            let mut ime = self.composing;
            for event in &input.events {
                match event {
                    Event::Ime(ImeEvent::Preedit { text, .. }) => {
                        ime = true;
                        self.composing = !text.is_empty();
                    }
                    Event::Ime(ImeEvent::Commit(_)) => {
                        ime = true;
                        self.composing = false;
                    }
                    _ => (),
                }
            }
            let mut pressed = |key| {
                if ime {
                    0
                } else {
                    input.count_and_consume_key(Modifiers::NONE, key)
                }
            };
            (
                pressed(Key::Escape) != 0,
                pressed(Key::ArrowUp),
                pressed(Key::ArrowDown),
                pressed(Key::Enter) != 0,
            )
        });
        if escape && self.paste.is_none() {
            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        let ctx = ui.ctx().clone();
        let mut paste = enter;

        egui::Panel::top("quick-header")
            .exact_size(26.0)
            .frame(egui::Frame::new().fill(egui::Color32::from_gray(233)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let title_width = (ui.available_width() - 33.0).max(0.0);
                    let (rect, drag) =
                        ui.allocate_exact_size(egui::vec2(title_width, 26.0), egui::Sense::drag());
                    ui.painter().text(
                        rect.left_center() + egui::vec2(9.0, 0.0),
                        egui::Align2::LEFT_CENTER,
                        "本地剪贴板",
                        egui::FontId::proportional(13.0),
                        egui::Color32::from_gray(61),
                    );
                    if drag.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                    if ui
                        .add_sized([25.0, 24.0], egui::Button::new("×").frame(false))
                        .on_hover_text("关闭面板")
                        .clicked()
                    {
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    }
                });
            });

        egui::Panel::bottom("quick-footer")
            .frame(
                egui::Frame::new()
                    .fill(egui::Color32::from_gray(238))
                    .inner_margin(7),
            )
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - 52.0).max(48.0);
                    let search = ui.add(
                        egui::TextEdit::singleline(&mut self.query)
                            .hint_text("搜索文本或文件名…")
                            .desired_width(width),
                    );
                    if self.focus_search {
                        search.request_focus();
                        self.focus_search = false;
                    }
                    if search.changed() {
                        self.error = self
                            .reload(false)
                            .err()
                            .map(|error| format!("无法搜索：{error:#}"));
                        if self.error.is_some() {
                            self.selected = None;
                            self.entries.clear();
                            self.version = None;
                        }
                    }
                    paste |= ui
                        .add_enabled(
                            self.selected.is_some() && self.paste.is_none(),
                            egui::Button::new("粘贴"),
                        )
                        .clicked();
                });
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                } else {
                    ui.horizontal(|ui| {
                        ui.weak("仅本机");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.weak("↑↓ 选择    Enter 粘贴    Esc 关闭");
                        });
                    });
                }
            });

        if (up != 0 || down != 0)
            && let Some(index) = self.selected
        {
            self.selected = Some(
                index
                    .saturating_add(down)
                    .saturating_sub(up)
                    .min(self.entries.len() - 1),
            );
            self.scroll_selected = true;
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(egui::Color32::from_gray(250)))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut list = egui::ScrollArea::vertical().auto_shrink([false, false]);
                if std::mem::take(&mut self.scroll_selected)
                    && let Some(selected) = self.selected
                {
                    let top = selected as f32 * ROW_HEIGHT;
                    let bottom = top + ROW_HEIGHT;
                    let height = ui.available_height();
                    let offset = self.scroll_offset.max(bottom - height).min(top);
                    list = list.vertical_scroll_offset(offset.max(0.0));
                }
                if self.entries.is_empty() {
                    ui.add_space(18.0);
                    ui.vertical_centered(|ui| {
                        ui.weak(if self.query.trim().is_empty() {
                            "复制文本、图片或文件后会显示在这里"
                        } else {
                            "没有匹配的条目"
                        })
                    });
                }
                let result = list.show_rows(ui, ROW_HEIGHT, self.entries.len(), |ui, range| {
                    let visible = self.entries[range.clone()]
                        .iter()
                        .filter(|entry| entry.kind == Kind::Image)
                        .map(|entry| entry.id)
                        .collect();
                    if let Err(error) = self.thumbnails.show_rows(visible, &ctx) {
                        self.error = Some(format!("无法加载图片预览：{error:#}"));
                    }
                    for index in range {
                        let entry = &self.entries[index];
                        let id = entry.id;
                        let kind = entry.kind;
                        let image = self.thumbnails.get(id);
                        let response = history_row(
                            ui,
                            index,
                            entry,
                            self.selected == Some(index),
                            image.and_then(|result| result.as_ref().ok()),
                        );
                        if response.clicked() || response.double_clicked() {
                            self.selected = Some(index);
                            self.focus_search = !response.double_clicked();
                            paste |= response.double_clicked();
                        }
                        response.on_hover_ui(|ui| {
                            ui.set_max_width(300.0);
                            ui.weak(format!("{} · 第 {} 条", kind.label(), index + 1));
                            if kind == Kind::Image {
                                match self.thumbnails.get(id) {
                                    Some(Ok(texture)) => {
                                        ui.add(egui::Image::from_texture(texture));
                                    }
                                    Some(Err(error)) => {
                                        ui.label(error);
                                    }
                                    None => {
                                        ui.weak("正在读取预览…");
                                    }
                                }
                            } else {
                                ui.label(self.hover_text(id, kind));
                            }
                        });
                    }
                });
                self.scroll_offset = result.state.clamped_offset().y;
            });

        if paste && self.paste.is_none() {
            self.error = self.start_paste().err().map(|error| format!("{error:#}"));
            ctx.request_repaint();
        }
    }
}

fn history_row(
    ui: &mut egui::Ui,
    index: usize,
    entry: &Entry,
    selected: bool,
    image: Option<&egui::TextureHandle>,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), ROW_HEIGHT),
        egui::Sense::click(),
    );
    let painter = ui.painter().with_clip_rect(rect);
    let background = if selected {
        ui.visuals().selection.bg_fill
    } else if response.hovered() {
        egui::Color32::from_rgb(233, 239, 248)
    } else if index.is_multiple_of(2) {
        egui::Color32::WHITE
    } else {
        egui::Color32::from_gray(245)
    };
    painter.rect_filled(rect, 0.0, background);
    let gutter = rect.left() + 23.0;
    painter.line_segment(
        [
            egui::pos2(gutter, rect.top()),
            egui::pos2(gutter, rect.bottom()),
        ],
        egui::Stroke::new(0.5, egui::Color32::from_gray(218)),
    );
    painter.text(
        egui::pos2(rect.left() + 11.5, rect.center().y),
        egui::Align2::CENTER_CENTER,
        index + 1,
        egui::FontId::monospace(10.5),
        egui::Color32::from_gray(108),
    );
    let mut left = gutter + 9.0;
    if let Some(texture) = image {
        let size = texture.resolution_vec2();
        let scale = (55.0 / size.x).min(36.0 / size.y);
        let image_rect =
            egui::Rect::from_center_size(egui::pos2(left + 27.5, rect.center().y), size * scale);
        painter.image(
            texture.id(),
            image_rect,
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        left += 63.0;
    }
    let label = match entry.kind {
        Kind::Text if entry.summary.is_empty() => "（空白文本）".to_owned(),
        Kind::Text => entry.summary.clone(),
        _ => format!("{}  {}", entry.kind.label(), entry.summary),
    };
    response
        .widget_info(|| egui::WidgetInfo::selected(egui::Role::ListItem, true, selected, &label));
    let mut job = egui::text::LayoutJob::simple(
        label,
        egui::FontId::proportional(14.0),
        egui::Color32::from_gray(26),
        (rect.right() - left - 9.0).max(0.0),
    );
    job.wrap.max_rows = 2;
    let text = painter.layout_job(job);
    painter.galley(
        egui::pos2(left, rect.center().y - text.size().y * 0.5),
        text,
        egui::Color32::from_gray(26),
    );
    response
}

struct PasteTarget {
    window: HWND,
    thread: u32,
    focus: Option<HWND>,
}

impl PasteTarget {
    fn new(window: HWND) -> Result<Self> {
        let thread = unsafe { GetWindowThreadProcessId(window, None) };
        ensure!(thread != 0, "打开面板前的窗口已关闭");
        let focus = focused_control(thread);
        Ok(Self {
            window,
            thread,
            focus,
        })
    }

    fn activate(&self) -> Result<()> {
        let thread = unsafe { GetWindowThreadProcessId(self.window, None) };
        ensure!(thread == self.thread, "原窗口已关闭，未执行粘贴");
        // 跨线程激活可能异步完成，只有实际恢复焦点后才写入剪贴板。
        let _ = unsafe { SetForegroundWindow(self.window) };
        Ok(())
    }

    fn is_active(&self) -> bool {
        (unsafe { GetForegroundWindow() }) == self.window
            && (unsafe { GetWindowThreadProcessId(self.window, None) }) == self.thread
            && self
                .focus
                .is_none_or(|hwnd| focused_control(self.thread) == Some(hwnd))
    }
}

fn focused_control(thread: u32) -> Option<HWND> {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetGUIThreadInfo(thread, &mut info) }.ok()?;
    (!info.hwndFocus.is_invalid()).then_some(info.hwndFocus)
}

fn modifiers_held() -> bool {
    [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
        .into_iter()
        .any(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0)
}

fn send_paste() -> Result<()> {
    let key = |vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let v = VIRTUAL_KEY(b'V' as u16);
    let events = [
        key(VK_CONTROL, Default::default()),
        key(v, Default::default()),
        key(v, KEYEVENTF_KEYUP),
        key(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    let sent = unsafe { SendInput(&events, size_of::<INPUT>() as i32) };
    if sent != events.len() as u32 {
        if sent != 0 {
            unsafe { SendInput(&events[2..], size_of::<INPUT>() as i32) };
        }
        bail!("Windows 未接受自动粘贴（目标可能以管理员权限运行）；条目已放入剪贴板");
    }
    Ok(())
}
