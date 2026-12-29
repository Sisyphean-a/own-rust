//! GUI 与托盘共用的桌面同步控制器；不依赖窗口或渲染库。

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::clipboard::create_clipboard;
use super::config::{AppPaths, ClientConfig, ServerType};
use super::sync::{ConnectOptions, EngineCommand, EngineEvent, SyncEngine};
use crate::core::model::ProfileType;

pub mod icon;
pub mod tray;

#[derive(Serialize, Deserialize)]
pub struct ViewerUpdate {
    pub state: DesktopState,
    pub focus: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Connection {
    #[default]
    Stopped,
    Connecting,
    Ready,
    Realtime,
    Polling,
    Failed,
}

impl Connection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stopped => "同步已停止",
            Self::Connecting => "正在连接",
            Self::Ready => "已连接",
            Self::Realtime => "实时连接正常",
            Self::Polling => "已切换至轮询",
            Self::Failed => "连接失败",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Feedback {
    pub text: String,
    pub error: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ActiveRemote {
    pub address: String,
    pub kind: ServerType,
    pub auto_upload: bool,
    pub auto_pull: bool,
    pub history_sync: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub time: String,
    pub message: String,
    pub detail: Option<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct DesktopState {
    pub snippets: super::snippets::Status,
    pub files: super::file_sync::Status,
    pub status: Connection,
    pub connection_error: Option<String>,
    pub active_server: Option<ActiveRemote>,
    pub running: bool,
    pub pending: bool,
    pub feedback: Option<Feedback>,
    pub transfers: VecDeque<(String, String, ProfileType)>,
    pub logs: VecDeque<LogEntry>,
    pub history_revision: u64,
    pub revision: u64,
}

impl DesktopState {
    pub fn command_unavailable(&self) -> Option<&'static str> {
        if self.pending {
            Some("请等待当前操作完成")
        } else if self.status == Connection::Connecting {
            Some("正在连接远端服务")
        } else if !self.running {
            Some("请先启动同步")
        } else {
            None
        }
    }
}

#[derive(Serialize, Deserialize)]
pub enum DesktopAction {
    Snippets(super::snippets::Command),
    Files(String, super::file_sync::Action),
    Start,
    Stop,
    Restart,
    ApplySaved,
    Command(EngineCommand),
    ClearLogs,
    Log(String),
}

enum Message {
    Ready,
    Failed(&'static str, String),
    Event(EngineEvent),
}

pub struct DesktopController {
    snippets: super::snippets::Worker,
    files: super::file_sync::Worker,
    paths: AppPaths,
    no_proxy: bool,
    runtime: tokio::runtime::Runtime,
    pub state: DesktopState,
    manually_stopped: bool,
    pending: Option<EngineCommand>,
    tx: mpsc::UnboundedSender<Message>,
    rx: mpsc::UnboundedReceiver<Message>,
    command_tx: Option<mpsc::Sender<EngineCommand>>,
    engine_task: Option<JoinHandle<()>>,
}

impl DesktopController {
    pub fn new(paths: AppPaths, no_proxy: bool) -> anyhow::Result<Self> {
        let config = ClientConfig::load(&paths)?;
        let (tx, rx) = mpsc::unbounded_channel();
        let mut result = Self {
            snippets: super::snippets::Worker::new(paths.clone(), no_proxy)?,
            files: super::file_sync::Worker::new(paths.clone(), no_proxy)?,
            paths,
            no_proxy,
            tx,
            rx,
            state: DesktopState::default(),
            manually_stopped: false,
            pending: None,
            runtime: Self::build_runtime()?,
            command_tx: None,
            engine_task: None,
        };
        result.log_entry(
            "客户端已启动",
            Some(format!("本地数据目录：{}", result.paths.root.display())),
        );
        if config.sync.sync_switch_on {
            if let Err(error) = config.validate() {
                result.failed("无法启动同步，请检查设置或查看日志。", &error.to_string());
            } else if config.server.is_configured() {
                result.start(config);
            }
        }
        Ok(result)
    }

    pub fn handle(&mut self, action: DesktopAction) {
        match action {
            DesktopAction::Start | DesktopAction::Restart | DesktopAction::ApplySaved => {
                if let Err(error) = self.reload(action) {
                    let message = format!("无法应用同步配置：{error:#}");
                    self.log(&message);
                    if self.state.running {
                        self.state.feedback = Some(Feedback {
                            text: format!("{message}。仍在使用原配置。"),
                            error: true,
                        });
                    } else {
                        self.state.connection_error = Some(message);
                        self.state.status = Connection::Failed;
                    }
                }
            }
            DesktopAction::Stop => {
                self.manually_stopped = true;
                self.stop();
            }
            DesktopAction::Command(command) => self.send_command(command),
            DesktopAction::ClearLogs => self.state.logs.clear(),
            DesktopAction::Log(message) => self.log(message),
            DesktopAction::Snippets(command) => {
                if self.snippets.commands.send(command).is_err() {
                    self.state.snippets.message = "文本库后台已退出".into();
                }
            }
            DesktopAction::Files(scope, action) => {
                if self.files.commands.send((scope, action)).is_err() {
                    self.state.files.message = "文件同步后台已退出".into();
                }
            }
        }
        self.state.revision += 1;
    }

    fn log(&mut self, message: impl Into<String>) {
        self.log_entry(message, None);
    }

    fn log_entry(&mut self, message: impl Into<String>, detail: Option<String>) {
        self.state.logs.push_back(LogEntry {
            time: chrono::Local::now().format("%H:%M:%S").to_string(),
            message: message.into(),
            detail,
        });
        if self.state.logs.len() > 500 {
            self.state.logs.pop_front();
        }
    }

    fn reload(&mut self, action: DesktopAction) -> anyhow::Result<()> {
        let config = ClientConfig::load(&self.paths)?;
        config.validate()?;
        if matches!(action, DesktopAction::ApplySaved) {
            if !config.server.is_configured() {
                self.stop();
                self.log("未设置远端地址，同步保持停止");
                return Ok(());
            }
            if !self.state.running && (self.manually_stopped || !config.sync.sync_switch_on) {
                return Ok(());
            }
        }
        anyhow::ensure!(config.server.is_configured(), "请先填写远端地址");
        // 新运行时准备好后再关闭旧引擎，避免初始化失败打断现有连接。
        let runtime = (self.state.running || matches!(action, DesktopAction::Restart))
            .then(Self::build_runtime)
            .transpose()?;
        self.reset_engine();
        if let Some(runtime) = runtime {
            self.runtime = runtime;
            self.log("正在重新加载配置并连接远端");
        }
        self.manually_stopped = false;
        self.start(config);
        Ok(())
    }

    fn build_runtime() -> std::io::Result<tokio::runtime::Runtime> {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .build()
    }

    fn start(&mut self, config: ClientConfig) {
        let sync = &config.sync;
        self.state.active_server = Some(ActiveRemote {
            address: config.server.server_address.clone(),
            kind: config.server.server_type,
            auto_upload: sync.sync_switch_on && sync.push_switch_on,
            auto_pull: sync.sync_switch_on && sync.pull_switch_on,
            history_sync: sync.history_sync_on,
        });
        self.state.status = Connection::Connecting;
        let paths = self.paths.clone();
        let no_proxy = self.no_proxy || !config.sync.use_system_proxy;
        let tx = self.tx.clone();
        let (command_tx, command_rx) = mpsc::channel(8);
        self.engine_task = Some(self.runtime.spawn(async move {
            let options = ConnectOptions {
                paths,
                config,
                clipboard: create_clipboard(),
                no_proxy,
            };
            match SyncEngine::connect(options).await {
                Ok(mut engine) => {
                    let mut events = engine.subscribe();
                    let _ = tx.send(Message::Ready);
                    let forward = tx.clone();
                    tokio::spawn(async move {
                        loop {
                            match events.recv().await {
                                Ok(event) => {
                                    if forward.send(Message::Event(event)).is_err() {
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
                        let _ = tx.send(Message::Failed(
                            "同步中断，请重新启动同步。",
                            format!("{error:#}"),
                        ));
                    }
                }
                Err(error) => {
                    let _ = tx.send(Message::Failed(
                        "无法连接远端，请检查地址、账号和网络后重试。",
                        format!("{error:#}"),
                    ));
                }
            }
        }));
        self.state.running = true;
        self.command_tx = Some(command_tx);
        self.log("正在连接服务器");
    }

    fn stop(&mut self) {
        if self.state.status != Connection::Stopped {
            self.log("已停止同步");
        }
        self.reset_engine();
    }

    fn reset_engine(&mut self) {
        if let Some(task) = self.engine_task.take() {
            task.abort();
        }
        self.command_tx = None;
        // 换掉通道，上一轮连接的晚到事件不会覆盖当前状态。
        (self.tx, self.rx) = mpsc::unbounded_channel();
        self.pending = None;
        self.state.pending = false;
        self.state.running = false;
        self.state.feedback = None;
        self.state.active_server = None;
        self.state.connection_error = None;
        self.state.status = Connection::Stopped;
    }

    fn failed(&mut self, summary: &str, detail: &str) {
        self.log_entry(summary, Some(detail.into()));
        self.state.connection_error = Some(summary.into());
        self.state.status = Connection::Failed;
    }

    fn send_command(&mut self, command: EngineCommand) {
        if self.state.command_unavailable().is_none()
            && self
                .command_tx
                .as_ref()
                .is_some_and(|tx| tx.try_send(command).is_ok())
        {
            self.pending = Some(command);
            self.state.pending = true;
            self.state.feedback = None;
        } else {
            self.state.feedback = Some(Feedback {
                text: self
                    .state
                    .command_unavailable()
                    .unwrap_or("同步任务未能接收操作，请重试")
                    .into(),
                error: true,
            });
        }
    }

    fn transfer(&mut self, direction: &str, kind: ProfileType, id: String, amount: Option<u64>) {
        let arrow = if direction == "已上传" {
            "↑"
        } else {
            "↓"
        };
        let mut message = format!("{arrow} {direction}{}", profile_label(kind));
        if let Some(n) = amount {
            let quantity = match kind {
                ProfileType::Text => format!("{n} 个字符"),
                _ if n < 1024 => format!("{n} B"),
                _ if n < 1048576 => format!("{:.1} KiB", n as f64 / 1024.),
                _ => format!("{:.1} MiB", n as f64 / 1048576.),
            };
            message.push_str(" · ");
            message.push_str(&quantity);
        }
        self.log_entry(message, Some(id));
        self.state.transfers.push_front((
            chrono::Local::now().format("%H:%M:%S").to_string(),
            direction.into(),
            kind,
        ));
        self.state.transfers.truncate(5);
        self.state.history_revision += 1;
    }

    pub fn tick(&mut self) {
        if self.snippets.updates.has_changed().unwrap_or(false) {
            self.state.snippets = self.snippets.updates.borrow_and_update().clone();
            self.state.revision += 1;
        }
        if self.files.updates.has_changed().unwrap_or(false) {
            self.state.files = self.files.updates.borrow_and_update().clone();
            self.state.revision += 1;
        }
        // 先取结束快照，再收完该任务的消息，避免失败原因到达前短暂显示“已停止”。
        let finished = self
            .engine_task
            .as_ref()
            .is_some_and(JoinHandle::is_finished);
        while let Ok(message) = self.rx.try_recv() {
            self.state.revision += 1;
            match message {
                Message::Ready => {
                    self.state.status = Connection::Ready;
                    self.log("✓ 服务器连接成功");
                    self.state.history_revision += 1;
                }
                Message::Failed(summary, detail) => self.failed(summary, &detail),
                Message::Event(event) => match event {
                    EngineEvent::Uploaded {
                        profile_id,
                        profile_type,
                        amount,
                    } => self.transfer("已上传", profile_type, profile_id, amount),
                    EngineEvent::Downloaded {
                        profile_id,
                        profile_type,
                        amount,
                    } => self.transfer("已拉取", profile_type, profile_id, amount),
                    EngineEvent::HistorySynced {
                        checked,
                        added,
                        updated,
                        processed_local,
                    } => {
                        let mut summary = String::from("✓ 历史记录同步完成");
                        for (label, n) in [
                            ("新增", added),
                            ("更新", updated),
                            ("处理本地变更", processed_local),
                        ] {
                            if n > 0 {
                                summary.push_str(&format!(" · {label} {n} 条"));
                            }
                        }
                        if added == 0 && updated == 0 && processed_local == 0 {
                            summary = "✓ 历史记录已是最新".into();
                        }
                        self.log_entry(
                            summary,
                            Some(format!("本次检查了 {checked} 条远端历史记录")),
                        );
                        self.state.history_revision += 1;
                    }
                    EngineEvent::Connected => {
                        self.state.status = Connection::Realtime;
                        self.log("✓ 实时同步已开启");
                    }
                    EngineEvent::Disconnected(reason) => {
                        self.state.status = Connection::Polling;
                        self.log(format!("实时连接已断开，继续轮询：{reason}"));
                    }
                    EngineEvent::Skipped(reason) => self.log(format!("已跳过：{reason}")),
                    EngineEvent::CommandFinished(result) => {
                        if let Some(command) = self.pending.take() {
                            self.state.pending = false;
                            let label = command_label(command);
                            self.state.feedback = Some(match result {
                                Ok(()) => {
                                    let text = format!("{label}：已处理");
                                    self.log(&text);
                                    Feedback { text, error: false }
                                }
                                Err(detail) => {
                                    self.log(detail);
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
        if finished {
            self.engine_task = None;
            self.command_tx = None;
            self.state.running = false;
            self.state.pending = false;
            self.pending = None;
            if self.state.status != Connection::Failed {
                self.state.status = Connection::Stopped;
            }
            self.state.revision += 1;
        }
    }
}

pub fn profile_label(kind: ProfileType) -> &'static str {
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
