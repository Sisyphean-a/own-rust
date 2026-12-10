//! SyncClipboard 桌面设置与状态窗口。

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
#[path = "syncclipboard-gui/windows_host.rs"]
mod windows_host;

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui;
use syncclipboard::client::api::ClientApiError;
use syncclipboard::client::config::{AppPaths, ClientConfig, ServerType};
#[cfg(windows)]
use syncclipboard::client::desktop::ViewerUpdate;
use syncclipboard::client::desktop::{
    Connection, DesktopAction, DesktopState, Feedback, icon, profile_label,
};
#[cfg(not(windows))]
use syncclipboard::client::desktop::{
    DesktopController,
    tray::{DesktopTray, TrayAction},
};
use syncclipboard::client::history::{ClientHistoryStore, LocalRecord};
use syncclipboard::client::platform::{AutostartTarget, set_autostart};
use syncclipboard::client::remote::RemoteClient;
use syncclipboard::client::sync::EngineCommand;
use syncclipboard::core::model::{
    HistoryQueryDto, HistoryRecordUpdateDto, ProfileType, ProfileTypeFilter,
};

#[cfg(windows)]
#[derive(PartialEq, Eq)]
enum DesktopMode {
    Show,
    Background,
    Viewer,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut data_dir = None;
    let mut no_proxy = false;
    let mut smoke_test = false;
    #[cfg(windows)]
    let mut mode = DesktopMode::Show;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--data-dir") => {
                data_dir = Some(PathBuf::from(args.next().ok_or("缺少数据目录")?))
            }
            Some("--no-proxy") => no_proxy = true,
            Some("--smoke-test") => smoke_test = true,
            #[cfg(windows)]
            Some("--agent-view") => mode = DesktopMode::Viewer,
            #[cfg(windows)]
            Some("--background") => mode = DesktopMode::Background,
            _ => return Err("未知的桌面启动参数".into()),
        }
    }
    let paths = AppPaths::resolve(data_dir)?;
    if smoke_test {
        let _store = ClientHistoryStore::open(&paths.database_path, &paths.history_dir)?;
        return Ok(());
    }
    #[cfg(windows)]
    if mode != DesktopMode::Viewer {
        if let Err(error) = windows_host::run(paths, no_proxy, mode == DesktopMode::Show) {
            use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
            let text = windows::core::HSTRING::from(format!("桌面后台运行失败：{error:#}"));
            unsafe {
                MessageBoxW(None, &text, windows::core::w!("剪贴板同步"), MB_ICONERROR);
            }
            return Err(error.into());
        }
        return Ok(());
    }
    #[cfg(not(windows))]
    let Some(_instance) = syncclipboard::client::platform::acquire_instance()? else {
        return Ok(());
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let config = ClientConfig::load(&paths)?;
    let app = GuiApp::new(paths, config, no_proxy)?;
    eframe::run_native(
        "SyncClipboard",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([1100.0, 700.0])
                .with_min_inner_size([880.0, 560.0])
                .with_title("剪贴板同步")
                .with_icon(egui::IconData {
                    rgba: icon::rgba(64),
                    width: 64,
                    height: 64,
                }),
            ..Default::default()
        },
        Box::new(move |cc| {
            #[cfg(windows)]
            install_native_titlebar(cc);
            install_fonts(&cc.egui_ctx);
            install_theme(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )?;
    Ok(())
}

#[cfg(windows)]
fn install_native_titlebar(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
    };
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW};

    let mut contrast = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    if unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            Some((&mut contrast as *mut HIGHCONTRASTW).cast()),
            Default::default(),
        )
    }
    .is_ok()
        && contrast.dwFlags.contains(HCF_HIGHCONTRASTON)
    {
        return;
    }

    let Ok(handle) = cc.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(handle.hwnd.get() as *mut std::ffi::c_void);
    let colorref = |color: egui::Color32| u32::from_le_bytes([color.r(), color.g(), color.b(), 0]);
    // eframe 此时尚未显示窗口。背景与文字一起设定，避免首帧使用不同主题的颜色。
    for (attribute, value) in [
        (DWMWA_USE_IMMERSIVE_DARK_MODE, 1),
        (DWMWA_CAPTION_COLOR, colorref(PANEL)),
        (DWMWA_TEXT_COLOR, colorref(TEXT)),
    ] {
        // 较旧的 Windows 不支持自定义标题栏颜色，仍可使用系统标题栏。
        if let Err(error) = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                attribute,
                (&value as *const u32).cast(),
                std::mem::size_of_val(&value) as u32,
            )
        } {
            tracing::debug!("系统拒绝标题栏属性 {}：{error}", attribute.0);
        }
    }
}

#[cfg(windows)]
fn connect_viewer() -> std::sync::mpsc::Receiver<ViewerUpdate> {
    use std::io::BufRead;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let Ok(update) = serde_json::from_str(&line) else {
                break;
            };
            if tx.send(update).is_err() {
                break;
            }
        }
    });
    rx
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    History,
    Settings,
    Logs,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsPage {
    Remote,
    Sync,
}

