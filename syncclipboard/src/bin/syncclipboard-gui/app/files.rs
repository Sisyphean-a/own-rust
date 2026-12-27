use super::desktop::DesktopSession;
use eframe::egui;
use syncclipboard::client::{
    desktop::DesktopAction,
    file_sync::{Action, Conflict, Task},
};

#[derive(Default)]
pub(super) struct Page {
    name: String,
    root: String,
    include: String,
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
impl Page {
    fn task(
        &mut self,
        ui: &mut egui::Ui,
        t: &Task,
        s: &syncclipboard::client::file_sync::Status,
        action: &mut Option<Action>,
    ) {
        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.strong(&t.name);
                if ui.button("移除绑定").clicked() {
                    *action = Some(Action::Leave(t.name.clone()));
                }
            });
            ui.label(t.root.display().to_string());
            ui.weak(t.include.join(" · "));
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
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("文件同步");
                if ui.button("立即对账 / 发现任务").clicked() {
                    action = Some(Action::Refresh);
                }
            });
            ui.label(&s.message);
            if !s.action_error.is_empty() {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("上次操作：{}", s.action_error),
                );
            }
            ui.weak("独立于剪贴板开关，随托盘运行。移除绑定只停止本机同步，不删除文件。");
            if s.scope.is_empty() {
                return;
            }
            for t in &s.tasks {
                ui.push_id(&t.name, |ui| self.task(ui, t, s, &mut action));
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.strong("创建或加入任务");
                if ui.button("填入 Pi 示例").clicked() {
                    self.name = "Pi 配置".into();
                    self.root = std::env::var_os("USERPROFILE")
                        .or_else(|| std::env::var_os("HOME"))
                        .map(|p| {
                            std::path::PathBuf::from(p)
                                .join(".pi")
                                .join("agent")
                                .display()
                                .to_string()
                        })
                        .unwrap_or_default();
                    self.include = "AGENTS.md\nsettings.json\nskills/\nprompts/".into();
                }
            });
            ui.horizontal_wrapped(|ui| {
                for n in &s.available {
                    if !s.tasks.iter().any(|t| &t.name == n) && ui.button(n).clicked() {
                        self.name = n.clone();
                    }
                }
            });
            ui.label("任务名（两台电脑填相同名称）");
            ui.text_edit_singleline(&mut self.name);
            ui.label("本机已有目录的绝对路径");
            ui.add(egui::TextEdit::singleline(&mut self.root).desired_width(f32::INFINITY));
            ui.label("同步清单 · 每行一个相对路径，目录以 / 结尾并递归包含全部文件");
            ui.add(
                egui::TextEdit::multiline(&mut self.include)
                    .hint_text("AGENTS.md\nsettings.json\nskills/")
                    .desired_rows(4)
                    .desired_width(f32::INFINITY),
            );
            ui.weak("修改和删除双向传播，历史保存在服务器。单文件 ≤ 4 MiB。");
            ui.weak("请检查清单和文件内容，勿同步密钥、令牌或会话。只使用可信 HTTPS 服务。");
            if ui.button("启用双向同步").clicked() {
                action = Some(Action::Join(Task {
                    name: self.name.trim().into(),
                    root: self.root.trim().into(),
                    include: self
                        .include
                        .lines()
                        .map(|x| x.trim().replace('\\', "/"))
                        .filter(|x| !x.is_empty())
                        .collect(),
                }));
            }
        });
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
