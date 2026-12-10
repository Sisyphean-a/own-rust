//! SyncClipboard 桌面图形界面（egui）。
//!
//! 提供连接状态、一次性同步、配置编辑和本地历史管理。后台引擎与 CLI 使用
//! 完全相同的协议和同步实现。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Duration;

use eframe::egui;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIcon, TrayIconBuilder, TrayIconEvent};

use syncclipboard::client::clipboard::create_clipboard;
use syncclipboard::client::config::{AppPaths, ClientConfig};
use syncclipboard::client::history::{ClientHistoryStore, LocalRecord};
use syncclipboard::client::sync::{ConnectOptions, EngineCommand, EngineEvent, SyncEngine};
use syncclipboard::core::model::{
    HistoryQueryDto, HistoryRecordUpdateDto, ProfileType, ProfileTypeFilter,
};

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let mut data_dir = None;
    let mut no_proxy = false;
    let mut smoke_test = false;
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--data-dir" => data_dir = arguments.next().map(PathBuf::from),
            "--no-proxy" => no_proxy = true,
            "--smoke-test" => smoke_test = true,
            _ => {}
        }
    }
    let paths = AppPaths::resolve(data_dir).expect("无法初始化客户端数据目录");
    let _instance = syncclipboard::client::platform::acquire_instance().expect("无法创建单实例锁");
    if _instance.is_none() {
        eprintln!("另一个 SyncClipboard 实例正在运行");
        return Ok(());
    }
    let config = ClientConfig::load(&paths).unwrap_or_default();
    if smoke_test {
        let store = ClientHistoryStore::open(&paths.database_path, &paths.history_dir)
            .expect("无法打开本地历史库");
        println!(
            "gui smoke ok: {} records, data={}",
            store.all().map(|records| records.len()).unwrap_or(0),
            paths.root.display()
        );
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 780.0])
            .with_min_inner_size([880.0, 560.0])
            .with_title("SyncClipboard"),
        ..Default::default()
    };
    eframe::run_native(
        "SyncClipboard",
        options,
        Box::new(move |cc| {
            install_fonts(&cc.egui_ctx);
            Ok(Box::new(GuiApp::new(paths, config, no_proxy)))
        }),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    History,
    Settings,
    Logs,
}

enum GuiMessage {
    Event(EngineEvent),
    Log(String),
}

struct GuiApp {
    paths: AppPaths,
    config: ClientConfig,
    no_proxy: bool,
    runtime: tokio::runtime::Runtime,
    tab: Tab,
    status: String,
    logs: VecDeque<String>,
    gui_tx: UnboundedSender<GuiMessage>,
    gui_rx: UnboundedReceiver<GuiMessage>,
    command_tx: Option<mpsc::Sender<EngineCommand>>,
    engine_task: Option<JoinHandle<()>>,
    builtin_task: Option<JoinHandle<()>>,
    history: Option<ClientHistoryStore>,
    records: Vec<LocalRecord>,
    filter_page: i32,
    filter_search: String,
    filter_types: String,
    filter_starred: bool,
    filter_untagged: bool,
    filter_show_deleted: bool,
    selected: Option<(ProfileType, String)>,
    edit_title: String,
    edit_tags: String,
    max_file_mb: u64,
    show_password: bool,
    needs_history_refresh: bool,
    tray: Option<TrayIcon>,
    tray_initialized: bool,
    tray_show_id: Option<MenuId>,
    tray_start_id: Option<MenuId>,
    tray_stop_id: Option<MenuId>,
    tray_exit_id: Option<MenuId>,
    allow_close: bool,
}

impl GuiApp {
    fn new(paths: AppPaths, config: ClientConfig, no_proxy: bool) -> Self {
        let (gui_tx, gui_rx) = mpsc::unbounded_channel();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .build()
            .expect("无法创建 Tokio 运行时");
        let history = ClientHistoryStore::open(&paths.database_path, &paths.history_dir)
            .map_err(|error| tracing::error!("无法打开本地历史库: {error:#}"))
            .ok();
        let max_file_mb = (config.sync.max_file_bytes / (1024 * 1024)).max(1);
        let mut app = Self {
            paths,
            config,
            no_proxy,
            runtime,
            tab: Tab::Overview,
            status: "Stopped".into(),
            logs: VecDeque::new(),
            gui_tx,
            gui_rx,
            command_tx: None,
            engine_task: None,
            builtin_task: None,
            history,
            records: Vec::new(),
            filter_page: 1,
            filter_search: String::new(),
            filter_types: "All".into(),
            filter_starred: false,
            filter_untagged: false,
            filter_show_deleted: false,
            selected: None,
            edit_title: String::new(),
            edit_tags: String::new(),
            max_file_mb,
            show_password: false,
            needs_history_refresh: true,
            tray: None,
            tray_initialized: false,
            tray_show_id: None,
            tray_start_id: None,
            tray_stop_id: None,
            tray_exit_id: None,
            allow_close: false,
        };
        app.log(format!("Data directory: {}", app.paths.root.display()));
        if app.config.sync.sync_switch_on || app.config.built_in_server.switch_on {
            app.start_sync();
        }
        app
    }