struct GuiApp {
    paths: AppPaths,
    config: ClientConfig,
    state: DesktopState,
    #[cfg(windows)]
    updates: std::sync::mpsc::Receiver<ViewerUpdate>,
    #[cfg(not(windows))]
    controller: DesktopController,
    #[cfg(not(windows))]
    tray: Option<DesktopTray>,
    #[cfg(not(windows))]
    tray_initialized: bool,
    #[cfg(not(windows))]
    allow_close: bool,
    tab: Tab,
    settings_page: SettingsPage,
    connecting_since: Option<Instant>,
    pending_since: Option<Instant>,
    settings_feedback: Option<Feedback>,
    settings_task: Option<(&'static str, mpsc::Receiver<Feedback>)>,
    no_proxy: bool,
    history: Option<ClientHistoryStore>,
    records: Vec<LocalRecord>,
    filter_page: i32,
    filter_search: String,
    filter_types: ProfileTypeFilter,
    filter_starred: bool,
    filter_untagged: bool,
    filter_show_deleted: bool,
    selected: Option<(ProfileType, String)>,
    edit_title: String,
    edit_tags: String,
    confirm_delete: Option<(ProfileType, String)>,
    confirm_clear_logs: bool,
    history_error: Option<String>,
    max_file_mb: u64,
    show_password: bool,
    needs_history_refresh: bool,
}

impl GuiApp {
    fn new(paths: AppPaths, config: ClientConfig, no_proxy: bool) -> anyhow::Result<Self> {
        let max_file_mb = (config.sync.max_file_bytes / (1024 * 1024)).max(1);
        #[cfg(not(windows))]
        let controller = DesktopController::new(paths.clone(), no_proxy)?;
        Ok(Self {
            paths,
            config,
            max_file_mb,
            #[cfg(windows)]
            state: DesktopState::default(),
            #[cfg(not(windows))]
            state: controller.state.clone(),
            #[cfg(windows)]
            updates: connect_viewer(),
            #[cfg(not(windows))]
            controller,
            #[cfg(not(windows))]
            tray: None,
            #[cfg(not(windows))]
            tray_initialized: false,
            #[cfg(not(windows))]
            allow_close: false,
            tab: Tab::Overview,
            settings_page: SettingsPage::Remote,
            connecting_since: None,
            pending_since: None,
            settings_feedback: None,
            settings_task: None,
            no_proxy,
            history: None,
            records: Vec::new(),
            filter_page: 1,
            filter_search: String::new(),
            filter_types: ProfileTypeFilter::ALL,
            filter_starred: false,
            filter_untagged: false,
            filter_show_deleted: false,
            selected: None,
            edit_title: String::new(),
            edit_tags: String::new(),
            confirm_delete: None,
            confirm_clear_logs: false,
            history_error: None,
            show_password: false,
            needs_history_refresh: true,
        })
    }

    fn action(&mut self, action: DesktopAction) {
        #[cfg(not(windows))]
        self.controller.handle(action);
        #[cfg(windows)]
        {
            use std::io::Write;
            let mut pipe = std::io::stdout().lock();
            let result = serde_json::to_writer(&mut pipe, &action)
                .map_err(std::io::Error::other)
                .and_then(|_| pipe.write_all(b"\n"))
                .and_then(|_| pipe.flush());
            if result.is_err() {
                self.disconnected();
            }
        }
    }

    #[cfg(windows)]
    fn disconnected(&mut self) {
        self.set_state(DesktopState {
            status: Connection::Failed,
            connection_error: Some("后台已断开。请关闭窗口后重新启动剪贴板同步。".into()),
            ..Default::default()
        });
    }

    fn set_state(&mut self, state: DesktopState) {
        if state.status != self.state.status {
            self.connecting_since = (state.status == Connection::Connecting).then(Instant::now);
        }
        if state.pending != self.state.pending {
            self.pending_since = state.pending.then(Instant::now);
        }
        self.needs_history_refresh |= state.history_revision != self.state.history_revision;
        self.state = state;
    }

    fn log(&mut self, message: impl Into<String>) {
        self.action(DesktopAction::Log(message.into()));
    }

    fn start_sync(&mut self) {
        self.config.sync.max_file_bytes = self.max_file_mb.saturating_mul(1024 * 1024);
        if let Err(error) = self
            .config
            .validate()
            .and_then(|_| self.config.save(&self.paths))
        {
            let text = format!("无法启动同步：{error}。请检查设置后重试。");
            self.log(&text);
            self.state.feedback = Some(Feedback { text, error: true });
            return;
        }
        self.action(DesktopAction::Start);
    }

    fn stop_sync(&mut self) {
        self.action(DesktopAction::Stop);
    }

    fn running(&self) -> bool {
        self.state.running
    }

    fn command_unavailable(&self) -> Option<&'static str> {
        self.state.command_unavailable()
    }

    fn send_command(&mut self, command: EngineCommand) {
        self.action(DesktopAction::Command(command));
    }

    fn refresh_history(&mut self) {
        self.needs_history_refresh = false;
        if self.history.is_none() {
            match ClientHistoryStore::open(&self.paths.database_path, &self.paths.history_dir) {
                Ok(store) => self.history = Some(store),
                Err(error) => {
                    self.log(format!("无法打开本地历史库：{error:#}"));
                    self.history_error = Some("无法打开本地历史库，请检查数据目录后刷新。".into());
                    return;
                }
            }
        }
        let Some(store) = &self.history else { return };
        let query = HistoryQueryDto {
            only_untagged: self.filter_untagged,
            page: self.filter_page,
            types: self.filter_types,
            search_text: if self.filter_search.trim().is_empty() {
                None
            } else {
                Some(self.filter_search.clone())
            },
            starred: if self.filter_starred {
                Some(true)
            } else {
                None
            },
            sort_by_last_accessed: true,
            ..Default::default()
        };
        match store.list(&query) {
            Ok(mut records) => {
                if !self.filter_show_deleted {
                    records.retain(|record| !record.is_deleted);
                }
                self.records = records;
                self.history_error = None;
            }
            Err(error) => {
                let message = format!("无法读取历史记录：{error:#}。请检查数据目录后刷新。");
                self.log(&message);
                self.history_error = Some(message);
            }
        }
    }

    fn selected_record(&self) -> Option<LocalRecord> {
        let (profile_type, hash) = self.selected.as_ref()?;
        self.records
            .iter()
            .find(|record| record.profile_type == *profile_type && record.hash == *hash)
            .cloned()
    }

