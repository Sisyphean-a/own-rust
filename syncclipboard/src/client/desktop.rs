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
    BuiltIn,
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
            Self::BuiltIn => "仅内置服务端",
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

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct DesktopState {
    pub status: Connection,
    pub connection_error: Option<String>,
    pub active_server: Option<ActiveRemote>,
    pub running: bool,
    pub builtin_running: bool,
    pub pending: bool,
    pub feedback: Option<Feedback>,
    pub builtin_error: Option<Feedback>,
    pub transfers: VecDeque<(String, String, ProfileType)>,
    pub logs: VecDeque<String>,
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
    Start,
    Stop,
    Command(EngineCommand),
    ClearLogs,
    Log(String),
}

enum Message {
    Ready,
    Failed(&'static str, String),
    BuiltInFailed(String),
    Event(EngineEvent),
}

pub struct DesktopController {
    paths: AppPaths,
    no_proxy: bool,
    runtime: tokio::runtime::Runtime,
    pub state: DesktopState,
    pending: Option<EngineCommand>,
    tx: mpsc::UnboundedSender<Message>,
    rx: mpsc::UnboundedReceiver<Message>,
    command_tx: Option<mpsc::Sender<EngineCommand>>,
    engine_task: Option<JoinHandle<()>>,
    builtin_task: Option<JoinHandle<()>>,
}

impl DesktopController {
    pub fn new(paths: AppPaths, no_proxy: bool) -> anyhow::Result<Self> {
        let config = ClientConfig::load(&paths)?;
        let (tx, rx) = mpsc::unbounded_channel();
        let mut result = Self {
            paths,
            no_proxy,
            tx,
            rx,
            state: DesktopState::default(),
            pending: None,
            runtime: tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()?,
            command_tx: None,
            engine_task: None,
            builtin_task: None,
        };
        result.log(format!("数据目录：{}", result.paths.root.display()));
        if config.sync.sync_switch_on || config.built_in_server.switch_on {
            result.start(config);
        }
        Ok(result)
    }

    pub fn handle(&mut self, action: DesktopAction) {
        match action {
            DesktopAction::Start => match ClientConfig::load(&self.paths).and_then(|config| {
                config.validate()?;
                Ok(config)
            }) {
                Ok(config) => self.start(config),
                Err(error) => {
                    self.stop();
                    self.failed("无法启动同步，请检查设置或查看日志。", &error.to_string());
                }
            },
            DesktopAction::Stop => self.stop(),
            DesktopAction::Command(command) => self.send_command(command),
            DesktopAction::ClearLogs => self.state.logs.clear(),
            DesktopAction::Log(message) => self.log(message),
        }
        self.state.revision += 1;
    }

    fn log(&mut self, message: impl Into<String>) {
        let time = chrono::Local::now().format("%H:%M:%S");
        self.state
            .logs
            .push_back(format!("[{time}] {}", message.into()));
        if self.state.logs.len() > 500 {
            self.state.logs.pop_front();
        }
    }

    fn start(&mut self, config: ClientConfig) {
        self.stop();
        if let Err(error) = config.validate() {
            self.failed("无法启动同步，请检查设置或查看日志。", &error.to_string());
            return;
        }
        if config.built_in_server.switch_on {
            match config.built_in_server.to_server_config(&self.paths) {
                Ok(server_config) => {
                    let tx = self.tx.clone();
                    self.builtin_task = Some(self.runtime.spawn(async move {
                        if let Err(error) = crate::server::run(server_config).await {
                            let _ = tx.send(Message::BuiltInFailed(format!("{error:#}")));
                        }
                    }));
                    self.state.builtin_running = true;
                    self.log(format!(
                        "正在启动内置服务端，端口 {}",
                        config.built_in_server.port
                    ));
                }
                Err(error) => self.failed("内置服务端配置无效，请检查设置。", &error.to_string()),
            }
        }
        if !config.server.is_configured() {
            if self.state.builtin_running {
                self.state.status = Connection::BuiltIn;
            }
            return;
        }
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
        self.log("正在连接远端服务");
    }

    fn stop(&mut self) {
        if let Some(task) = self.engine_task.take() {
            task.abort();
        }
        if let Some(task) = self.builtin_task.take() {
            task.abort();
        }
        self.command_tx = None;
        // 换掉通道，上一轮连接的晚到事件不会覆盖当前状态。
        (self.tx, self.rx) = mpsc::unbounded_channel();
        self.pending = None;
        self.state.pending = false;
        self.state.running = false;
        self.state.builtin_running = false;
        self.state.feedback = None;
        self.state.active_server = None;
        self.state.connection_error = None;
        self.state.builtin_error = None;
        if self.state.status != Connection::Stopped {
            self.log("已停止同步");
        }
        self.state.status = Connection::Stopped;
    }

    fn failed(&mut self, summary: &str, detail: &str) {
        self.log(format!("{summary} 诊断：{detail}"));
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

    fn transfer(&mut self, direction: &str, kind: ProfileType, id: &str) {
        self.log(format!("{direction} · {} · {id}", profile_label(kind)));
        self.state.transfers.push_front((
            chrono::Local::now().format("%H:%M:%S").to_string(),
            direction.into(),
            kind,
        ));
        self.state.transfers.truncate(5);
        self.state.history_revision += 1;
    }

    pub fn tick(&mut self) {
        while let Ok(message) = self.rx.try_recv() {
            self.state.revision += 1;
            match message {
                Message::Ready => {
                    self.state.status = Connection::Ready;
                    self.log("已连接远端服务");
                    self.state.history_revision += 1;
                }
                Message::Failed(summary, detail) => self.failed(summary, &detail),
                Message::BuiltInFailed(detail) => {
                    let summary = "内置服务端运行失败，请检查端口、证书设置或查看日志。";
                    if self.state.running {
                        self.log(format!("{summary} 诊断：{detail}"));
                        self.state.builtin_error = Some(Feedback {
                            text: summary.into(),
                            error: true,
                        });
                    } else {
                        self.failed(summary, &detail);
                    }
                }
                Message::Event(event) => match event {
                    EngineEvent::Uploaded {
                        profile_id,
                        profile_type,
                    } => self.transfer("已上传", profile_type, &profile_id),
                    EngineEvent::Downloaded {
                        profile_id,
                        profile_type,
                    } => self.transfer("已拉取", profile_type, &profile_id),
                    EngineEvent::HistorySynced { records } => {
                        self.log(format!("已同步历史记录（{records} 条）"));
                        self.state.history_revision += 1;
                    }
                    EngineEvent::Connected => {
                        self.state.status = Connection::Realtime;
                        self.log("实时连接已建立");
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
        if self
            .engine_task
            .as_ref()
            .is_some_and(JoinHandle::is_finished)
        {
            self.engine_task = None;
            self.command_tx = None;
            self.state.running = false;
            self.state.pending = false;
            self.pending = None;
            if self.state.status != Connection::Failed {
                self.state.status = if self.state.builtin_running {
                    Connection::BuiltIn
                } else {
                    Connection::Stopped
                };
            }
            self.state.revision += 1;
        }
        if self
            .builtin_task
            .as_ref()
            .is_some_and(JoinHandle::is_finished)
        {
            self.builtin_task = None;
            self.state.builtin_running = false;
            if self.state.status == Connection::BuiltIn {
                self.failed("内置服务端已退出，请检查设置后重新启动。", "后台任务已结束");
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
