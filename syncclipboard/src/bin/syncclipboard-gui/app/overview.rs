use std::time::Duration;

use eframe::egui;
use syncclipboard::client::desktop::{Connection, DesktopAction, Feedback, profile_label};
use syncclipboard::client::sync::EngineCommand;

use super::super::theme::{
    DANGER, MUTED, SUCCESS, WARNING, nav_button, primary, quiet_button, section, show_feedback,
    subheading, table_cell, table_header,
};
use super::{GuiApp, Tab};

impl GuiApp {
    fn start_sync(&mut self) {
        if let Err(error) = self.settings.save_for_start(&self.paths) {
            let text = format!("无法启动同步：{error}。请检查设置后重试。");
            self.desktop.log(&text);
            self.desktop.state.feedback = Some(Feedback { text, error: true });
            return;
        }
        self.desktop.action(DesktopAction::Start);
    }

    pub(super) fn ui_top(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.strong("SyncClipboard");
            ui.add_space(16.0);
            for (tab, label) in [
                (Tab::Overview, "概览"),
                (Tab::History, "历史"),
                (Tab::Files, "文件同步"),
                (Tab::Logs, "日志"),
                (Tab::Settings, "设置"),
            ] {
                if ui.add(nav_button(label, self.tab == tab)).clicked() {
                    self.tab = tab;
                    if tab == Tab::Files && !self.desktop.state.files.scope.is_empty() {
                        self.desktop.action(DesktopAction::Files(
                            self.desktop.state.files.scope.clone(),
                            syncclipboard::client::file_sync::Action::Refresh,
                        ));
                    }
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.tab != Tab::Overview {
                    ui.label(self.desktop.state.status.label());
                    status_dot(ui, status_color(self.desktop.state.status));
                }
                if self
                    .desktop
                    .pending_since
                    .is_some_and(|start| start.elapsed() >= Duration::from_millis(150))
                {
                    ui.label("同步中…");
                    ui.spinner();
                }
            });
        });
    }

    pub(super) fn ui_overview(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                section().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let configured = self.settings.config().server.is_configured();
                    let connecting = self.desktop.state.status == Connection::Connecting;
                    let running = self.desktop.running();
                    let reason = self.desktop.command_unavailable();
                    let status = self.desktop.state.status;
                    let connected = matches!(status, Connection::Ready | Connection::Realtime);
                    ui.columns(2, |cols| {
                        cols[0].horizontal(|ui| {
                            status_dot(ui, status_color(status));
                            if connected && let Some(remote) = &self.desktop.state.active_server {
                                ui.add(
                                    egui::Label::new(egui::RichText::new(&remote.address).strong())
                                        .selectable(true)
                                        .truncate(),
                                )
                                .on_hover_text(&remote.address);
                            } else {
                                ui.heading(if !configured && status == Connection::Stopped {
                                    "尚未配置远端"
                                } else {
                                    status.label()
                                });
                            }
                            if self
                                .desktop
                                .connecting_since
                                .is_some_and(|start| start.elapsed() >= Duration::from_millis(150))
                            {
                                ui.add(egui::Spinner::new().size(16.0));
                            }
                        });
                        // 只在一行内居中，避免操作区占满滚动视口。
                        let row = egui::vec2(
                            cols[1].available_width(),
                            cols[1].spacing().interact_size.y,
                        );
                        cols[1].allocate_ui_with_layout(
                            row,
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if connecting {
                                    if ui.button("取消连接").clicked() {
                                        self.desktop.stop_sync();
                                    }
                                } else if running {
                                    ui.menu_button("更多操作", |ui| {
                                        for (label, command) in [
                                            ("上传本机剪贴板", EngineCommand::PushClipboard),
                                            ("拉取远端剪贴板", EngineCommand::PullRemote),
                                        ] {
                                            if ui
                                                .add_enabled(
                                                    reason.is_none(),
                                                    egui::Button::new(label),
                                                )
                                                .on_disabled_hover_text(reason.unwrap_or_default())
                                                .clicked()
                                            {
                                                self.desktop.send_command(command);
                                                ui.close();
                                            }
                                        }
                                        ui.separator();
                                        if ui
                                            .add_enabled(
                                                !self.settings.task_pending(),
                                                egui::Button::new("重启同步"),
                                            )
                                            .on_hover_text("重新加载配置并重建同步引擎")
                                            .on_disabled_hover_text("请等待设置任务完成")
                                            .clicked()
                                        {
                                            self.desktop.restart_sync();
                                            ui.close();
                                        }
                                    });
                                    if ui
                                        .add(quiet_button("停止同步"))
                                        .on_hover_text("停止与远端同步，直到再次启动同步")
                                        .clicked()
                                    {
                                        self.desktop.stop_sync();
                                    }
                                    if ui
                                        .add_enabled(reason.is_none(), primary("立即同步"))
                                        .on_disabled_hover_text(reason.unwrap_or_default())
                                        .on_hover_text(
                                            if self
                                                .desktop
                                                .state
                                                .active_server
                                                .as_ref()
                                                .is_some_and(|remote| remote.history_sync)
                                            {
                                                "立即同步一次剪贴板和历史记录，不改变自动同步设置"
                                            } else {
                                                "立即同步一次剪贴板，不改变自动同步设置"
                                            },
                                        )
                                        .clicked()
                                    {
                                        self.desktop.send_command(EngineCommand::SyncNow);
                                    }
                                } else if !configured {
                                    if ui.add(primary("配置远端")).clicked() {
                                        self.settings.open_remote_page();
                                        self.tab = Tab::Settings;
                                    }
                                } else if ui
                                    .add_enabled(!self.settings.task_pending(), primary("启动同步"))
                                    .on_disabled_hover_text("请等待设置任务完成")
                                    .clicked()
                                {
                                    self.start_sync();
                                }
                            },
                        );
                    });
                    if let Some(remote) = self
                        .desktop
                        .state
                        .active_server
                        .as_ref()
                        .filter(|_| running)
                    {
                        if !connected {
                            ui.add(
                                egui::Label::new(&remote.address)
                                    .selectable(true)
                                    .truncate(),
                            )
                            .on_hover_text(&remote.address);
                        }
                        ui.separator();
                        ui.horizontal_wrapped(|ui| {
                            for (name, enabled) in [
                                ("自动上传", remote.auto_upload),
                                ("自动拉取", remote.auto_pull),
                                ("历史同步", remote.history_sync),
                            ] {
                                ui.colored_label(MUTED, name);
                                ui.colored_label(
                                    if enabled { SUCCESS } else { MUTED },
                                    if enabled { "已开启" } else { "已关闭" },
                                );
                                ui.add_space(12.0);
                            }
                        });
                    } else if configured {
                        ui.add(
                            egui::Label::new(&self.settings.config().server.server_address)
                                .selectable(true)
                                .truncate(),
                        );
                    } else {
                        ui.colored_label(MUTED, "添加服务器后，即可在设备间同步剪贴板。");
                    }
                    if let Some(error) = self.desktop.state.connection_error.as_deref() {
                        ui.add(
                            egui::Label::new(egui::RichText::new(error).color(DANGER))
                                .selectable(true),
                        );
                    }
                    if let Some(feedback) = &self.desktop.state.feedback {
                        show_feedback(ui, feedback);
                    }
                });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    subheading(ui, "最近传输");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(quiet_button("查看日志")).clicked() {
                            self.tab = Tab::Logs;
                        }
                    });
                });
                if self.desktop.state.transfers.is_empty() {
                    section().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.vertical_centered(|ui| {
                            ui.add_space(16.0);
                            ui.colored_label(MUTED, "本次运行暂无传输记录");
                            ui.add_space(16.0);
                        });
                    });
                    return;
                }
                table_header().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    transfer_row(ui, "时间", "方向", "类型", true);
                });
                for (time, direction, profile_type) in &self.desktop.state.transfers {
                    egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(12, 0))
                        .show(ui, |ui| {
                            transfer_row(ui, time, direction, profile_label(*profile_type), false);
                        });
                    ui.separator();
                }
            });
    }
}

fn transfer_row(ui: &mut egui::Ui, time: &str, direction: &str, kind: &str, heading: bool) {
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 2.0 * ui.spacing().item_spacing.x) / 3.0;
        for (index, (width, value)) in [(width, time), (width, direction), (width, kind)]
            .into_iter()
            .enumerate()
        {
            let text = egui::RichText::new(value);
            let text = if heading {
                text.color(MUTED).strong()
            } else if index == 0 {
                text.monospace()
            } else {
                text
            };
            table_cell(ui, width, text);
        }
    });
}

fn status_dot(ui: &mut egui::Ui, color: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

fn status_color(status: Connection) -> egui::Color32 {
    match status {
        Connection::Ready | Connection::Realtime => SUCCESS,
        Connection::Connecting | Connection::Polling => WARNING,
        Connection::Failed => DANGER,
        Connection::Stopped => MUTED,
    }
}
