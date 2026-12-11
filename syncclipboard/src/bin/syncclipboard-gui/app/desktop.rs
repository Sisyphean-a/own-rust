use std::time::Instant;

use eframe::egui;
use syncclipboard::client::config::AppPaths;
#[cfg(windows)]
use syncclipboard::client::desktop::ViewerUpdate;
use syncclipboard::client::desktop::{Connection, DesktopAction, DesktopState};
#[cfg(not(windows))]
use syncclipboard::client::desktop::{
    DesktopController,
    tray::{DesktopTray, TrayAction},
};
use syncclipboard::client::sync::EngineCommand;

pub(super) struct DesktopSession {
    pub(super) state: DesktopState,
    pub(super) connecting_since: Option<Instant>,
    pub(super) pending_since: Option<Instant>,
    history_changed: bool,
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
}

impl DesktopSession {
    pub(super) fn new(paths: &AppPaths, no_proxy: bool) -> anyhow::Result<Self> {
        #[cfg(not(windows))]
        let controller = DesktopController::new(paths.clone(), no_proxy)?;
        #[cfg(windows)]
        let _ = (paths, no_proxy);
        Ok(Self {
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
            connecting_since: None,
            pending_since: None,
            history_changed: false,
        })
    }

    pub(super) fn action(&mut self, action: DesktopAction) {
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
        self.history_changed |= state.history_revision != self.state.history_revision;
        self.state = state;
    }

    pub(super) fn log(&mut self, message: impl Into<String>) {
        self.action(DesktopAction::Log(message.into()));
    }
    pub(super) fn stop_sync(&mut self) {
        self.action(DesktopAction::Stop);
    }

    pub(super) fn restart_sync(&mut self) {
        self.action(DesktopAction::Restart);
    }

    pub(super) fn running(&self) -> bool {
        self.state.running
    }

    pub(super) fn command_unavailable(&self) -> Option<&'static str> {
        self.state.command_unavailable()
    }

    pub(super) fn send_command(&mut self, command: EngineCommand) {
        self.action(DesktopAction::Command(command));
    }

    pub(super) fn take_history_changed(&mut self) -> bool {
        std::mem::take(&mut self.history_changed)
    }

    pub(super) fn tick(&mut self, ctx: &egui::Context) {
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
                    Ok(mut tray) => {
                        if let Err(error) = tray.sync_state(self.state.running) {
                            self.log(format!("无法更新托盘菜单：{error:#}"));
                        }
                        self.tray = Some(tray);
                    }
                    Err(error) => self.log(format!("无法创建系统托盘：{error:#}")),
                }
            }
            let running = self.state.running;
            let mut tray_error = None;
            if let Some(tray) = &mut self.tray {
                if let Err(error) = tray.sync_state(running) {
                    tray_error = Some(error);
                }
            }
            if let Some(error) = tray_error {
                self.log(format!("无法更新托盘菜单：{error:#}"));
            }
            let actions = self
                .tray
                .as_ref()
                .map(|tray| tray.actions())
                .unwrap_or_default();
            for action in actions {
                match action {
                    TrayAction::Show => show_window(ctx),
                    TrayAction::Toggle => {
                        if self.state.running {
                            self.stop_sync();
                        } else {
                            self.action(DesktopAction::Start);
                        }
                    }
                    TrayAction::Restart => self.action(DesktopAction::Restart),
                    TrayAction::Exit => {
                        self.allow_close = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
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

fn show_window(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
}
