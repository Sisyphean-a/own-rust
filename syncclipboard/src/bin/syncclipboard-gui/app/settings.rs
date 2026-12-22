mod tasks;

use tasks::{SettingsAction, save_settings, task_status, test_remote_connection};

use std::sync::mpsc;
use std::time::Instant;

use eframe::egui;
use syncclipboard::client::config::{AppPaths, ClientConfig, ServerType};
use syncclipboard::client::desktop::Feedback;

use super::super::theme::{
    MUTED, PANEL, WARNING, confirmation, field_label, form_text, nav_button, primary, quiet_button,
    show_feedback, subheading, text_field,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsPage {
    Remote,
    Sync,
}

pub(super) struct Settings {
    config: ClientConfig,
    settings_page: SettingsPage,
    settings_feedback: Option<Feedback>,
    connection_feedback: Option<Feedback>,
    settings_task: Option<(SettingsAction, Instant, mpsc::Receiver<tasks::TaskResult>)>,
    confirm_reload_config: bool,
    no_proxy: bool,
    max_file_mb: u64,
    show_password: bool,
    #[cfg(windows)]
    local_savings: Result<u64, String>,
}

impl Settings {
    pub(super) fn new(config: ClientConfig, no_proxy: bool) -> Self {
        let max_file_mb = (config.sync.max_file_bytes / (1024 * 1024)).max(1);
        Self {
            config,
            settings_page: SettingsPage::Remote,
            settings_feedback: None,
            connection_feedback: None,
            settings_task: None,
            confirm_reload_config: false,
            no_proxy,
            max_file_mb,
            show_password: false,
            #[cfg(windows)]
            local_savings: Ok(0),
        }
    }

    pub(super) fn config(&self) -> &ClientConfig {
        &self.config
    }

    pub(super) fn open_remote_page(&mut self) {
        self.settings_page = SettingsPage::Remote;
    }

    pub(super) fn task_pending(&self) -> bool {
        self.settings_task.is_some()
    }

    pub(super) fn save_for_start(&mut self, paths: &AppPaths) -> anyhow::Result<()> {
        self.config.sync.max_file_bytes = self.max_file_mb.saturating_mul(1024 * 1024);
        self.config.validate().and_then(|_| self.config.save(paths))
    }

    pub(super) fn show_reload_dialog(&mut self, ctx: &egui::Context, paths: &AppPaths) -> bool {
        if !self.confirm_reload_config {
            return false;
        }
        if let Some(confirmed) = confirmation(
            ctx,
            "重新读取配置",
            "磁盘中的配置将替换当前填写的内容，未保存的修改会丢失。",
            "重新读取配置",
        ) {
            if confirmed {
                self.reload_config(paths);
            }
            self.confirm_reload_config = false;
        }
        true
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, paths: &AppPaths) {
        let idle = self.settings_task.is_none();
        egui::Panel::bottom("settings_actions")
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(egui::Margin::symmetric(12, 4)),
            )
            .show(ui, |ui| {
                if let Some(feedback) = &self.settings_feedback {
                    show_feedback(ui, feedback);
                }
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(idle, |ui| {
                        ui.menu_button("配置文件", |ui| {
                            if ui.button("重新读取配置").clicked() {
                                self.confirm_reload_config = true;
                                ui.close();
                            }
                            if ui.button("打开数据目录").clicked() {
                                self.open_data_dir(paths);
                                ui.close();
                            }
                        });
                    })
                    .response
                    .on_disabled_hover_text("请等待当前设置任务完成");
                    if let Some((action, start, _)) = &self.settings_task {
                        task_status(ui, action.label(), *start);
                    } else if self.settings_feedback.is_none() {
                        ui.colored_label(MUTED, "保存后自动应用，不会恢复手动停止的同步");
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(idle, primary("保存并应用"))
                            .on_disabled_hover_text("请等待当前设置任务完成")
                            .clicked()
                        {
                            self.config.sync.max_file_bytes =
                                self.max_file_mb.saturating_mul(1024 * 1024);
                            let (config, paths) = (self.config.clone(), paths.clone());
                            self.run_settings_task(ui.ctx(), SettingsAction::Save, move || {
                                save_settings(config, paths)
                            });
                        }
                    });
                });
            });

        ui.horizontal(|ui| {
            for (page, label) in [
                (SettingsPage::Remote, "远端连接"),
                (SettingsPage::Sync, "同步偏好"),
            ] {
                if ui
                    .add(nav_button(label, self.settings_page == page))
                    .clicked()
                {
                    self.settings_page = page;
                    #[cfg(windows)]
                    if page == SettingsPage::Sync {
                        self.local_savings = crate::quick_history::saved_bytes(&paths.root)
                            .map_err(|e| e.to_string());
                    }
                }
            }
        });
        egui::ScrollArea::vertical()
            .id_salt(self.settings_page as u8)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                super::super::theme::section().show(ui, |ui| {
                    ui.set_width(ui.available_width().min(920.0));
                    ui.spacing_mut().item_spacing.y = 4.0;
                    match self.settings_page {
                        SettingsPage::Remote => self.ui_remote_settings(ui, idle),
                        SettingsPage::Sync => {
                            ui.add_enabled_ui(idle, |ui| self.ui_sync_settings(ui));
                        }
                    }
                });
            });
    }

    fn ui_remote_settings(&mut self, ui: &mut egui::Ui, idle: bool) {
        ui.horizontal(|ui| {
            subheading(ui, "服务器");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(idle, egui::Button::new("测试连接"))
                    .on_hover_text("测试当前填写的配置，不保存或启动同步")
                    .on_disabled_hover_text("请等待当前设置任务完成")
                    .clicked()
                {
                    let (config, no_proxy) = (self.config.clone(), self.no_proxy);
                    self.run_settings_task(ui.ctx(), SettingsAction::Test, move || {
                        tasks::TaskResult::Other(match test_remote_connection(&config, no_proxy) {
                            Ok(()) => Feedback {
                                text: "连接测试通过，未保存配置。".into(),
                                error: false,
                            },
                            Err(error) => Feedback {
                                text: format!("连接测试失败：{error}。检查连接设置后重试。"),
                                error: true,
                            },
                        })
                    });
                }
            });
        });
        if let Some(feedback) = &self.connection_feedback {
            show_feedback(ui, feedback);
        }
        ui.separator();
        let server = &mut self.config.server;
        let sync = &mut self.config.sync;
        let mut changed = false;
        ui.add_enabled_ui(idle, |ui| {
            ui.columns(2, |cols| {
                let label = field_label(&mut cols[0], "服务器类型");
                let before = server.server_type;
                egui::ComboBox::from_id_salt("server_type")
                    .width(cols[0].available_width())
                    .selected_text(server_type_label(server.server_type))
                    .show_ui(&mut cols[0], |ui| {
                        for kind in [ServerType::Official, ServerType::Webdav, ServerType::S3] {
                            ui.selectable_value(
                                &mut server.server_type,
                                kind,
                                server_type_label(kind),
                            );
                        }
                    })
                    .response
                    .labelled_by(label.id);
                changed |= server.server_type != before;
                changed |= form_text(
                    &mut cols[1],
                    "服务器地址",
                    &mut server.server_address,
                    false,
                )
                .changed();
            });
            ui.columns(2, |cols| {
                let user = cols[0]
                    .horizontal(|ui| {
                        ui.set_min_height(28.0);
                        field_label(ui, "用户名")
                    })
                    .inner;
                changed |= text_field(&mut cols[0], &mut server.user_name, false)
                    .labelled_by(user.id)
                    .changed();
                let password = cols[1]
                    .horizontal(|ui| {
                        let label = field_label(ui, "密码");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let action = if self.show_password {
                                "隐藏密码"
                            } else {
                                "显示密码"
                            };
                            if ui.add(quiet_button(action)).clicked() {
                                self.show_password = !self.show_password;
                            }
                        });
                        label
                    })
                    .inner;
                changed |= text_field(&mut cols[1], &mut server.password, !self.show_password)
                    .labelled_by(password.id)
                    .changed();
            });
            if server.server_type == ServerType::S3 {
                settings_group(ui, "S3 存储");
                ui.columns(2, |cols| {
                    changed |=
                        form_text(&mut cols[0], "存储桶", &mut server.s3_bucket, false).changed();
                    changed |=
                        form_text(&mut cols[1], "区域", &mut server.s3_region, false).changed();
                });
                changed |= form_text(ui, "对象前缀", &mut server.s3_object_prefix, false).changed();
                changed |= ui
                    .checkbox(&mut server.s3_force_path_style, "使用路径样式")
                    .changed();
            }
            ui.add_space(8.0);
            ui.collapsing("网络与证书", |ui| {
                ui.columns(2, |cols| {
                    changed |= cols[0]
                        .checkbox(&mut sync.use_system_proxy, "使用系统代理")
                        .changed();
                    changed |= cols[1]
                        .checkbox(&mut sync.ignore_certificate_errors, "忽略证书错误")
                        .on_hover_text("仅用于可信测试环境；开启后无法验证服务器身份")
                        .changed();
                });
            });
            if sync.ignore_certificate_errors {
                ui.colored_label(WARNING, "已关闭服务器证书验证");
            }
        })
        .response
        .on_disabled_hover_text("请等待当前设置任务完成");
        if changed {
            self.connection_feedback = None;
        }
    }

    fn ui_sync_settings(&mut self, ui: &mut egui::Ui) {
        let sync = &mut self.config.sync;
        ui.columns(2, |cols| {
            subheading(&mut cols[0], "自动同步");
            cols[0].checkbox(&mut sync.sync_switch_on, "自动同步剪贴板");
            cols[0]
                .checkbox(&mut sync.history_sync_on, "自动同步历史记录")
                .on_hover_text("关闭后不批量同步历史，当前剪贴板同步和本地记录仍可用。");
            cols[0].checkbox(&mut sync.push_switch_on, "上传本机剪贴板");
            cols[0].checkbox(&mut sync.pull_switch_on, "拉取远端剪贴板");
            cols[0].checkbox(&mut sync.do_not_upload_when_cut, "剪切时不上传");
            #[cfg(windows)]
            {
                let ui = &mut cols[0];
                settings_group(ui, "本地快捷剪贴板");
                ui.checkbox(
                    &mut sync.compress_local_images,
                    "自动压缩 24 小时未使用的图片",
                );
                ui.colored_label(
                    MUTED,
                    "仅处理本机副本。照片可能轻微损失画质，关闭后不会还原。",
                );
                match &self.local_savings {
                    Ok(bytes) => {
                        ui.colored_label(
                            MUTED,
                            format!("现有图片已节省 {:.1} MiB", *bytes as f64 / 1_048_576.0),
                        );
                    }
                    Err(error) => {
                        ui.colored_label(WARNING, "暂时无法读取节省空间")
                            .on_hover_text(error);
                    }
                }
            }

            subheading(&mut cols[1], "频率与大小");
            cols[1].columns(2, |cols| {
                let label = field_label(&mut cols[0], "轮询间隔");
                cols[0]
                    .add(
                        egui::DragValue::new(&mut sync.interval_seconds)
                            .range(1..=3600)
                            .suffix(" 秒"),
                    )
                    .labelled_by(label.id);
                let label = field_label(&mut cols[1], "内容大小上限");
                cols[1]
                    .add(
                        egui::DragValue::new(&mut self.max_file_mb)
                            .range(1..=4096)
                            .suffix(" MB"),
                    )
                    .labelled_by(label.id);
            });
            settings_group(&mut cols[1], "桌面行为");
            cols[1].checkbox(&mut sync.start_at_login, "登录时启动");
            cols[1].checkbox(&mut sync.notify_on_downloaded, "拉取后显示通知");
            cols[1].checkbox(&mut sync.notify_on_manual_upload, "手动上传后显示通知");
        });
    }

    fn reload_config(&mut self, paths: &AppPaths) {
        self.settings_feedback = Some(match ClientConfig::load(paths) {
            Ok(config) => {
                self.max_file_mb = (config.sync.max_file_bytes / (1024 * 1024)).max(1);
                self.config = config;
                self.show_password = false;
                self.connection_feedback = None;
                Feedback {
                    text: "已重新读取配置。".into(),
                    error: false,
                }
            }
            Err(error) => Feedback {
                text: format!("无法读取配置：{error}。请检查数据目录。"),
                error: true,
            },
        });
    }

    fn open_data_dir(&mut self, paths: &AppPaths) {
        let command = if cfg!(windows) {
            "explorer"
        } else if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        if let Err(error) = std::process::Command::new(command).arg(&paths.root).spawn() {
            self.settings_feedback = Some(Feedback {
                text: format!("无法打开数据目录：{error}。请检查目录是否存在。"),
                error: true,
            });
        }
    }
}

fn settings_group(ui: &mut egui::Ui, title: &str) {
    ui.add_space(8.0);
    ui.separator();
    ui.strong(title);
}

pub(super) fn server_type_label(kind: ServerType) -> &'static str {
    match kind {
        ServerType::Official => "官方兼容服务端",
        ServerType::Webdav => "WebDAV 存储",
        ServerType::S3 => "S3 对象存储",
    }
}
