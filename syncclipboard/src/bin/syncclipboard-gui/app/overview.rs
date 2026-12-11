use std::time::Duration;

use eframe::egui;
use syncclipboard::client::config::ClientConfig;
use syncclipboard::client::desktop::{Connection, DesktopAction, Feedback, profile_label};
use syncclipboard::client::sync::EngineCommand;

use super::super::theme::{
    DANGER, MUTED, SUCCESS, WARNING, nav_button, primary, quiet_button, section, show_feedback,
    subheading, table_cell, table_header,
};
use super::settings::server_type_label;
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
            ui.strong("剪贴板同步");
            ui.add_space(16.0);
            for (tab, label) in [
                (Tab::Overview, "同步概览"),
                (Tab::Settings, "设置"),
                (Tab::History, "历史"),
                (Tab::Logs, "日志"),
            ] {
                if ui.add(nav_button(label, self.tab == tab)).clicked() {
                    self.tab = tab;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (scope, server, kind) = match self.desktop.state.active_server.as_ref() {
                    Some(remote) => ("运行远端", remote.address.as_str(), remote.kind),
                    None => (
                        "配置远端",
                        display_server(self.settings.config()),
                        self.settings.config().server.server_type,
                    ),
                };
                ui.add_sized(
                    [ui.available_width().min(420.0), 28.0],
                    egui::Label::new(
                        egui::RichText::new(format!("{scope} · {server}")).color(MUTED),
                    )
                    .halign(egui::Align::RIGHT)
                    .truncate(),
                )
                .on_hover_text(format!("{}：{server}", server_type_label(kind)));
            });
        });
    }

    pub(super) fn ui_status(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.set_min_height(20.0);
            status_dot(ui, status_color(self.desktop.state.status));
            ui.label(self.desktop.state.status.label());
            if let Some(remote) = &self.desktop.state.active_server
                && self.desktop.running()
            {
                let state = |enabled| if enabled { "开" } else { "关" };
                ui.add_space(8.0);
                ui.colored_label(
                    MUTED,
                    format!(
                        "自动上传 {}　自动拉取 {}",
                        state(remote.auto_upload),
                        state(remote.auto_pull)
                    ),
                );
            }
            if let Some(started) = self.desktop.pending_since
                && started.elapsed() >= Duration::from_millis(150)
            {
                ui.add_space(8.0);
                ui.add(egui::Spinner::new().size(16.0));
                ui.label("正在执行同步操作");
            }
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
                    ui.horizontal(|ui| {
                        subheading(ui, "剪贴板同步");
                        if self
                            .desktop
                            .connecting_since
                            .is_some_and(|start| start.elapsed() >= Duration::from_millis(150))
                        {
                            ui.add(egui::Spinner::new().size(16.0));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if connecting {
                                if ui.button("取消连接").clicked() {
                                    self.desktop.stop_sync();
                                }
                            } else if running {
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
                                            "同步剪贴板与历史记录"
                                        } else {
                                            "同步当前剪贴板"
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
                        });
                    });
                    if let Some(error) = self.desktop.state.connection_error.as_deref() {
                        ui.colored_label(DANGER, error);
                    } else if !running && !configured {
                        ui.colored_label(MUTED, "尚未配置远端。添加服务器后即可在设备间同步。");
                    } else if connecting {
                        ui.colored_label(MUTED, "正在连接远端…");
                    } else if !running {
                        ui.colored_label(MUTED, "同步未启动。启动后将使用已保存的配置。");
                    }
                    if running && !connecting {
                        ui.horizontal_wrapped(|ui| {
                            for (label, command) in [
                                ("上传本机剪贴板", EngineCommand::PushClipboard),
                                ("拉取远端剪贴板", EngineCommand::PullRemote),
                            ] {
                                if ui
                                    .add_enabled(reason.is_none(), egui::Button::new(label))
                                    .on_disabled_hover_text(reason.unwrap_or_default())
                                    .clicked()
                                {
                                    self.desktop.send_command(command);
                                }
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.add(quiet_button("停止同步")).clicked() {
                                        self.desktop.stop_sync();
                                    }
                                    if ui
                                        .add(quiet_button("重启同步"))
                                        .on_hover_text("重新加载配置并重建同步引擎")
                                        .clicked()
                                    {
                                        self.desktop.restart_sync();
                                    }
                                },
                            );
                        });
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
                table_header().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    transfer_row(ui, "时间", "方向", "类型", true);
                });
                if self.desktop.state.transfers.is_empty() {
                    ui.add_space(12.0);
                    ui.label("本次运行还没有传输记录");
                    ui.colored_label(MUTED, "完成一次上传或拉取后，记录会显示在这里。");
                }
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
        for (index, (width, value)) in [(144.0, time), (96.0, direction), (96.0, kind)]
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

fn display_server(config: &ClientConfig) -> &str {
    if config.server.is_configured() {
        &config.server.server_address
    } else {
        "未配置"
    }
}
