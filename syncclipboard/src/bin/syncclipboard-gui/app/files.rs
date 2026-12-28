mod editor;
use super::desktop::DesktopSession;
use crate::theme::{MUTED, SUCCESS, WARNING, primary, quiet_button, section, subheading};
use editor::Editor;
use std::path::{Path, PathBuf};

fn pick() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("选择要同步的文件夹")
        .pick_folder()
}
fn display(path: &Path) -> String {
    let name = path.to_string_lossy();
    name.strip_prefix(r"\\?\").unwrap_or(&name).to_string()
}
fn size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.)
    } else {
        format!("{:.1} MiB", bytes as f64 / 1048576.)
    }
}
use eframe::egui;
use syncclipboard::client::{
    desktop::DesktopAction,
    file_sync::{Action, Conflict, Offer, Task},
};

#[derive(Default)]
pub(super) struct Page {
    editor: Option<Editor>,
    leave: Option<String>,
    error: String,
    dismissed: Vec<Conflict>,
    selected: Option<Conflict>,
    restore: Option<(syncclipboard::core::file_sync::Head, i64)>,
    scope: String,
}
fn send(desktop: &mut DesktopSession, action: Action) {
    desktop.action(DesktopAction::Files(
        desktop.state.files.scope.clone(),
        action,
    ));
}
fn scope_summary(ui: &mut egui::Ui, paths: &[String]) {
    egui::ScrollArea::vertical()
        .id_salt("selection")
        .max_height(110.)
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6., 5.);
                for path in paths {
                    let folder = path.ends_with('/');
                    let color = if folder {
                        egui::Color32::from_rgb(125, 185, 255)
                    } else {
                        crate::theme::TEXT
                    };
                    egui::Frame::new()
                        .fill(color.gamma_multiply(0.12))
                        .inner_margin(egui::Margin::symmetric(8, 4))
                        .corner_radius(5)
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new(path).color(color).size(13.));
                        });
                }
            });
        });
}
fn title(ui: &mut egui::Ui, name: &str, detail: String) {
    ui.horizontal_wrapped(|ui| {
        let (icon, _) = ui.allocate_exact_size(egui::vec2(32., 32.), egui::Sense::hover());
        let painter = ui.painter();
        let blue = egui::Color32::from_rgb(113, 175, 255);
        painter.rect_filled(icon, 8., blue.gamma_multiply(0.14));
        let origin = icon.min + egui::vec2(6., 8.);
        painter.rect_filled(
            egui::Rect::from_min_size(origin, egui::vec2(9., 7.)),
            2.,
            blue,
        );
        painter.rect_filled(
            egui::Rect::from_min_size(origin + egui::vec2(0., 3.), egui::vec2(20., 13.)),
            2.,
            blue,
        );
        ui.label(egui::RichText::new(name).size(18.).strong());
        ui.colored_label(MUTED, detail);
    });
}
impl Page {
    fn offer(&mut self, ui: &mut egui::Ui, o: &Offer) {
        section().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            title(
                ui,
                &o.name,
                format!(
                    "来自 {}   ·   {} 个同步项   ·   远端 {} 个文件",
                    o.device,
                    o.include.len(),
                    o.count
                ),
            );
            ui.add_space(4.);
            scope_summary(ui, &o.include);
            ui.add_space(6.);
            ui.horizontal_wrapped(|ui| {
                if let Some(root) = &o.suggested {
                    ui.colored_label(SUCCESS, "已匹配本机目录");
                    ui.label(display(root));
                } else {
                    ui.weak("只需选择本机存放位置，无需重新勾选。");
                }
            });
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                if let Some(root) = &o.suggested
                    && ui.add(primary("加入同步")).clicked()
                {
                    self.editor = Some(Editor::join(o, root.clone(), true));
                }
                let choose = if o.suggested.is_none() {
                    primary("选择本机目录…")
                } else {
                    quiet_button("更换目录…")
                };
                if ui.add(choose).clicked()
                    && let Some(root) = pick()
                {
                    self.editor = Some(Editor::join(o, root, false));
                }
                if o.suggested.is_some()
                    && ui.add(quiet_button("调整范围")).clicked()
                    && let Some(root) = &o.suggested
                {
                    self.editor = Some(Editor::custom(o, root.clone()));
                }
                ui.weak("目录包含新增文件，修改和删除双向同步。首次内容不同会先询问。");
            });
        });
    }
    fn task(
        &mut self,
        ui: &mut egui::Ui,
        t: &Task,
        s: &syncclipboard::client::file_sync::Status,
        action: &mut Option<Action>,
    ) {
        section().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            title(
                ui,
                &t.name,
                s.totals
                    .get(&t.name)
                    .map(|(count, bytes)| format!("{count} 个文件   ·   {}", size(*bytes)))
                    .unwrap_or_default(),
            );
            ui.label(display(&t.root));
            scope_summary(ui, &t.include);
            ui.add_space(4.);
            ui.horizontal_wrapped(|ui| {
                if ui.button("打开目录").clicked() {
                    let command = if cfg!(windows) {
                        "explorer"
                    } else if cfg!(target_os = "macos") {
                        "open"
                    } else {
                        "xdg-open"
                    };
                    if let Err(e) = std::process::Command::new(command)
                        .arg(display(&t.root))
                        .spawn()
                    {
                        self.error = format!("无法打开目录：{e}");
                    }
                }
                if ui.button("管理文件").clicked() {
                    self.editor = Some(Editor::edit(t));
                }
                if ui.add(quiet_button("停止同步…")).clicked() {
                    self.leave = Some(t.name.clone());
                }
            });
            if self.leave.as_ref() == Some(&t.name) {
                ui.label("只停止本机同步，保留本机文件和服务器历史。");
                ui.horizontal(|ui| {
                    if ui.button("确认停止").clicked() {
                        *action = Some(Action::Leave(t.name.clone()));
                        self.leave = None;
                    }
                    if ui.button("取消").clicked() {
                        self.leave = None;
                    }
                });
            }
            for c in s.conflicts.iter().filter(|c| c.task == t.name) {
                if ui.button(format!("选择冲突版本 · {}", c.path)).clicked() {
                    self.selected = Some(c.clone());
                }
            }
            ui.collapsing("文件和历史版本", |ui| {
                for h in s.files.iter().filter(|h| h.task == t.name) {
                    ui.horizontal(|ui| {
                        if ui.small_button("历史").clicked() {
                            *action = Some(Action::History(t.name.clone(), h.path.clone()));
                        }
                        ui.label(format!(
                            "{}  ·  v{}  {}",
                            h.path,
                            h.version,
                            if h.hash.is_none() { "已删除" } else { "" }
                        ));
                    });
                    for old in s
                        .history
                        .iter()
                        .filter(|old| old.task == t.name && old.path == h.path)
                    {
                        ui.horizontal(|ui| {
                            let date = chrono::DateTime::from_timestamp(old.time, 0)
                                .map(|d| {
                                    d.with_timezone(&chrono::Local)
                                        .format("%Y-%m-%d %H:%M:%S")
                                        .to_string()
                                })
                                .unwrap_or_default();
                            ui.label(format!(
                                "v{} · {} · {} {}",
                                old.version,
                                date,
                                old.device,
                                if old.hash.is_none() { "删除" } else { "" }
                            ));
                            if old.version < h.version && ui.small_button("恢复…").clicked() {
                                self.restore = Some((old.clone(), h.version));
                            }
                        });
                    }
                }
            });
        });
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, desktop: &mut DesktopSession) {
        let s = &desktop.state.files;
        let mut action = None;
        if let Some(editor) = &mut self.editor {
            if egui::ScrollArea::vertical()
                .id_salt("edit-files")
                .show(ui, |ui| editor.show(ui, s, &mut action))
                .inner
            {
                self.editor = None;
            }
        } else {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.heading("文件同步");
                    if ui
                        .add_enabled(!s.scope.is_empty(), primary("＋ 添加同步"))
                        .clicked()
                        && let Some(root) = pick()
                    {
                        self.editor = Some(Editor::create(root));
                    }
                    if ui.add(quiet_button("刷新")).clicked() {
                        action = Some(Action::Refresh);
                    }
                });
                if !s.message.is_empty() {
                    ui.colored_label(MUTED, &s.message);
                }
                for e in [&s.action_error, &self.error] {
                    if !e.is_empty() {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    }
                }
                if s.scope.is_empty() {
                    return;
                }
                if !s.available.is_empty() {
                    ui.add_space(12.);
                    subheading(ui, "其他设备的同步");
                    for o in &s.available {
                        ui.push_id(("offer", &o.name), |ui| self.offer(ui, o));
                        ui.add_space(6.);
                    }
                }
                if !s.tasks.is_empty() {
                    ui.add_space(12.);
                    subheading(ui, "本机同步");
                    for t in &s.tasks {
                        ui.push_id(&t.name, |ui| self.task(ui, t, s, &mut action));
                        ui.add_space(6.);
                    }
                } else if s.available.is_empty() {
                    ui.add_space(20.);
                    section().show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.vertical_centered(|ui| {
                            ui.add_space(20.);
                            ui.heading("选择一个文件夹，开始同步");
                            ui.weak("只在第一台电脑勾选文件，其他设备会在这里自动发现任务。");
                            ui.add_space(10.);
                            if ui.add(primary("选择文件夹…")).clicked()
                                && let Some(root) = pick()
                            {
                                self.editor = Some(Editor::create(root));
                            }
                            ui.add_space(20.);
                        });
                    });
                }
            });
        }
        if let Some(a) = action {
            send(desktop, a);
        }
    }
    pub(super) fn popup(&mut self, ctx: &egui::Context, desktop: &mut DesktopSession) {
        let s = &desktop.state.files;
        if self.scope != s.scope {
            *self = Self {
                scope: s.scope.clone(),
                ..Default::default()
            };
        }
        if let Some((h, version)) = self.restore.clone() {
            egui::Window::new("确认恢复")
                .collapsible(false)
                .show(ctx, |ui| {
                    ui.label(format!(
                        "将 {} 恢复到 v{}，作为新版本同步到其他设备？",
                        h.path, h.version
                    ));
                    if ui.button("恢复").clicked() {
                        send(desktop, Action::Restore(h, version));
                        self.restore = None;
                    }
                    if ui.button("取消").clicked() {
                        self.restore = None;
                    }
                });
            return;
        }
        self.dismissed.retain(|c| s.conflicts.contains(c));
        let Some(c) = self
            .selected
            .clone()
            .filter(|c| s.conflicts.contains(c))
            .or_else(|| {
                s.conflicts
                    .iter()
                    .find(|c| !self.dismissed.contains(c))
                    .cloned()
            })
        else {
            self.selected = None;
            return;
        };
        let mut choice = None;
        egui::Window::new("文件冲突 · 请选择保留版本")
            .default_width(620.)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.strong(format!("{} / {}", c.task, c.path));
                ui.label(format!(
                    "− 本机 {}     + 服务器 v{} {}",
                    if c.local.is_none() {
                        "（删除）"
                    } else {
                        ""
                    },
                    c.version,
                    if c.remote.is_none() {
                        "（删除）"
                    } else {
                        ""
                    }
                ));
                egui::ScrollArea::both().max_height(340.).show(ui, |ui| {
                    for line in c.preview.lines() {
                        let color = match line.chars().next() {
                            Some('+') => egui::Color32::from_rgb(35, 165, 105),
                            Some('-') => ui.visuals().error_fg_color,
                            _ => ui.visuals().text_color(),
                        };
                        ui.label(egui::RichText::new(line).monospace().color(color));
                    }
                });
                ui.horizontal(|ui| {
                    if ui.button("保留本机").clicked() {
                        choice = Some(true);
                    }
                    if ui.button("采用服务器").clicked() {
                        choice = Some(false);
                    }
                    if ui.button("稍后处理").clicked() {
                        self.dismissed.push(c.clone());
                        self.selected = None;
                    }
                });
            });
        if let Some(local) = choice {
            self.dismissed.push(c.clone());
            self.selected = None;
            send(desktop, Action::Choose(c.clone(), local));
        }
    }
}