    fn apply_history_update(
        &mut self,
        profile_type: ProfileType,
        hash: &str,
        update: HistoryRecordUpdateDto,
    ) {
        let Some(store) = &self.history else {
            return;
        };
        match store.mark_dirty(update, profile_type, hash) {
            Ok(Some(record)) => {
                self.log(format!(
                    "已更新{}记录：{}（本地版本 {}）",
                    profile_label(record.profile_type),
                    record.hash,
                    record.version
                ));
                self.needs_history_refresh = true;
                if self
                    .state
                    .active_server
                    .as_ref()
                    .is_some_and(|remote| remote.history_sync)
                    && self.command_unavailable().is_none()
                {
                    self.send_command(EngineCommand::SyncHistory);
                }
            }
            Ok(None) => self.history_error = Some("这条历史记录已不存在，请刷新列表。".into()),
            Err(error) => self.history_error = Some(format!("无法更新历史记录：{error:#}")),
        }
    }

    fn ui_top(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("剪贴板同步").size(15.0).strong());
            ui.add_space(16.0);
            for (tab, label) in [
                (Tab::Overview, "同步概览"),
                (Tab::Settings, "设置"),
                (Tab::History, "历史"),
                (Tab::Logs, "日志"),
            ] {
                ui.selectable_value(&mut self.tab, tab, label);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (server, kind) = self
                    .state
                    .active_server
                    .as_ref()
                    .map(|remote| (remote.address.as_str(), remote.kind))
                    .unwrap_or_else(|| {
                        (display_server(&self.config), self.config.server.server_type)
                    });
                let max_width = ui.available_width().min(420.0);
                ui.add_sized(
                    [max_width, 28.0],
                    egui::Label::new(egui::RichText::new(format!("远端 · {server}")).color(MUTED))
                        .truncate(),
                )
                .on_hover_text(format!("{}：{server}", server_type_label(kind)));
            });
        });
    }

    fn ui_status(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if self.tab != Tab::Overview {
                status_dot(ui, status_color(self.state.status));
                ui.label(self.state.status.label());
            } else if let Some(remote) = &self.state.active_server
                && self.running()
            {
                let state = |enabled| if enabled { "开启" } else { "关闭" };
                ui.colored_label(
                    MUTED,
                    format!(
                        "自动上传：{}　·　自动拉取：{}",
                        state(remote.auto_upload),
                        state(remote.auto_pull)
                    ),
                );
            } else {
                ui.colored_label(MUTED, "自动剪贴板同步未运行");
            }
            if let Some(started) = self.pending_since
                && started.elapsed() >= Duration::from_millis(150)
            {
                ui.separator();
                ui.add(egui::Spinner::new().size(16.0));
                ui.label("正在执行操作");
            }
        });
    }

    fn ui_overview(&mut self, ui: &mut egui::Ui) {
        page_title(ui, "同步概览");
        ui.add_space(16.0);
        section().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("当前剪贴板").size(15.0).strong());
                ui.add_space(8.0);
                status_dot(ui, status_color(self.state.status));
                ui.label(
                    egui::RichText::new(self.state.status.label())
                        .color(status_color(self.state.status)),
                );
                if self
                    .connecting_since
                    .is_some_and(|start| start.elapsed() >= Duration::from_millis(150))
                {
                    ui.add(egui::Spinner::new().size(16.0));
                }
            });
            if let Some(error) = self.state.connection_error.as_deref() {
                ui.add_space(8.0);
                ui.colored_label(DANGER, error);
            } else if !self.running() && !self.config.server.is_configured() {
                ui.add_space(8.0);
                ui.colored_label(MUTED, "尚未配置远端。添加服务器后即可在设备间同步。");
            }
            ui.add_space(16.0);

            let reason = self.command_unavailable();
            ui.horizontal_wrapped(|ui| {
                if self.state.status == Connection::Connecting {
                    if ui.button("取消连接").clicked() {
                        self.stop_sync();
                    }
                } else if self.running() {
                    if ui
                        .add_enabled(reason.is_none(), primary("立即同步"))
                        .on_disabled_hover_text(reason.unwrap_or_default())
                        .on_hover_text(
                            if self
                                .state
                                .active_server
                                .as_ref()
                                .is_some_and(|remote| remote.history_sync)
                            {
                                "同步剪贴板，同时同步历史记录"
                            } else {
                                "只同步当前剪贴板"
                            },
                        )
                        .clicked()
                    {
                        self.send_command(EngineCommand::SyncNow);
                    }
                } else if !self.config.server.is_configured() {
                    if ui.add(primary("配置远端")).clicked() {
                        self.settings_page = SettingsPage::Remote;
                        self.tab = Tab::Settings;
                    }
                } else if ui
                    .add_enabled(self.settings_task.is_none(), primary("启动同步"))
                    .clicked()
                {
                    self.start_sync();
                }

                for (label, command) in [
                    ("上传本机剪贴板", EngineCommand::PushClipboard),
                    ("拉取远端剪贴板", EngineCommand::PullRemote),
                ] {
                    if ui
                        .add_enabled(reason.is_none(), egui::Button::new(label))
                        .on_disabled_hover_text(reason.unwrap_or_default())
                        .clicked()
                    {
                        self.send_command(command);
                    }
                }
                if self.running()
                    && self.state.status != Connection::Connecting
                    && ui.button("停止同步").clicked()
                {
                    self.stop_sync();
                }
            });
            if let Some(feedback) = &self.state.feedback {
                ui.add_space(8.0);
                show_feedback(ui, feedback);
            }
        });

        ui.add_space(24.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("最近传输").size(15.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("查看日志").clicked() {
                    self.tab = Tab::Logs;
                }
            });
        });
        ui.separator();
        if self.state.transfers.is_empty() {
            ui.add_space(16.0);
            ui.colored_label(MUTED, "本次运行还没有传输记录。");
        }
        for (time, direction, profile_type) in &self.state.transfers {
            ui.horizontal(|ui| {
                ui.set_min_height(32.0);
                ui.monospace(time);
                ui.add_space(16.0);
                ui.label(direction.as_str());
                ui.colored_label(MUTED, profile_label(*profile_type));
            });
            ui.separator();
        }
    }

    fn run_settings_task(
        &mut self,
        ctx: &egui::Context,
        label: &'static str,
        work: impl FnOnce() -> Feedback + Send + 'static,
    ) {
        self.settings_feedback = None;
        let (tx, rx) = mpsc::channel();
        let repaint = ctx.clone();
        match std::thread::Builder::new().spawn(move || {
            let _ = tx.send(work());
            repaint.request_repaint();
        }) {
            Ok(_) => self.settings_task = Some((label, rx)),
            Err(error) => {
                self.settings_feedback = Some(Feedback {
                    text: format!("无法启动设置任务：{error}"),
                    error: true,
                });
            }
        }
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        page_title(ui, "设置");
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.settings_page, SettingsPage::Remote, "远端连接");
            ui.selectable_value(&mut self.settings_page, SettingsPage::Sync, "同步偏好");
        });
        ui.add_space(12.0);
        egui::Panel::bottom("settings_actions")
            .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(0, 12)))
            .show(ui, |ui| {
                if let Some((label, _)) = &self.settings_task {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(*label);
                    });
                    ui.add_space(8.0);
                } else if let Some(feedback) = self.settings_feedback.as_ref() {
                    show_feedback(ui, feedback);
                    ui.add_space(8.0);
                }
                ui.horizontal_wrapped(|ui| {
                    let idle = self.settings_task.is_none();
                    if ui.add_enabled(idle, primary("保存配置")).clicked() {
                        self.config.sync.max_file_bytes =
                            self.max_file_mb.saturating_mul(1024 * 1024);
                        let (config, paths) = (self.config.clone(), self.paths.clone());
                        self.run_settings_task(ui.ctx(), "正在保存配置…", move || {
                            save_settings(config, paths)
                        });
                    }
                    if self.settings_page == SettingsPage::Remote
                        && ui
                            .add_enabled(idle, egui::Button::new("测试连接"))
                            .on_hover_text("使用当前填写的配置，不保存或启动同步")
                            .clicked()
                    {
                        let (config, no_proxy) = (self.config.clone(), self.no_proxy);
                        self.run_settings_task(ui.ctx(), "正在测试连接…", move || {
                            match test_remote_connection(&config, no_proxy) {
                                Ok(()) => Feedback {
                                    text: "连接测试通过。未保存配置，也未启动同步。".into(),
                                    error: false,
                                },
                                Err(error) => Feedback {
                                    text: format!("连接测试失败：{error}"),
                                    error: true,
                                },
                            }
                        });
                    }
                    if ui
                        .add_enabled(idle, egui::Button::new("重新读取配置"))
                        .on_hover_text("放弃尚未保存的修改")
                        .clicked()
                    {
                        self.settings_feedback = Some(match ClientConfig::load(&self.paths) {
                            Ok(config) => {
                                self.max_file_mb =
                                    (config.sync.max_file_bytes / (1024 * 1024)).max(1);
                                self.config = config;
                                Feedback {
                                    text: "已重新读取配置".into(),
                                    error: false,
                                }
                            }
                            Err(error) => Feedback {
                                text: format!("无法读取配置：{error}。请检查数据目录。"),
                                error: true,
                            },
                        });
                    }
                    if ui.button("打开数据目录").clicked() {
                        let command = if cfg!(windows) {
                            "explorer"
                        } else if cfg!(target_os = "macos") {
                            "open"
                        } else {
                            "xdg-open"
                        };
                        if let Err(error) = std::process::Command::new(command)
                            .arg(&self.paths.root)
                            .spawn()
                        {
                            self.settings_feedback = Some(Feedback {
                                text: format!("无法打开数据目录：{error}"),
                                error: true,
                            });
                        }
                    }
                });
            });

        egui::ScrollArea::vertical()
            .id_salt(self.settings_page as u8)
            .show(ui, |ui| {
                if self.settings_task.is_some() {
                    ui.disable();
                }
                ui.set_max_width(580.0);
                ui.spacing_mut().item_spacing.y = 8.0;
                match self.settings_page {
                    SettingsPage::Remote => {
                        ui.strong("服务器类型");
                        egui::ComboBox::from_id_salt("server_type")
                            .selected_text(server_type_label(self.config.server.server_type))
                            .show_ui(ui, |ui| {
                                for server_type in
                                    [ServerType::Official, ServerType::Webdav, ServerType::S3]
                                {
                                    ui.selectable_value(
                                        &mut self.config.server.server_type,
                                        server_type,
                                        server_type_label(server_type),
                                    );
                                }
                            });
                        form_text(
                            ui,
                            "服务器地址",
                            &mut self.config.server.server_address,
                            false,
                        );
                        form_text(ui, "用户名", &mut self.config.server.user_name, false);
                        form_text(
                            ui,
                            "密码",
                            &mut self.config.server.password,
                            !self.show_password,
                        );
                        ui.checkbox(&mut self.show_password, "显示密码");
                        if self.config.server.server_type == ServerType::S3 {
                            form_text(ui, "S3 存储桶", &mut self.config.server.s3_bucket, false);
                            form_text(ui, "S3 区域", &mut self.config.server.s3_region, false);
                            form_text(
                                ui,
                                "S3 对象前缀",
                                &mut self.config.server.s3_object_prefix,
                                false,
                            );
                            ui.checkbox(
                                &mut self.config.server.s3_force_path_style,
                                "使用路径样式",
                            );
                        }
                        ui.separator();
                        ui.checkbox(&mut self.config.sync.use_system_proxy, "使用系统代理");
                        ui.checkbox(
                            &mut self.config.sync.ignore_certificate_errors,
                            "忽略证书错误",
                        );
                    }
                    SettingsPage::Sync => {
                        ui.strong("同步方向");
                        ui.checkbox(&mut self.config.sync.sync_switch_on, "自动同步剪贴板");
                        ui.checkbox(&mut self.config.sync.history_sync_on, "自动同步历史记录")
                            .on_hover_text(
                                "关闭后不批量同步历史，当前剪贴板同步和本地记录仍可用。",
                            );
                        ui.checkbox(&mut self.config.sync.push_switch_on, "上传本机剪贴板");
                        ui.checkbox(&mut self.config.sync.pull_switch_on, "拉取远端剪贴板");
                        ui.checkbox(&mut self.config.sync.do_not_upload_when_cut, "剪切时不上传");
                        ui.separator();
                        ui.strong("同步频率与大小");
                        ui.horizontal(|ui| {
                            ui.label("轮询间隔");
                            ui.add(
                                egui::DragValue::new(&mut self.config.sync.interval_seconds)
                                    .range(1..=3600)
                                    .suffix(" 秒"),
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.label("内容大小上限");
                            ui.add(
                                egui::DragValue::new(&mut self.max_file_mb)
                                    .range(1..=4096)
                                    .suffix(" MB"),
                            );
                        });
                        ui.separator();
                        ui.strong("桌面行为");
                        ui.checkbox(&mut self.config.sync.start_at_login, "登录时启动");
                        ui.checkbox(&mut self.config.sync.notify_on_downloaded, "拉取后显示通知");
                        ui.checkbox(
                            &mut self.config.sync.notify_on_manual_upload,
                            "手动上传后显示通知",
                        );
                    }
                }
            });
    }

    fn ui_history(&mut self, ui: &mut egui::Ui) {
        page_title(ui, "剪贴板历史");
        ui.add_space(12.0);
        ui.horizontal_wrapped(|ui| {
            let search = ui.label("搜索");
            let mut changed = ui
                .add(egui::TextEdit::singleline(&mut self.filter_search).desired_width(160.0))
                .labelled_by(search.id)
                .changed();
            ui.menu_button("内容类型", |ui| {
                if ui.button("选择全部").clicked() {
                    self.filter_types = ProfileTypeFilter::ALL;
                    changed = true;
                }
                for profile_type in [
                    ProfileType::Text,
                    ProfileType::Image,
                    ProfileType::File,
                    ProfileType::Group,
                ] {
                    let mut shown = self.filter_types.contains(profile_type);
                    if ui
                        .checkbox(&mut shown, profile_label(profile_type))
                        .changed()
                    {
                        self.filter_types.0 ^= profile_type.bit();
                        changed = true;
                    }
                }
            })
            .response
            .on_hover_text(
                self.filter_types
                    .included_types()
                    .into_iter()
                    .map(profile_label)
                    .collect::<Vec<_>>()
                    .join("、"),
            );
            changed |= ui.checkbox(&mut self.filter_starred, "仅星标").changed();
            changed |= ui.checkbox(&mut self.filter_untagged, "仅无标签").changed();
            changed |= ui
                .checkbox(&mut self.filter_show_deleted, "显示已删除")
                .changed();
            if changed {
                self.filter_page = 1;
                self.needs_history_refresh = true;
            }
            if ui.button("刷新列表").clicked() {
                self.needs_history_refresh = true;
            }
            if ui
                .add_enabled(self.filter_page > 1, egui::Button::new("上一页"))
                .on_disabled_hover_text("已是第一页")
                .clicked()
            {
                self.filter_page -= 1;
                self.needs_history_refresh = true;
            }
            ui.label(format!("第 {} 页", self.filter_page));
            if ui.button("下一页").clicked() {
                self.filter_page = self.filter_page.saturating_add(1);
                self.needs_history_refresh = true;
            }
        });
        if let Some(error) = &self.history_error {
            ui.colored_label(DANGER, error);
        }
        ui.add_space(8.0);
        ui.separator();
        ui.horizontal(|ui| {
            ui.add_sized([96.0, 28.0], egui::Label::new("类型"));
            ui.label("内容、标签与状态");
        });
        ui.separator();

        let mut selection = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            if self.records.is_empty() && self.history_error.is_none() {
                ui.add_space(16.0);
                ui.colored_label(
                    MUTED,
                    "没有匹配的记录。可调整筛选条件，或复制一段内容后刷新。",
                );
            }
            for record in &self.records {
                ui.push_id((&record.hash, record.profile_type), |ui| {
                    ui.horizontal(|ui| {
                        ui.add_sized(
                            [96.0, 32.0],
                            egui::Label::new(profile_label(record.profile_type)),
                        );
                        let text = record
                            .title
                            .as_deref()
                            .filter(|title| !title.is_empty())
                            .unwrap_or(&record.text);
                        let mut title = if text.is_empty() {
                            profile_label(record.profile_type).into()
                        } else {
                            text.replace(['\r', '\n'], " ")
                        };
                        if let Some(tags) = &record.tags
                            && !tags.is_empty()
                        {
                            title.push_str(&format!(" · {}", tags.join("、")));
                        }
                        if record.starred {
                            title.push_str(" · 星标");
                        }
                        if record.pinned {
                            title.push_str(" · 已置顶");
                        }
                        if record.is_deleted {
                            title.push_str(" · 已删除");
                        }
                        if ui
                            .add(
                                egui::Button::new(title.as_str())
                                    .truncate()
                                    .min_size(egui::vec2(28.0, 32.0))
                                    .frame_when_inactive(false),
                            )
                            .on_hover_text(title.chars().take(320).collect::<String>())
                            .clicked()
                        {
                            selection = Some((
                                record.profile_type,
                                record.hash.clone(),
                                record.title.clone(),
                                record.tags.clone(),
                            ));
                        }
                    });
                });
                ui.separator();
            }
        });
        if let Some((profile_type, hash, title, tags)) = selection {
            self.selected = Some((profile_type, hash));
            self.edit_title = title.unwrap_or_default();
            self.edit_tags = tags.map(|tags| tags.join("，")).unwrap_or_default();
            self.history_error = None;
        }
    }

    fn ui_history_detail(&mut self, ctx: &egui::Context) {
        let Some(record) = self.selected_record() else {
            return;
        };
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("history_detail")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.heading("编辑历史记录");
            ui.label(format!(
                "{} · 版本 {}",
                profile_label(record.profile_type),
                record.version
            ));
            ui.add_space(8.0);
            form_text(ui, "标题", &mut self.edit_title, false);
            form_text(ui, "标签（用逗号分隔）", &mut self.edit_tags, false);
            ui.add_space(8.0);
            if let Some(error) = &self.history_error {
                ui.colored_label(DANGER, error);
            }
            ui.horizontal_wrapped(|ui| {
                let mut update = None;
                if ui.add(primary("保存更改")).clicked() {
                    let tags = self
                        .edit_tags
                        .split([',', '，'])
                        .map(str::trim)
                        .filter(|tag| !tag.is_empty())
                        .map(ToString::to_string)
                        .collect();
                    update = Some(HistoryRecordUpdateDto {
                        title: Some(self.edit_title.clone()),
                        tags: Some(tags),
                        ..Default::default()
                    });
                }
                if ui
                    .button(if record.starred {
                        "取消星标"
                    } else {
                        "添加星标"
                    })
                    .clicked()
                {
                    update = Some(HistoryRecordUpdateDto {
                        starred: Some(!record.starred),
                        ..Default::default()
                    });
                }
                if ui
                    .button(if record.pinned {
                        "取消置顶"
                    } else {
                        "置顶记录"
                    })
                    .clicked()
                {
                    update = Some(HistoryRecordUpdateDto {
                        pinned: Some(!record.pinned),
                        ..Default::default()
                    });
                }
                if let Some(update) = update {
                    self.apply_history_update(record.profile_type, &record.hash, update);
                    close = self.history_error.is_none();
                }
            });
            ui.horizontal_wrapped(|ui| {
                if record.is_deleted {
                    if ui.button("恢复记录").clicked() {
                        self.apply_history_update(
                            record.profile_type,
                            &record.hash,
                            HistoryRecordUpdateDto {
                                is_delete: Some(false),
                                ..Default::default()
                            },
                        );
                        close = self.history_error.is_none();
                    }
                } else if ui
                    .button(egui::RichText::new("删除记录").color(DANGER))
                    .clicked()
                {
                    self.confirm_delete = Some((record.profile_type, record.hash.clone()));
                    close = true;
                }
                if ui.button("关闭详情").clicked() {
                    close = true;
                }
            });
        });
        if close || modal.should_close() {
            self.selected = None;
        }
    }

    fn ui_logs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            page_title(ui, "运行日志");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(
                        !self.state.logs.is_empty(),
                        egui::Button::new("清空日志视图"),
                    )
                    .on_disabled_hover_text("当前没有日志")
                    .clicked()
                {
                    self.confirm_clear_logs = true;
                }
            });
        });
        ui.add_space(8.0);
        ui.separator();
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if self.state.logs.is_empty() {
                    ui.add_space(16.0);
                    ui.colored_label(MUTED, "当前没有日志。新的运行事件会显示在这里。");
                }
                for line in &self.state.logs {
                    ui.monospace(line);
                }
            });
    }
}