    fn log(&mut self, message: impl Into<String>) {
        let timestamp = chrono::Local::now().format("%H:%M:%S");
        self.logs
            .push_back(format!("[{timestamp}] {}", message.into()));
        while self.logs.len() > 500 {
            self.logs.pop_front();
        }
    }

    fn start_sync(&mut self) {
        self.stop_sync();
        self.config.sync.max_file_bytes = self.max_file_mb.saturating_mul(1024 * 1024);
        if let Err(error) = self.config.validate() {
            self.log(format!("Configuration error: {error}"));
            return;
        }
        if let Err(error) = self.config.save(&self.paths) {
            self.log(format!("Failed to save configuration: {error}"));
            return;
        }
        self.status = "Connecting…".into();

        if self.config.built_in_server.switch_on {
            match self.config.built_in_server.to_server_config(&self.paths) {
                Ok(server_config) => {
                    let sender = self.gui_tx.clone();
                    let task = self.runtime.spawn(async move {
                        if let Err(error) = syncclipboard::server::run(server_config).await {
                            let _ = sender.send(GuiMessage::Log(format!(
                                "Built-in server stopped: {error:#}"
                            )));
                        }
                    });
                    self.builtin_task = Some(task);
                    self.log(format!(
                        "Built-in server starting on port {}",
                        self.config.built_in_server.port
                    ));
                }
                Err(error) => self.log(format!("Built-in server configuration error: {error}")),
            }
        }

        if !self.config.server.is_configured() {
            if self.builtin_task.is_some() {
                self.status = "Built-in server only".into();
            } else {
                self.status = "Stopped".into();
                self.log(
                    "No server configured. Set a server address or enable the built-in server.",
                );
            }
            return;
        }

        let paths = self.paths.clone();
        let config = self.config.clone();
        let no_proxy = self.no_proxy || !config.sync.use_system_proxy;
        let sender = self.gui_tx.clone();
        let (command_tx, command_rx) = mpsc::channel(8);
        let task = self.runtime.spawn(async move {
            let options = ConnectOptions {
                paths,
                config,
                clipboard: create_clipboard(),
                no_proxy,
            };
            match SyncEngine::connect(options).await {
                Ok(mut engine) => {
                    let mut events = engine.subscribe();
                    let forward = sender.clone();
                    tokio::spawn(async move {
                        loop {
                            match events.recv().await {
                                Ok(event) => {
                                    if forward.send(GuiMessage::Event(event)).is_err() {
                                        break;
                                    }
                                }
                                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                    continue;
                                }
                                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                            }
                        }
                    });
                    if let Err(error) = engine.run_with_commands(command_rx).await {
                        let _ = sender.send(GuiMessage::Log(format!("Sync stopped: {error:#}")));
                    }
                }
                Err(error) => {
                    let _ = sender.send(GuiMessage::Log(format!("Connection failed: {error:#}")));
                }
            }
        });
        self.engine_task = Some(task);
        self.command_tx = Some(command_tx);
        self.log("Starting sync engine");
    }

    fn stop_sync(&mut self) {
        if let Some(task) = self.engine_task.take() {
            task.abort();
        }
        if let Some(task) = self.builtin_task.take() {
            task.abort();
        }
        self.command_tx = None;
        if self.status != "Stopped" {
            self.log("Sync stopped");
        }
        self.status = "Stopped".into();
    }

    fn running(&self) -> bool {
        self.engine_task.is_some()
    }

    fn send_command(&mut self, command: EngineCommand) {
        if let Some(sender) = &self.command_tx {
            if sender.try_send(command).is_err() {
                self.log("Command queue is busy");
            }
        } else {
            self.log("Sync engine is not running");
        }
    }

    fn drain_messages(&mut self) {
        while let Ok(message) = self.gui_rx.try_recv() {
            match message {
                GuiMessage::Log(text) => self.log(text),
                GuiMessage::Event(event) => match event {
                    EngineEvent::Uploaded {
                        profile_id,
                        profile_type,
                    } => {
                        self.log(format!("Uploaded {profile_type} {profile_id}"));
                    }
                    EngineEvent::Downloaded {
                        profile_id,
                        profile_type,
                    } => {
                        self.log(format!("Downloaded {profile_type} {profile_id}"));
                        self.needs_history_refresh = true;
                    }
                    EngineEvent::HistorySynced { records } => {
                        self.log(format!("History synchronized ({records} records)"));
                        self.needs_history_refresh = true;
                    }
                    EngineEvent::Connected => {
                        self.status = "Connected".into();
                        self.log("SignalR connected");
                        self.needs_history_refresh = true;
                    }
                    EngineEvent::Disconnected(reason) => {
                        self.status = format!("Disconnected (polling): {reason}");
                        self.log(format!("SignalR disconnected: {reason}"));
                    }
                    EngineEvent::Skipped(reason) => self.log(format!("Skipped: {reason}")),
                },
            }
        }
        if self
            .engine_task
            .as_ref()
            .map(JoinHandle::is_finished)
            .unwrap_or(false)
        {
            self.engine_task = None;
            self.command_tx = None;
            if self.status != "Stopped" {
                self.status = "Stopped".into();
            }
        }
        if self
            .builtin_task
            .as_ref()
            .map(JoinHandle::is_finished)
            .unwrap_or(false)
        {
            self.builtin_task = None;
            if self.engine_task.is_none() && self.status != "Stopped" {
                self.status = "Stopped".into();
            }
        }
    }

    fn refresh_history(&mut self) {
        self.needs_history_refresh = false;
        let types = match ProfileTypeFilter::parse(&self.filter_types) {
            Ok(value) => value,
            Err(error) => {
                self.log(format!("Invalid type filter: {error}"));
                ProfileTypeFilter::ALL
            }
        };
        let Some(store) = &self.history else {
            return;
        };
        let query = HistoryQueryDto {
            only_untagged: self.filter_untagged,
            page: self.filter_page,
            types,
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
            }
            Err(error) => self.log(format!("History query failed: {error:#}")),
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
                    "Updated {} {} (local version {})",
                    record.profile_type, record.hash, record.version
                ));
                self.needs_history_refresh = true;
                self.send_command(EngineCommand::SyncHistory);
            }
            Ok(None) => self.log("History record not found"),
            Err(error) => self.log(format!("Failed to update history: {error:#}")),
        }
    }

    fn install_tray(&mut self) {
        if self.tray_initialized {
            return;
        }
        self.tray_initialized = true;
        let menu = Menu::new();
        let show = MenuItem::new("Show window", true, None);
        let start = MenuItem::new("Start sync", true, None);
        let stop = MenuItem::new("Stop sync", true, None);
        let separator = PredefinedMenuItem::separator();
        let exit = MenuItem::new("Exit", true, None);
        if menu
            .append_items(&[&show, &start, &stop, &separator, &exit])
            .is_err()
        {
            return;
        }
        let icon = match tray_icon::Icon::from_rgba(make_tray_icon(), 32, 32) {
            Ok(icon) => icon,
            Err(error) => {
                self.log(format!("Tray icon error: {error}"));
                return;
            }
        };
        match TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("SyncClipboard")
            .with_icon(icon)
            .build()
        {
            Ok(tray) => {
                self.tray_show_id = Some(show.id().clone());
                self.tray_start_id = Some(start.id().clone());
                self.tray_stop_id = Some(stop.id().clone());
                self.tray_exit_id = Some(exit.id().clone());
                self.tray = Some(tray);
                self.log("System tray ready");
            }
            Err(error) => self.log(format!("Tray icon failed: {error}")),
        }
    }

    fn show_window(&self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
            egui::UserAttentionType::Informational,
        ));
    }

    fn poll_tray(&mut self, ctx: &egui::Context) {
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if self.tray_show_id.as_ref() == Some(&event.id) {
                self.show_window(ctx);
            } else if self.tray_start_id.as_ref() == Some(&event.id) {
                self.start_sync();
            } else if self.tray_stop_id.as_ref() == Some(&event.id) {
                self.stop_sync();
            } else if self.tray_exit_id.as_ref() == Some(&event.id) {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if matches!(event, TrayIconEvent::Click { .. }) {
                self.show_window(ctx);
            }
        }
    }

    fn ui_top(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("SyncClipboard");
            ui.separator();
            ui.label(format!("Status: {}", self.status));
            ui.separator();
            if self.running() || self.builtin_task.is_some() {
                if ui.button("Stop").clicked() {
                    self.stop_sync();
                }
            } else if ui.button("Start").clicked() {
                self.start_sync();
            }
            if ui
                .add_enabled(self.running(), egui::Button::new("Push"))
                .clicked()
            {
                self.send_command(EngineCommand::PushClipboard);
            }
            if ui
                .add_enabled(self.running(), egui::Button::new("Pull"))
                .clicked()
            {
                self.send_command(EngineCommand::PullRemote);
            }
            if ui
                .add_enabled(self.running(), egui::Button::new("Sync now"))
                .clicked()
            {
                self.send_command(EngineCommand::SyncNow);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(format!("Server: {}", display_server(&self.config)));
            });
        });
        ui.separator();
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Overview, "Overview");
            ui.selectable_value(&mut self.tab, Tab::History, "History");
            ui.selectable_value(&mut self.tab, Tab::Settings, "Settings");
            ui.selectable_value(&mut self.tab, Tab::Logs, "Logs");
        });
    }

    fn ui_overview(&mut self, ui: &mut egui::Ui) {
        ui.heading("Overview");
        ui.add_space(6.0);
        egui::Grid::new("overview_grid")
            .num_columns(2)
            .spacing([18.0, 6.0])
            .show(ui, |ui| {
                ui.label("Server");
                ui.label(if self.config.server.is_configured() {
                    self.config.server.server_address.clone()
                } else {
                    "Not configured".into()
                });
                ui.end_row();
                ui.label("User");
                ui.label(if self.config.server.user_name.is_empty() {
                    "—".to_string()
                } else {
                    self.config.server.user_name.clone()
                });
                ui.end_row();
                ui.label("Polling interval");
                ui.label(format!("{} s", self.config.sync.interval_seconds));
                ui.end_row();
                ui.label("Clipboard sync");
                ui.label(if self.config.sync.sync_switch_on {
                    "on"
                } else {
                    "off"
                });
                ui.end_row();
                ui.label("Built-in server");
                ui.label(if self.config.built_in_server.switch_on {
                    format!("on, port {}", self.config.built_in_server.port)
                } else {
                    "off".into()
                });
                ui.end_row();
                ui.label("Data directory");
                ui.label(self.paths.root.display().to_string());
                ui.end_row();
            });
        ui.add_space(12.0);
        ui.separator();
        ui.label("Tips:");
        ui.label("- Copy text, images or files; the clipboard is uploaded when sync is running.");
        ui.label("- Push/Pull are one-shot operations. Sync now also synchronizes history.");
        ui.label("- Local history edits are pushed automatically by the running engine.");
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        ui.heading("Settings");
        ui.label("Changes are saved to the configuration file. Restart sync to apply them.");
        ui.add_space(8.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.group(|ui| {
                ui.heading("Remote server");
                egui::Grid::new("settings_server")
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Type");
                        egui::ComboBox::from_id_salt("server_type")
                            .selected_text(self.config.server.server_type.as_str())
                            .show_ui(ui, |ui| {
                                for server_type in [
                                    syncclipboard::client::config::ServerType::Official,
                                    syncclipboard::client::config::ServerType::Webdav,
                                    syncclipboard::client::config::ServerType::S3,
                                ] {
                                    ui.selectable_value(
                                        &mut self.config.server.server_type,
                                        server_type,
                                        server_type.as_str(),
                                    );
                                }
                            });
                        ui.end_row();
                        ui.label("Address");
                        ui.text_edit_singleline(&mut self.config.server.server_address);
                        ui.end_row();
                        ui.label("Username");
                        ui.text_edit_singleline(&mut self.config.server.user_name);
                        ui.end_row();
                        ui.label("Password");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.config.server.password)
                                    .password(!self.show_password),
                            );
                            ui.checkbox(&mut self.show_password, "Show");
                        });
                        ui.end_row();
                        ui.label("Interval (seconds)");
                        ui.add(
                            egui::DragValue::new(&mut self.config.sync.interval_seconds)
                                .range(1..=3600),
                        );
                        ui.end_row();
                        ui.label("Max profile size (MB)");
                        ui.add(egui::DragValue::new(&mut self.max_file_mb).range(1..=4096));
                        ui.end_row();
                        if self.config.server.server_type
                            == syncclipboard::client::config::ServerType::S3
                        {
                            ui.label("S3 bucket");
                            ui.text_edit_singleline(&mut self.config.server.s3_bucket);
                            ui.end_row();
                            ui.label("S3 region");
                            ui.text_edit_singleline(&mut self.config.server.s3_region);
                            ui.end_row();
                            ui.label("S3 prefix");
                            ui.text_edit_singleline(&mut self.config.server.s3_object_prefix);
                            ui.end_row();
                            ui.label("S3 path style");
                            ui.checkbox(
                                &mut self.config.server.s3_force_path_style,
                                "Force path style",
                            );
                            ui.end_row();
                        }
                    });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.config.sync.sync_switch_on, "Clipboard sync");
                    ui.checkbox(&mut self.config.sync.push_switch_on, "Push");
                    ui.checkbox(&mut self.config.sync.pull_switch_on, "Pull");
                });
                ui.horizontal(|ui| {
                    ui.checkbox(
                        &mut self.config.sync.ignore_certificate_errors,
                        "Ignore certificate errors",
                    );
                    ui.checkbox(&mut self.config.sync.use_system_proxy, "Use system proxy");
                    ui.checkbox(&mut self.config.sync.start_at_login, "Start at login");
                    ui.checkbox(
                        &mut self.config.sync.notify_on_downloaded,
                        "Notify on download",
                    );
                    ui.checkbox(
                        &mut self.config.sync.notify_on_manual_upload,
                        "Notify on manual upload",
                    );
                    ui.checkbox(
                        &mut self.config.sync.do_not_upload_when_cut,
                        "Skip cut operations",
                    );
                });
            });

            ui.add_space(8.0);
            ui.group(|ui| {
                ui.heading("Built-in server");
                ui.checkbox(
                    &mut self.config.built_in_server.switch_on,
                    "Enable on start",
                );
                egui::Grid::new("settings_builtin")
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Port");
                        ui.add(
                            egui::DragValue::new(&mut self.config.built_in_server.port)
                                .range(1..=65535),
                        );
                        ui.end_row();
                        ui.label("Username");
                        ui.text_edit_singleline(&mut self.config.built_in_server.user_name);
                        ui.end_row();
                        ui.label("Password");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.config.built_in_server.password)
                                .password(!self.show_password),
                        );
                        ui.end_row();
                        ui.label("Max history records");
                        ui.add(
                            egui::DragValue::new(
                                &mut self.config.built_in_server.max_history_count,
                            )
                            .range(0..=1_000_000),
                        );
                        ui.end_row();
                        ui.label("HTTPS");
                        ui.checkbox(
                            &mut self.config.built_in_server.enable_https,
                            "Enable HTTPS",
                        );
                        ui.end_row();
                        ui.label("Certificate PEM");
                        ui.text_edit_singleline(
                            &mut self.config.built_in_server.certificate_pem_path,
                        );
                        ui.end_row();
                        ui.label("Key PEM");
                        ui.text_edit_singleline(
                            &mut self.config.built_in_server.certificate_pem_key_path,
                        );
                        ui.end_row();
                    });
            });

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Save configuration").clicked() {
                    self.config.sync.max_file_bytes = self.max_file_mb.saturating_mul(1024 * 1024);
                    match self
                        .config
                        .validate()
                        .and_then(|_| self.config.save(&self.paths))
                        .and_then(|_| {
                            syncclipboard::client::platform::set_autostart(
                                self.config.sync.start_at_login,
                                &self.paths.root,
                            )
                        }) {
                        Ok(()) => self.log("Configuration saved"),
                        Err(error) => self.log(format!("Failed to save configuration: {error}")),
                    }
                }
                if ui.button("Reload").clicked() {
                    match ClientConfig::load(&self.paths) {
                        Ok(config) => {
                            self.max_file_mb = (config.sync.max_file_bytes / (1024 * 1024)).max(1);
                            self.config = config;
                            self.log("Configuration reloaded");
                        }
                        Err(error) => self.log(format!("Failed to reload configuration: {error}")),
                    }
                }
                if ui.button("Open data directory").clicked() {
                    let path = self.paths.root.clone();
                    #[cfg(windows)]
                    let _ = std::process::Command::new("explorer").arg(&path).spawn();
                    #[cfg(not(windows))]
                    let _ = std::process::Command::new("xdg-open").arg(&path).spawn();
                }
            });
        });
    }

    fn ui_history(&mut self, ui: &mut egui::Ui) {
        ui.heading("History");
        ui.horizontal(|ui| {
            ui.label("Search");
            if ui.text_edit_singleline(&mut self.filter_search).changed() {
                self.filter_page = 1;
                self.needs_history_refresh = true;
            }
            ui.label("Types");
            if ui
                .add(egui::TextEdit::singleline(&mut self.filter_types).desired_width(90.0))
                .changed()
            {
                self.filter_page = 1;
                self.needs_history_refresh = true;
            }
            ui.checkbox(&mut self.filter_starred, "Starred");
            ui.checkbox(&mut self.filter_untagged, "Untagged");
            ui.checkbox(&mut self.filter_show_deleted, "Deleted");
            if ui.button("Refresh").clicked() {
                self.needs_history_refresh = true;
            }
            ui.separator();
            if ui.button("<").clicked() && self.filter_page > 1 {
                self.filter_page -= 1;
                self.needs_history_refresh = true;
            }
            ui.label(format!("Page {}", self.filter_page));
            if ui.button(">").clicked() {
                self.filter_page += 1;
                self.needs_history_refresh = true;
            }
        });
        ui.separator();

        if self.records.is_empty() {
            ui.label("No history records. Copy something or pull from the server.");
        } else {
            let records = self.records.clone();
            let mut action: Option<HistoryAction> = None;
            let mut select: Option<(ProfileType, String)> = None;
            egui::ScrollArea::vertical()
                .max_height(ui.available_height() - 140.0)
                .show(ui, |ui| {
                    egui::Grid::new("history_grid")
                        .striped(true)
                        .num_columns(6)
                        .spacing([8.0, 4.0])
                        .show(ui, |ui| {
                            ui.strong("Type");
                            ui.strong("Text");
                            ui.strong("Tags");
                            ui.strong("Ver");
                            ui.strong("Flags");
                            ui.strong("Actions");
                            ui.end_row();
                            for record in &records {
                                ui.label(record.profile_type.as_str());
                                let text = record
                                    .title
                                    .clone()
                                    .filter(|title| !title.is_empty())
                                    .unwrap_or_else(|| record.text.replace(['\r', '\n'], " "));
                                let text: String = text.chars().take(45).collect();
                                ui.label(text);
                                ui.label(
                                    record
                                        .tags
                                        .as_ref()
                                        .map(|tags| tags.join(", "))
                                        .unwrap_or_default(),
                                );
                                ui.label(record.version.to_string());
                                ui.label(format!(
                                    "{}{}{}",
                                    if record.starred { "*" } else { " " },
                                    if record.pinned { "P" } else { " " },
                                    if record.is_deleted { "D" } else { " " }
                                ));
                                ui.horizontal(|ui| {
                                    if ui.small_button("Edit").clicked() {
                                        select = Some((record.profile_type, record.hash.clone()));
                                    }
                                    if ui.small_button("*").clicked() {
                                        action = Some(HistoryAction::Star(
                                            record.profile_type,
                                            record.hash.clone(),
                                            !record.starred,
                                        ));
                                    }
                                    if ui.small_button("Pin").clicked() {
                                        action = Some(HistoryAction::Pin(
                                            record.profile_type,
                                            record.hash.clone(),
                                            !record.pinned,
                                        ));
                                    }
                                    if ui
                                        .small_button(if record.is_deleted {
                                            "Restore"
                                        } else {
                                            "Delete"
                                        })
                                        .clicked()
                                    {
                                        action = Some(HistoryAction::Delete(
                                            record.profile_type,
                                            record.hash.clone(),
                                            !record.is_deleted,
                                        ));
                                    }
                                });
                                ui.end_row();
                            }
                        });
                });
            if let Some((profile_type, hash)) = select {
                self.selected = Some((profile_type, hash));
                if let Some(record) = self.selected_record() {
                    self.edit_title = record.title.unwrap_or_default();
                    self.edit_tags = record.tags.map(|tags| tags.join(", ")).unwrap_or_default();
                }
            }
            if let Some(action) = action {
                match action {
                    HistoryAction::Star(profile_type, hash, value) => self.apply_history_update(
                        profile_type,
                        &hash,
                        HistoryRecordUpdateDto {
                            starred: Some(value),
                            ..Default::default()
                        },
                    ),
                    HistoryAction::Pin(profile_type, hash, value) => self.apply_history_update(
                        profile_type,
                        &hash,
                        HistoryRecordUpdateDto {
                            pinned: Some(value),
                            ..Default::default()
                        },
                    ),
                    HistoryAction::Delete(profile_type, hash, value) => self.apply_history_update(
                        profile_type,
                        &hash,
                        HistoryRecordUpdateDto {
                            is_delete: Some(value),
                            ..Default::default()
                        },
                    ),
                }
            }
        }

        ui.separator();
        if let Some(record) = self.selected_record() {
            ui.heading("Edit metadata");
            egui::Grid::new("history_edit")
                .num_columns(2)
                .spacing([8.0, 4.0])
                .show(ui, |ui| {
                    ui.label("Title");
                    ui.text_edit_singleline(&mut self.edit_title);
                    ui.end_row();
                    ui.label("Tags (comma separated)");
                    ui.text_edit_singleline(&mut self.edit_tags);
                    ui.end_row();
                });
            ui.horizontal(|ui| {
                if ui.button("Save metadata").clicked() {
                    let tags: Vec<String> = self
                        .edit_tags
                        .split(',')
                        .map(str::trim)
                        .filter(|tag| !tag.is_empty())
                        .map(ToString::to_string)
                        .collect();
                    self.apply_history_update(
                        record.profile_type,
                        &record.hash,
                        HistoryRecordUpdateDto {
                            title: Some(self.edit_title.clone()),
                            tags: Some(tags),
                            ..Default::default()
                        },
                    );
                }
                if ui.button("Sync history").clicked() {
                    self.send_command(EngineCommand::SyncHistory);
                }
                if ui.button("Close").clicked() {
                    self.selected = None;
                }
            });
        }
    }

    fn ui_logs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Logs");
            if ui.button("Clear").clicked() {
                self.logs.clear();
            }
        });
        ui.separator();
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for line in &self.logs {
                    ui.monospace(line);
                }
            });
    }
}

