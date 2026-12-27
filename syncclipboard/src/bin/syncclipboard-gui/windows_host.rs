//! Windows 桌面后台：保持同步和托盘，按需启动图形进程。

use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;

use anyhow::{Context, anyhow};
use syncclipboard::client::config::AppPaths;
use syncclipboard::client::desktop::tray::{DesktopTray, TrayAction};
use syncclipboard::client::desktop::{
    DesktopAction, DesktopController, DesktopState, ViewerUpdate,
};
use syncclipboard::client::platform::acquire_instance;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, KillTimer, MSG, SetTimer, TranslateMessage,
};

use super::quick_history::{self, QuickHistory};

pub(super) fn run(paths: AppPaths, no_proxy: bool, show: bool) -> anyhow::Result<()> {
    let Some(_instance) = acquire_instance()? else {
        return Ok(());
    };
    let root = paths.root.clone();
    let exe = std::env::current_exe().context("无法定位桌面程序")?;
    let tray = DesktopTray::new().context("无法创建系统托盘")?;
    let mut controller = DesktopController::new(paths.clone(), no_proxy)?;
    let mut tray = tray;
    if let Err(error) = tray.sync_state(controller.state.running) {
        controller.handle(DesktopAction::Log(format!("无法更新托盘菜单：{error:#}")));
    }
    let mut history = match QuickHistory::new(paths) {
        Ok(history) => {
            if history.waiting_for_hotkey() {
                controller.handle(DesktopAction::Log(
                    "Ctrl+` 已被占用；释放后会自动启用本地剪贴板面板".into(),
                ));
            }
            Some(history)
        }
        Err(error) => {
            let message = format!("本地剪贴板历史未启动：{error:#}");
            controller.handle(DesktopAction::Log(message.clone()));
            let _ = notify_rust::Notification::new()
                .summary("本地剪贴板历史")
                .body(&message)
                .show();
            None
        }
    };
    let mut viewer = None;
    let mut last_conflict = None;
    if show {
        open_viewer(&mut viewer, &mut controller, &exe, &root, no_proxy);
    }

    // Windows 线程负责托盘消息；匿名管道的阻塞读写都在子进程专属线程里。
    let timer = unsafe { SetTimer(None, 0, 250, None) };
    if timer == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut message = MSG::default();
    let result: anyhow::Result<()> = 'messages: loop {
        match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
            -1 => break Err(std::io::Error::last_os_error().into()),
            0 => break Ok(()),
            _ => unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            },
        }
        if let Some(history) = &mut history {
            if let Err(error) = history.handle(&message, &exe, &root) {
                let message = format!("无法打开本地剪贴板面板：{error:#}");
                controller.handle(DesktopAction::Log(message.clone()));
                quick_history::show_error(&message);
            }
            history.poll(|error| controller.handle(DesktopAction::Log(error)));
        }
        if let Some(window) = &mut viewer {
            let drained = loop {
                match window.actions.try_recv() {
                    Ok(request) => controller.handle(request),
                    Err(mpsc::TryRecvError::Empty) => break false,
                    Err(mpsc::TryRecvError::Disconnected) => break true,
                }
            };
            match window.child.try_wait() {
                Ok(Some(status)) if drained => {
                    if !status.success() {
                        controller
                            .handle(DesktopAction::Log(format!("图形窗口异常退出：{status}")));
                    }
                    viewer = None;
                }
                Ok(_) => (),
                Err(error) => break Err(error.into()),
            }
        }
        controller.tick();
        let conflict = controller
            .state
            .files
            .conflicts
            .first()
            .map(|c| (c.task.clone(), c.path.clone(), c.version, c.local.clone()));
        if conflict.is_some() && conflict != last_conflict && viewer.is_none() {
            open_viewer(&mut viewer, &mut controller, &exe, &root, no_proxy);
        }
        last_conflict = conflict;
        for action in tray.actions() {
            match action {
                TrayAction::Toggle => controller.handle(if controller.state.running {
                    DesktopAction::Stop
                } else {
                    DesktopAction::Start
                }),
                TrayAction::Restart => controller.handle(DesktopAction::Restart),
                TrayAction::Show => {
                    open_viewer(&mut viewer, &mut controller, &exe, &root, no_proxy)
                }
                TrayAction::Exit => break 'messages Ok(()),
            }
        }
        if let Err(error) = tray.sync_state(controller.state.running) {
            controller.handle(DesktopAction::Log(format!("无法更新托盘菜单：{error:#}")));
        }
        if let Some(window) = &mut viewer {
            window.publish(&controller.state);
        }
    };
    let _ = unsafe { KillTimer(None, timer) };
    result
}

fn open_viewer(
    viewer: &mut Option<Viewer>,
    controller: &mut DesktopController,
    exe: &Path,
    root: &Path,
    no_proxy: bool,
) {
    if let Some(window) = viewer {
        window.focus = true;
        return;
    }
    match Viewer::spawn(exe, root, no_proxy) {
        Ok(window) => *viewer = Some(window),
        Err(error) => {
            controller.handle(DesktopAction::Log(format!("无法打开图形窗口：{error:#}")));
            use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
            let text = windows::core::HSTRING::from(format!("无法打开图形窗口：{error:#}"));
            unsafe {
                MessageBoxW(None, &text, windows::core::w!("剪贴板同步"), MB_ICONERROR);
            }
        }
    }
}

struct Viewer {
    child: Child,
    actions: mpsc::Receiver<DesktopAction>,
    updates: mpsc::SyncSender<ViewerUpdate>,
    last_revision: Option<u64>,
    focus: bool,
}

impl Viewer {
    fn spawn(exe: &Path, root: &Path, no_proxy: bool) -> anyhow::Result<Self> {
        let mut command = Command::new(exe);
        command.arg("--agent-view").arg("--data-dir").arg(root);
        if no_proxy {
            command.arg("--no-proxy");
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("无法启动 {}", exe.display()))?;
        let mut input = BufWriter::new(
            child
                .stdin
                .take()
                .ok_or_else(|| anyhow!("缺少图形进程输入管道"))?,
        );
        let output = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| anyhow!("缺少图形进程输出管道"))?,
        );
        let (requests, actions) = mpsc::sync_channel(16);
        let (updates, state_rx) = mpsc::sync_channel::<ViewerUpdate>(1);
        thread::spawn(move || {
            for line in output.lines() {
                let Ok(line) = line else { break };
                let Ok(request) = serde_json::from_str(&line) else {
                    break;
                };
                if requests.send(request).is_err() {
                    break;
                }
            }
        });
        thread::spawn(move || {
            for state in state_rx {
                if serde_json::to_writer(&mut input, &state).is_err()
                    || input.write_all(b"\n").is_err()
                    || input.flush().is_err()
                {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            actions,
            updates,
            last_revision: None,
            focus: false,
        })
    }

    fn publish(&mut self, state: &DesktopState) {
        if self.last_revision == Some(state.revision) && !self.focus {
            return;
        }
        if self
            .updates
            .try_send(ViewerUpdate {
                state: state.clone(),
                focus: self.focus,
            })
            .is_ok()
        {
            self.last_revision = Some(state.revision);
            self.focus = false;
        }
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