const CANVAS: egui::Color32 = egui::Color32::from_rgb(11, 18, 32);
const PANEL: egui::Color32 = egui::Color32::from_rgb(16, 24, 36);
const SURFACE: egui::Color32 = egui::Color32::from_rgb(20, 31, 45);
const HOVER: egui::Color32 = egui::Color32::from_rgb(26, 37, 55);
const LINE: egui::Color32 = egui::Color32::from_rgb(37, 50, 68);
const TEXT: egui::Color32 = egui::Color32::from_rgb(221, 235, 255);
const MUTED: egui::Color32 = egui::Color32::from_rgb(143, 166, 191);
const CONTROL_LINE: egui::Color32 = egui::Color32::from_rgb(95, 112, 132);
const PRIMARY: egui::Color32 = egui::Color32::from_rgb(59, 130, 246);
const SUCCESS: egui::Color32 = egui::Color32::from_rgb(16, 185, 129);
const WARNING: egui::Color32 = egui::Color32::from_rgb(245, 158, 11);
const DANGER: egui::Color32 = egui::Color32::from_rgb(248, 113, 113);

fn install_theme(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.global_style_mut(|style| {
        use egui::{FontFamily, FontId, Stroke, TextStyle};
        style.text_styles = [
            (
                TextStyle::Small,
                FontId::new(12.0, FontFamily::Proportional),
            ),
            (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
            (
                TextStyle::Button,
                FontId::new(13.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Monospace,
                FontId::new(12.0, FontFamily::Monospace),
            ),
            (
                TextStyle::Heading,
                FontId::new(20.0, FontFamily::Proportional),
            ),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(10.0, 4.0);
        style.spacing.interact_size = egui::vec2(28.0, 32.0);
        style.animation_time = 0.12;
        let v = &mut style.visuals;
        v.panel_fill = CANVAS;
        v.window_fill = PANEL;
        v.window_corner_radius = 12.into();
        v.extreme_bg_color = CANVAS;
        v.faint_bg_color = SURFACE;
        v.selection.bg_fill = egui::Color32::from_rgb(21, 37, 61);
        v.selection.stroke = Stroke::new(1.0, TEXT);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        for (widget, fill, stroke) in [
            (
                &mut v.widgets.inactive,
                SURFACE,
                Stroke::new(1.0, CONTROL_LINE),
            ),
            (&mut v.widgets.hovered, HOVER, Stroke::new(1.0, MUTED)),
            (&mut v.widgets.active, HOVER, Stroke::new(2.0, PRIMARY)),
            (&mut v.widgets.open, SURFACE, Stroke::new(1.0, PRIMARY)),
        ] {
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.bg_stroke = stroke;
            widget.fg_stroke = Stroke::new(1.0, TEXT);
            widget.corner_radius = 5.into();
            widget.expansion = 0.0;
        }
    });
}

fn page_title(ui: &mut egui::Ui, title: &str) {
    ui.label(egui::RichText::new(title).heading().strong());
}

fn section() -> egui::Frame {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(egui::Stroke::new(1.0, LINE))
        .inner_margin(20)
        .corner_radius(10)
}

fn primary(label: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(label).color(CANVAS).strong()).fill(PRIMARY)
}

fn status_dot(ui: &mut egui::Ui, color: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

fn save_settings(config: ClientConfig, paths: AppPaths) -> Feedback {
    if let Err(error) = config.validate().and_then(|_| config.save(&paths)) {
        return Feedback {
            text: format!("无法保存配置：{error}。请检查设置后重试。"),
            error: true,
        };
    }
    match set_autostart(
        config.sync.start_at_login,
        &paths.root,
        AutostartTarget::Desktop,
    ) {
        Ok(()) => Feedback {
            text: "已保存配置。重新启动同步后生效。".into(),
            error: false,
        },
        Err(error) => Feedback {
            text: format!("配置已保存，但开机启动设置失败：{error}。请检查系统权限后重试。"),
            error: true,
        },
    }
}

fn test_remote_connection(config: &ClientConfig, no_proxy: bool) -> anyhow::Result<()> {
    anyhow::ensure!(config.server.is_configured(), "请先填写服务端地址");
    config.validate()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let client = RemoteClient::new(
            &config.server,
            no_proxy || !config.sync.use_system_proxy,
            config.sync.timeout_seconds,
            config.sync.ignore_certificate_errors,
        )
        .await?;
        client.test_connection().await.map_err(|error| match error {
            ClientApiError::Http { status: 401, .. } => {
                anyhow::anyhow!("认证失败（HTTP 401），请检查账号和密码")
            }
            ClientApiError::Http { status: 403, .. } => {
                anyhow::anyhow!("访问被拒绝（HTTP 403），请检查凭证和访问权限")
            }
            ClientApiError::Http { status, .. } => {
                anyhow::anyhow!("服务端返回 HTTP {status}，请检查地址和服务端类型")
            }
            ClientApiError::Network(error) if error.is_timeout() => anyhow::anyhow!("请求超时"),
            ClientApiError::Network(error) => anyhow::anyhow!("{}", error.without_url()),
            error => anyhow::Error::new(error),
        })
    })
}

fn form_text(ui: &mut egui::Ui, label: &str, value: &mut String, password: bool) {
    let label = ui.label(egui::RichText::new(label).color(MUTED));
    ui.add(
        egui::TextEdit::singleline(value)
            .desired_width(420.0)
            .password(password),
    )
    .labelled_by(label.id);
}

fn show_feedback(ui: &mut egui::Ui, feedback: &Feedback) {
    ui.colored_label(
        if feedback.error { DANGER } else { SUCCESS },
        &feedback.text,
    );
}

fn server_type_label(kind: ServerType) -> &'static str {
    match kind {
        ServerType::Official => "官方兼容服务端",
        ServerType::Webdav => "WebDAV 存储",
        ServerType::S3 => "S3 对象存储",
    }
}