enum HistoryAction {
    Star(ProfileType, String, bool),
    Pin(ProfileType, String, bool),
    Delete(ProfileType, String, bool),
}

fn display_server(config: &ClientConfig) -> String {
    if config.server.is_configured() {
        config.server.server_address.clone()
    } else {
        "not configured".into()
    }
}

fn make_tray_icon() -> Vec<u8> {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let index = (y * size + x) * 4;
            let dx = x as f32 - 15.5;
            let dy = y as f32 - 15.5;
            let inside = dx * dx + dy * dy <= 14.0 * 14.0;
            if inside {
                rgba[index] = 37;
                rgba[index + 1] = 99;
                rgba[index + 2] = 235;
                rgba[index + 3] = 255;
            }
            // 白色 S 形状
            let s = (x > 10 && x < 22 && (y == 9 || y == 15 || y == 23))
                || (x == 10 && y > 9 && y < 15)
                || (x == 21 && y > 15 && y < 23);
            if s {
                rgba[index] = 255;
                rgba[index + 1] = 255;
                rgba[index + 2] = 255;
                rgba[index + 3] = 255;
            }
        }
    }
    rgba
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
        self.drain_messages();
        if self.needs_history_refresh {
            self.refresh_history();
        }
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        if !self.tray_initialized {
            self.install_tray();
        }
        self.poll_tray(ui.ctx());

        egui::Panel::top("top_panel").show(ui, |ui| {
            ui.add_space(4.0);
            self.ui_top(ui);
        });
        egui::CentralPanel::default().show(ui, |ui| match self.tab {
            Tab::Overview => self.ui_overview(ui),
            Tab::History => self.ui_history(ui),
            Tab::Settings => self.ui_settings(ui),
            Tab::Logs => self.ui_logs(ui),
        });
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(Duration::from_millis(250));
        if !self.tray_initialized {
            self.install_tray();
        }
        self.poll_tray(ctx);
        if ctx.input(|input| input.viewport().close_requested())
            && !self.allow_close
            && self.tray.is_some()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.stop_sync();
        self.tray = None;
    }
}
