mod desktop;
mod files;
mod history;
mod overview;
mod settings;

use std::time::Duration;

use eframe::egui;
use syncclipboard::client::config::{AppPaths, ClientConfig};
use syncclipboard::client::desktop::DesktopAction;

use super::theme::{CANVAS, MUTED, PANEL, confirmation, quiet_button, table_header};
use desktop::DesktopSession;
use history::HistoryPage;
use settings::Settings;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    Files,
    History,
    Settings,
    Logs,
}

pub(super) struct GuiApp {
    paths: AppPaths,
    settings: Settings,
    desktop: DesktopSession,
    history: HistoryPage,
    files: files::Page,
    tab: Tab,
    log_search: String,
    confirm_clear_logs: bool,
}

impl GuiApp {
    pub(super) fn new(
        paths: AppPaths,
        config: ClientConfig,
        no_proxy: bool,
    ) -> anyhow::Result<Self> {
        let settings = Settings::new(config, no_proxy);
        let desktop = DesktopSession::new(&paths, no_proxy)?;
        Ok(Self {
            paths,
            settings,
            desktop,
            history: HistoryPage::new(),
            files: files::Page::default(),
            tab: Tab::Overview,
            log_search: String::new(),
            confirm_clear_logs: false,
        })
    }

    fn show_confirmation_or_detail(&mut self, ctx: &egui::Context) {
        if self.history.show_delete_dialog(
            ctx,
            self.settings.config().sync.history_sync_on,
            &mut self.desktop,
        ) {
            return;
        }
        if self.confirm_clear_logs {
            if let Some(confirmed) = confirmation(
                ctx,
                "清空日志视图",
                "清空本次运行已显示的日志，不影响同步或历史记录。",
                "清空日志",
            ) {
                if confirmed {
                    self.desktop.action(DesktopAction::ClearLogs);
                }
                self.confirm_clear_logs = false;
            }
        } else if !self.settings.show_reload_dialog(ctx, &self.paths) {
            self.history
                .show_detail(ctx, &mut self.desktop, &self.paths);
        }
    }

    fn ui_logs(&mut self, ui: &mut egui::Ui) {
        table_header().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("运行日志");
                ui.add(
                    egui::TextEdit::singleline(&mut self.log_search)
                        .hint_text("搜索日志")
                        .desired_width(200.0),
                );
                if !self.log_search.is_empty() && ui.add(quiet_button("重置")).clicked() {
                    self.log_search.clear();
                }
                ui.colored_label(MUTED, format!("共 {} 条", self.desktop.state.logs.len()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            !self.desktop.state.logs.is_empty(),
                            quiet_button("清空日志"),
                        )
                        .on_disabled_hover_text("当前没有日志")
                        .clicked()
                    {
                        self.confirm_clear_logs = true;
                    }
                });
            });
        });
        egui::Frame::new()
            .fill(PANEL)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("runtime_log")
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        if self.desktop.state.logs.is_empty() {
                            ui.add_space(8.0);
                            ui.label("当前没有日志");
                            ui.colored_label(MUTED, "新的运行事件会显示在这里。");
                        }
                        let query = self.log_search.trim();
                        let mut matched = false;
                        for line in &self.desktop.state.logs {
                            if !line.contains(query) {
                                continue;
                            }
                            matched = true;
                            ui.horizontal_top(|ui| {
                                ui.style_mut().interaction.selectable_labels = true;
                                if let Some((time, message)) = line.split_once("] ") {
                                    ui.colored_label(
                                        MUTED,
                                        egui::RichText::new(time.trim_start_matches('['))
                                            .monospace(),
                                    );
                                    ui.add(egui::Label::new(message).wrap());
                                } else {
                                    ui.add(egui::Label::new(line).wrap());
                                }
                            });
                        }
                        if !matched && !self.desktop.state.logs.is_empty() {
                            ui.colored_label(MUTED, "没有匹配的日志");
                        }
                    });
            });
    }
}

impl eframe::App for GuiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let bar = egui::Frame::new()
            .fill(PANEL)
            .inner_margin(egui::Margin::symmetric(16, 8));
        egui::Panel::top("top_panel")
            .frame(bar)
            .show(ui, |ui| self.ui_top(ui));

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(CANVAS).inner_margin(16))
            .show(ui, |ui| match self.tab {
                Tab::Overview => self.ui_overview(ui),
                Tab::Files => self.files.show(ui,&mut self.desktop),
                Tab::History => self.history.show(ui, &self.paths, &mut self.desktop),
                Tab::Settings => self.settings.show(ui, &self.paths),
                Tab::Logs => self.ui_logs(ui),
            });
        self.show_confirmation_or_detail(ui.ctx());
        self.files.popup(ui.ctx(),&mut self.desktop);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(Duration::from_millis(250));
        if self.settings.poll_task() {
            self.desktop.action(DesktopAction::ApplySaved);
        }
        self.desktop.tick(ctx);
        if self.desktop.take_history_changed() {
            self.history.request_refresh();
        }
    }
}