fn status_color(status: Connection) -> egui::Color32 {
    match status {
        Connection::Ready | Connection::Realtime => SUCCESS,
        Connection::Connecting | Connection::Polling => WARNING,
        Connection::Failed => DANGER,
        Connection::Stopped => MUTED,
    }
}

fn show_window(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
}

fn confirmation(ctx: &egui::Context, title: &str, consequence: &str, action: &str) -> Option<bool> {
    let modal_id = egui::Id::unique(title);
    let focus_id = egui::Id::unique((title, "initial_focus"));
    let modal = egui::Modal::new(modal_id).show(ctx, |ui| {
        ui.set_width(360.0);
        ui.heading(title);
        ui.label(consequence);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let cancel = ui.button("取消");
            let first_frame =
                ui.data_mut(|data| !*data.get_temp_mut_or_insert_with(focus_id, || false));
            if first_frame {
                cancel.request_focus();
                ui.data_mut(|data| data.insert_temp(focus_id, true));
            }
            if cancel.clicked() {
                Some(false)
            } else if ui
                .add(
                    egui::Button::new(egui::RichText::new(action).color(CANVAS).strong())
                        .fill(DANGER),
                )
                .clicked()
            {
                Some(true)
            } else {
                None
            }
        })
        .inner
    });
    let result = modal
        .inner
        .or_else(|| modal.should_close().then_some(false));
    if result.is_some() {
        ctx.data_mut(|data| data.remove::<bool>(focus_id));
    }
    result
}

