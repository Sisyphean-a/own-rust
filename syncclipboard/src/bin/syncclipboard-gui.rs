//! SyncClipboard 桌面图形界面（egui）。
//!
//! 提供连接状态、一次性同步、配置编辑和本地历史管理。后台引擎与 CLI 使用
//! 完全相同的协议和同步实现。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIcon, TrayIconBuilder, TrayIconEvent};

use syncclipboard::client::clipboard::create_clipboard;
use syncclipboard::client::config::{AppPaths, ClientConfig, ServerType};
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
            .with_inner_size([1100.0, 700.0])
            .with_min_inner_size([880.0, 560.0])
            .with_title("剪贴板同步"),
        ..Default::default()
    };
    eframe::run_native(
        "SyncClipboard",
        options,
        Box::new(move |cc| {
            install_fonts(&cc.egui_ctx);
            install_theme(&cc.egui_ctx);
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsPage {
    Remote,
    Sync,
    Server,
}

#[derive(PartialEq, Eq)]
enum Connection {
    Stopped,
    Connecting,
    Ready,
    Realtime,
    Polling,
    BuiltIn,
    Failed,
}

impl Connection {
    fn label(&self) -> &'static str {
        match self {
            Self::Stopped => "同步已停止",
            Self::Connecting => "正在连接",
            Self::Ready => "已连接",
            Self::Realtime => "实时连接正常",
            Self::Polling => "已切换至轮询",
            Self::BuiltIn => "仅内置服务端",
            Self::Failed => "连接失败",
        }
    }

    fn color(&self) -> egui::Color32 {
        match self {
            Self::Ready | Self::Realtime | Self::BuiltIn => SUCCESS,
            Self::Connecting | Self::Polling => WARNING,
            Self::Failed => DANGER,
            Self::Stopped => MUTED,
        }
    }
}

enum GuiMessage {
    Ready,
    Failed(&'static str, String),
    BuiltInFailed(String),
    Event(EngineEvent),
}

struct Feedback {
    text: String,
    error: bool,
}

struct ActiveRemote {
    address: String,
    kind: ServerType,
    auto_upload: bool,
    auto_pull: bool,
}

struct GuiApp {
    paths: AppPaths,
    config: ClientConfig,
    no_proxy: bool,
    runtime: tokio::runtime::Runtime,
    tab: Tab,
    settings_page: SettingsPage,
    status: Connection,
    connection_error: Option<&'static str>,
    connecting_since: Option<Instant>,
    active_server: Option<ActiveRemote>,
    pending: Option<(EngineCommand, Instant)>,
    feedback: Option<Feedback>,
    settings_feedback: Option<Feedback>,
    transfers: VecDeque<(String, &'static str, ProfileType)>,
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
            settings_page: SettingsPage::Remote,
            status: Connection::Stopped,
            connection_error: None,
            connecting_since: None,
            active_server: None,
            pending: None,
            feedback: None,
            settings_feedback: None,
            transfers: VecDeque::new(),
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
        app.log(format!("数据目录：{}", app.paths.root.display()));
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
        if let Err(error) = self
            .config
            .validate()
            .and_then(|_| self.config.save(&self.paths))
        {
            self.connection_failed("无法启动同步，请检查设置或查看日志。", &error.to_string());
            return;
        }

        if self.config.built_in_server.switch_on {
            match self.config.built_in_server.to_server_config(&self.paths) {
                Ok(server_config) => {
                    let sender = self.gui_tx.clone();
                    let task = self.runtime.spawn(async move {
                        if let Err(error) = syncclipboard::server::run(server_config).await {
                            let _ = sender.send(GuiMessage::BuiltInFailed(format!("{error:#}")));
                        }
                    });
                    self.builtin_task = Some(task);
                    self.log(format!(
                        "正在启动内置服务端，端口 {}",
                        self.config.built_in_server.port
                    ));
                }
                Err(error) => {
                    self.connection_failed("内置服务端配置无效，请检查设置。", &error.to_string())
                }
            }
        }

        if !self.config.server.is_configured() {
            if self.builtin_task.is_some() {
                self.status = Connection::BuiltIn;
            }
            return;
        }
        let sync = &self.config.sync;
        self.active_server = Some(ActiveRemote {
            address: self.config.server.server_address.clone(),
            kind: self.config.server.server_type,
            auto_upload: sync.sync_switch_on && sync.push_switch_on,
            auto_pull: sync.sync_switch_on && sync.pull_switch_on,
        });
        self.status = Connection::Connecting;
        self.connecting_since = Some(Instant::now());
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
                    let _ = sender.send(GuiMessage::Ready);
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
                        let _ = sender.send(GuiMessage::Failed(
                            "同步中断，请重新启动同步。",
                            format!("{error:#}"),
                        ));
                    }
                }
                Err(error) => {
                    let _ = sender.send(GuiMessage::Failed(
                        "无法连接远端，请检查地址、账号和网络后重试。",
                        format!("{error:#}"),
                    ));
                }
            }
        });
        self.engine_task = Some(task);
        self.command_tx = Some(command_tx);
        self.log("正在连接远端服务");
    }

    fn stop_sync(&mut self) {
        if let Some(task) = self.engine_task.take() {
            task.abort();
        }
        if let Some(task) = self.builtin_task.take() {
            task.abort();
        }
        self.command_tx = None;
        // 每次停止都丢弃上一轮连接的事件，避免迟到的反馈覆盖新状态。
        (self.gui_tx, self.gui_rx) = mpsc::unbounded_channel();
        self.pending = None;
        self.feedback = None;
        self.connecting_since = None;
        self.active_server = None;
        self.connection_error = None;
        if self.status != Connection::Stopped {
            self.log("已停止同步");
        }
        self.status = Connection::Stopped;
    }

    fn running(&self) -> bool {
        self.engine_task.is_some()
    }

    fn connection_failed(&mut self, message: &'static str, detail: &str) {
        self.log(if detail.is_empty() {
            message.into()
        } else {
            format!("{message} 诊断：{detail}")
        });
        self.connection_error = Some(message);
        self.connecting_since = None;
        self.status = Connection::Failed;
    }

    fn command_unavailable(&self) -> Option<&'static str> {
        if self.pending.is_some() {
            Some("请等待当前操作完成")
        } else if self.status == Connection::Connecting {
            Some("正在连接远端服务")
        } else if !self.running() {
            Some("请先启动同步")
        } else {
            None
        }
    }

    fn send_command(&mut self, command: EngineCommand) {
        if self.command_unavailable().is_none()
            && self
                .command_tx
                .as_ref()
                .is_some_and(|sender| sender.try_send(command).is_ok())
        {
            self.pending = Some((command, Instant::now()));
            self.feedback = None;
        } else {
            self.feedback = Some(Feedback {
                text: self
                    .command_unavailable()
                    .unwrap_or("同步任务未能接收操作，请重试")
                    .into(),
                error: true,
            });
        }
    }

    fn record_transfer(&mut self, direction: &'static str, profile_type: ProfileType, id: &str) {
        self.log(format!(
            "{direction} · {} · {id}",
            profile_label(profile_type)
        ));
        self.transfers.push_front((
            chrono::Local::now().format("%H:%M:%S").to_string(),
            direction,
            profile_type,
        ));
        self.transfers.truncate(5);
        self.needs_history_refresh = true;
    }

    fn drain_messages(&mut self) {
        while let Ok(message) = self.gui_rx.try_recv() {
            match message {
                GuiMessage::Ready => {
                    self.status = Connection::Ready;
                    self.connecting_since = None;
                    self.log("已连接远端服务");
                    self.needs_history_refresh = true;
                }
                GuiMessage::Failed(summary, detail) => self.connection_failed(summary, &detail),
                GuiMessage::BuiltInFailed(detail) => {
                    let summary = "内置服务端运行失败，请检查端口、证书设置或查看日志。";
                    if self.running() {
                        self.log(format!("{summary} 诊断：{detail}"));
                        self.settings_feedback = Some(Feedback {
                            text: summary.into(),
                            error: true,
                        });
                    } else {
                        self.connection_failed(summary, &detail);
                    }
                }
                GuiMessage::Event(event) => match event {
                    EngineEvent::Uploaded {
                        profile_id,
                        profile_type,
                    } => self.record_transfer("已上传", profile_type, &profile_id),
                    EngineEvent::Downloaded {
                        profile_id,
                        profile_type,
                    } => self.record_transfer("已拉取", profile_type, &profile_id),
                    EngineEvent::HistorySynced { records } => {
                        self.log(format!("已同步历史记录（{records} 条）"));
                        self.needs_history_refresh = true;
                    }
                    EngineEvent::Connected => {
                        self.status = Connection::Realtime;
                        self.log("实时连接已建立");
                    }
                    EngineEvent::Disconnected(reason) => {
                        self.status = Connection::Polling;
                        self.log(format!("实时连接已断开，继续轮询：{reason}"));
                    }
                    EngineEvent::Skipped(reason) => self.log(format!("已跳过：{reason}")),
                    EngineEvent::CommandFinished(result) => {
                        if let Some((command, _)) = self.pending.take() {
                            let label = command_label(command);
                            self.feedback = Some(match result {
                                Ok(()) => {
                                    let text = format!("{label}：已处理");
                                    self.log(&text);
                                    Feedback { text, error: false }
                                }
                                Err(detail) => {
                                    self.log(&detail);
                                    Feedback {
                                        text: format!("{label}失败，请查看日志后重试。"),
                                        error: true,
                                    }
                                }
                            });
                        }
                    }
                },
            }
        }
        if self
            .engine_task
            .as_ref()
            .is_some_and(JoinHandle::is_finished)
        {
            self.engine_task = None;
            self.command_tx = None;
            self.pending = None;
            if self.status != Connection::Failed {
                self.status = if self.builtin_task.is_some() {
                    Connection::BuiltIn
                } else {
                    Connection::Stopped
                };
            }
        }
        if self
            .builtin_task
            .as_ref()
            .is_some_and(JoinHandle::is_finished)
        {
            self.builtin_task = None;
            if self.status == Connection::BuiltIn {
                self.connection_failed("内置服务端已退出，请检查设置后重新启动。", "");
            }
        }
    }

    fn refresh_history(&mut self) {
        self.needs_history_refresh = false;
        let Some(store) = &self.history else {
            self.history_error = Some("无法打开本地历史库，请检查数据目录后重启客户端。".into());
            return;
        };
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
                if self.command_unavailable().is_none() {
                    self.send_command(EngineCommand::SyncHistory);
                }
            }
            Ok(None) => self.history_error = Some("这条历史记录已不存在，请刷新列表。".into()),
            Err(error) => self.history_error = Some(format!("无法更新历史记录：{error:#}")),
        }
    }

    fn install_tray(&mut self) {
        if self.tray_initialized {
            return;
        }
        self.tray_initialized = true;
        let menu = Menu::new();
        let show = MenuItem::new("显示窗口", true, None);
        let start = MenuItem::new("启动同步", true, None);
        let stop = MenuItem::new("停止同步", true, None);
        let separator = PredefinedMenuItem::separator();
        let exit = MenuItem::new("退出程序", true, None);
        if menu
            .append_items(&[&show, &start, &stop, &separator, &exit])
            .is_err()
        {
            return;
        }
        let icon = match tray_icon::Icon::from_rgba(make_tray_icon(), 32, 32) {
            Ok(icon) => icon,
            Err(error) => {
                self.log(format!("无法生成托盘图标：{error}"));
                return;
            }
        };
        match TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("剪贴板同步")
            .with_icon(icon)
            .build()
        {
            Ok(tray) => {
                self.tray_show_id = Some(show.id().clone());
                self.tray_start_id = Some(start.id().clone());
                self.tray_stop_id = Some(stop.id().clone());
                self.tray_exit_id = Some(exit.id().clone());
                self.tray = Some(tray);
                self.log("系统托盘已就绪");
            }
            Err(error) => self.log(format!("无法创建系统托盘：{error}")),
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
                status_dot(ui, self.status.color());
                ui.label(self.status.label());
            } else if let Some(remote) = &self.active_server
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
            if let Some((_, started)) = self.pending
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
                status_dot(ui, self.status.color());
                ui.label(egui::RichText::new(self.status.label()).color(self.status.color()));
                if self
                    .connecting_since
                    .is_some_and(|start| start.elapsed() >= Duration::from_millis(150))
                {
                    ui.add(egui::Spinner::new().size(16.0));
                }
            });
            if let Some(error) = self.connection_error {
                ui.add_space(8.0);
                ui.colored_label(DANGER, error);
            } else if !self.running()
                && !self.config.server.is_configured()
                && self.builtin_task.is_none()
            {
                ui.add_space(8.0);
                ui.colored_label(MUTED, "尚未配置远端。添加服务器后即可在设备间同步。");
            }
            ui.add_space(16.0);

            let reason = self.command_unavailable();
            ui.horizontal_wrapped(|ui| {
                if self.status == Connection::Connecting {
                    if ui.button("取消连接").clicked() {
                        self.stop_sync();
                    }
                } else if self.running() {
                    if ui
                        .add_enabled(reason.is_none(), primary("立即同步"))
                        .on_disabled_hover_text(reason.unwrap_or_default())
                        .on_hover_text("同步剪贴板，同时同步已有历史记录")
                        .clicked()
                    {
                        self.send_command(EngineCommand::SyncNow);
                    }
                } else if self.builtin_task.is_some() {
                    if ui.button("停止服务端").clicked() {
                        self.stop_sync();
                    }
                } else if !self.config.server.is_configured()
                    && !self.config.built_in_server.switch_on
                {
                    if ui.add(primary("配置远端")).clicked() {
                        self.settings_page = SettingsPage::Remote;
                        self.tab = Tab::Settings;
                    }
                } else if ui.add(primary("启动同步")).clicked() {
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
                    && self.status != Connection::Connecting
                    && ui.button("停止同步").clicked()
                {
                    self.stop_sync();
                }
            });
            if let Some(feedback) = &self.feedback {
                ui.add_space(8.0);
                feedback.show(ui);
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
        if self.transfers.is_empty() {
            ui.add_space(16.0);
            ui.colored_label(MUTED, "本次运行还没有传输记录。");
        }
        for (time, direction, profile_type) in &self.transfers {
            ui.horizontal(|ui| {
                ui.set_min_height(32.0);
                ui.monospace(time);
                ui.add_space(16.0);
                ui.label(*direction);
                ui.colored_label(MUTED, profile_label(*profile_type));
            });
            ui.separator();
        }
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        page_title(ui, "设置");
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.settings_page, SettingsPage::Remote, "远端连接");
            ui.selectable_value(&mut self.settings_page, SettingsPage::Sync, "同步偏好");
            ui.selectable_value(&mut self.settings_page, SettingsPage::Server, "内置服务端");
        });
        ui.add_space(12.0);
        egui::Panel::bottom("settings_actions")
            .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(0, 12)))
            .show(ui, |ui| {
                if let Some(feedback) = &self.settings_feedback {
                    feedback.show(ui);
                    ui.add_space(8.0);
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.add(primary("保存配置")).clicked() {
                        self.config.sync.max_file_bytes = self.max_file_mb.saturating_mul(1024 * 1024);
                        let result = self.config.validate().and_then(|_| self.config.save(&self.paths));
                        self.settings_feedback = Some(match result {
                            Ok(()) => match syncclipboard::client::platform::set_autostart(
                                self.config.sync.start_at_login, &self.paths.root,
                            ) {
                                Ok(()) => Feedback { text: "已保存配置。重新启动同步后生效。".into(), error: false },
                                Err(error) => Feedback { text: format!("配置已保存，但开机启动设置失败：{error}。请检查系统权限后重试。"), error: true },
                            },
                            Err(error) => Feedback { text: format!("无法保存配置：{error}。请检查设置后重试。"), error: true },
                        });
                    }
                    if ui.button("重新读取配置").on_hover_text("放弃尚未保存的修改").clicked() {
                        self.settings_feedback = Some(match ClientConfig::load(&self.paths) {
                            Ok(config) => {
                                self.max_file_mb = (config.sync.max_file_bytes / (1024 * 1024)).max(1);
                                self.config = config;
                                Feedback { text: "已重新读取配置".into(), error: false }
                            }
                            Err(error) => Feedback { text: format!("无法读取配置：{error}。请检查数据目录。"), error: true },
                        });
                    }
                    if ui.button("打开数据目录").clicked() {
                        let command = if cfg!(windows) { "explorer" } else if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
                        if let Err(error) = std::process::Command::new(command).arg(&self.paths.root).spawn() {
                            self.settings_feedback = Some(Feedback { text: format!("无法打开数据目录：{error}"), error: true });
                        }
                    }
                });
            });

        egui::ScrollArea::vertical()
            .id_salt(self.settings_page as u8)
            .show(ui, |ui| {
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
                    SettingsPage::Server => {
                        ui.checkbox(
                            &mut self.config.built_in_server.switch_on,
                            "启动同步时运行内置服务端",
                        );
                        ui.horizontal(|ui| {
                            ui.label("监听端口");
                            ui.add(
                                egui::DragValue::new(&mut self.config.built_in_server.port)
                                    .range(1..=65535),
                            );
                        });
                        form_text(
                            ui,
                            "服务端用户名",
                            &mut self.config.built_in_server.user_name,
                            false,
                        );
                        form_text(
                            ui,
                            "服务端密码",
                            &mut self.config.built_in_server.password,
                            !self.show_password,
                        );
                        ui.checkbox(&mut self.show_password, "显示密码");
                        ui.horizontal(|ui| {
                            ui.label("历史记录上限");
                            ui.add(
                                egui::DragValue::new(
                                    &mut self.config.built_in_server.max_history_count,
                                )
                                .range(0..=1_000_000)
                                .suffix(" 条"),
                            );
                        });
                        ui.separator();
                        ui.checkbox(&mut self.config.built_in_server.enable_https, "启用 HTTPS");
                        if self.config.built_in_server.enable_https {
                            form_text(
                                ui,
                                "证书路径（PEM）",
                                &mut self.config.built_in_server.certificate_pem_path,
                                false,
                            );
                            form_text(
                                ui,
                                "私钥路径（PEM）",
                                &mut self.config.built_in_server.certificate_pem_key_path,
                                false,
                            );
                        }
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
                    .add_enabled(!self.logs.is_empty(), egui::Button::new("清空日志视图"))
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
                if self.logs.is_empty() {
                    ui.add_space(16.0);
                    ui.colored_label(MUTED, "当前没有日志。新的运行事件会显示在这里。");
                }
                for line in &self.logs {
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

fn form_text(ui: &mut egui::Ui, label: &str, value: &mut String, password: bool) {
    let label = ui.label(egui::RichText::new(label).color(MUTED));
    ui.add(
        egui::TextEdit::singleline(value)
            .desired_width(420.0)
            .password(password),
    )
    .labelled_by(label.id);
}

impl Feedback {
    fn show(&self, ui: &mut egui::Ui) {
        ui.colored_label(if self.error { DANGER } else { SUCCESS }, &self.text);
    }
}

fn server_type_label(kind: ServerType) -> &'static str {
    match kind {
        ServerType::Official => "官方兼容服务端",
        ServerType::Webdav => "WebDAV 存储",
        ServerType::S3 => "S3 对象存储",
    }
}

fn profile_label(kind: ProfileType) -> &'static str {
    match kind {
        ProfileType::Text => "文本",
        ProfileType::Image => "图片",
        ProfileType::File => "文件",
        ProfileType::Group => "文件组",
        ProfileType::Unknown => "未知类型",
        ProfileType::None => "空剪贴板",
    }
}

fn command_label(command: EngineCommand) -> &'static str {
    match command {
        EngineCommand::PushClipboard => "上传本机剪贴板",
        EngineCommand::PullRemote => "拉取远端剪贴板",
        EngineCommand::SyncNow => "立即同步",
        EngineCommand::SyncHistory => "同步历史",
    }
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
                Tab::History => self.ui_history(ui),
                Tab::Settings => self.ui_settings(ui),
                Tab::Logs => self.ui_logs(ui),
            });
        if let Some((profile_type, hash)) = &self.confirm_delete {
            if let Some(confirmed) = confirmation(
                ui.ctx(),
                "删除这条历史记录",
                "删除会同步给其他设备。可从已删除列表恢复。",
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
                    self.logs.clear();
                }
                self.confirm_clear_logs = false;
            }
        } else if self.selected.is_some() {
            self.ui_history_detail(ui.ctx());
        }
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