fn display_server(config: &ClientConfig) -> &str {
    if config.server.is_configured() {
        &config.server.server_address
    } else {
        "未配置"
    }
}

fn install_fonts(ctx: &egui::Context) {
    // 优先使用系统 TTF；TTC 在部分字体后端不可靠，因此不作为首选。
    let candidates = if cfg!(windows) {
        vec![
            r"C:\Windows\Fonts\Deng.ttf",
            r"C:\Windows\Fonts\simhei.ttf",
            r"C:\Windows\Fonts\simsunb.ttf",
        ]
    } else if cfg!(target_os = "macos") {
        vec![
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            "/System/Library/Fonts/STHeiti Light.ttc",
        ]
    } else {
        vec![
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        ]
    };
    let Some(bytes) = candidates.iter().find_map(|path| std::fs::read(path).ok()) else {
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "cjk".to_string(),
        std::sync::Arc::new(egui::FontData::from_owned(bytes)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        if let Some(list) = fonts.families.get_mut(&family) {
            list.push("cjk".to_string());
        }
    }
    ctx.set_fonts(fonts);
}

impl eframe::App for GuiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let bar = |padding| {
            egui::Frame::new()
                .fill(PANEL)
                .inner_margin(egui::Margin::symmetric(16, padding))
                .stroke(egui::Stroke::new(1.0, LINE))
        };
        egui::Panel::top("top_panel")
            .frame(bar(10))
            .show(ui, |ui| self.ui_top(ui));
        egui::Panel::bottom("status_panel")
            .frame(bar(6))
            .show(ui, |ui| self.ui_status(ui));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(CANVAS).inner_margin(24))
            .show(ui, |ui| match self.tab {
                Tab::Overview => {
                    egui::ScrollArea::vertical().show(ui, |ui| self.ui_overview(ui));
                }
                Tab::History => {
                    if self.needs_history_refresh {
                        self.refresh_history();
                    }
                    self.ui_history(ui);
                }
                Tab::Settings => self.ui_settings(ui),
                Tab::Logs => self.ui_logs(ui),
            });
        if let Some((profile_type, hash)) = &self.confirm_delete {
            if let Some(confirmed) = confirmation(
                ui.ctx(),
                "删除这条历史记录",
                if self.config.sync.history_sync_on {
                    "开启历史同步时，删除会同步给其他设备。可从已删除列表恢复。"
                } else {
                    "关闭历史同步时，仅删除本地记录。可从已删除列表恢复。"
                },
                "删除记录",
            ) {
                if confirmed {
                    self.apply_history_update(
                        *profile_type,
                        &hash.clone(),
                        HistoryRecordUpdateDto {
                            is_delete: Some(true),
                            ..Default::default()
                        },
                    );
                }
                self.confirm_delete = None;
            }
        } else if self.confirm_clear_logs {
            if let Some(confirmed) = confirmation(
                ui.ctx(),
                "清空日志视图",
                "清空本次运行已显示的日志，不影响同步或历史记录。",
                "清空日志",
            ) {
                if confirmed {
                    self.action(DesktopAction::ClearLogs);
                }
                self.confirm_clear_logs = false;
            }
        } else if self.selected.is_some() {
            self.ui_history_detail(ui.ctx());
        }
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(Duration::from_millis(250));
        if let Some((_, result)) = &self.settings_task {
            let feedback = match result.try_recv() {
                Ok(feedback) => Some(feedback),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Feedback {
                    text: "设置任务异常结束。".into(),
                    error: true,
                }),
            };
            if let Some(feedback) = feedback {
                self.settings_task = None;
                self.settings_feedback = Some(feedback);
            }
        }
        #[cfg(windows)]
        loop {
            match self.updates.try_recv() {
                Ok(update) => {
                    self.set_state(update.state);
                    if update.focus {
                        show_window(ctx);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.disconnected();
                    break;
                }
            }
        }
        #[cfg(not(windows))]
        {
            self.controller.tick();
            if self.state.revision != self.controller.state.revision {
                self.set_state(self.controller.state.clone());
            }
            if !self.tray_initialized {
                self.tray_initialized = true;
                match DesktopTray::new() {
                    Ok(tray) => self.tray = Some(tray),
                    Err(error) => self.log(format!("无法创建系统托盘：{error:#}")),
                }
            }
            if let Some(tray) = &self.tray {
                for action in tray.actions() {
                    match action {
                        TrayAction::Show => show_window(ctx),
                        TrayAction::Start => self.action(DesktopAction::Start),
                        TrayAction::Stop => self.stop_sync(),
                        TrayAction::Exit => {
                            self.allow_close = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                }
            }
            if ctx.input(|input| input.viewport().close_requested())
                && !self.allow_close
                && self.tray.is_some()
            {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
        }
    }
}

#[cfg(all(test, feature = "server"))]
mod connection_tests {
    use super::*;
    use axum::Router;
    use axum::http::{HeaderMap, Method, StatusCode, header};
    use axum::routing::any;

    #[tokio::test]
    async fn connection_test_checks_current_credentials_without_writing_to_server() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut config = ClientConfig::default();
        config.server.server_address = format!("http://{}", listener.local_addr().unwrap());
        config.server.user_name = "user".into();
        config.server.password = "wrong".into();
        let app = Router::new().route(
            "/",
            any(|method: Method, headers: HeaderMap| async move {
                if method.as_str() != "PROPFIND" {
                    return StatusCode::METHOD_NOT_ALLOWED;
                }
                if headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    != Some("Basic dXNlcjpwYXNz")
                {
                    return StatusCode::UNAUTHORIZED;
                }
                StatusCode::MULTI_STATUS
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        tokio::task::spawn_blocking(move || {
            let error = test_remote_connection(&config, true).unwrap_err();
            assert!(error.to_string().contains("401"));
            config.server.password = "pass".into();
            test_remote_connection(&config, true).unwrap();
        })
        .await
        .unwrap();
        server.abort();
    }
}
