//! Windows 本地剪贴板历史宿主，与同步历史和远端完全分开。

#[path = "quick_history/panel.rs"]
mod panel;
#[path = "quick_history/paste.rs"]
mod paste;
#[path = "quick_history/position.rs"]
mod position;
#[path = "quick_history/store.rs"]
mod store;
#[path = "quick_history/thumbnails.rs"]
mod thumbnails;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use syncclipboard::client::clipboard::{HistoryCapture, create_clipboard, read_for_local_history};
use windows::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, HWND};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VIRTUAL_KEY, VK_OEM_3,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DestroyWindow, GetForegroundWindow, HWND_MESSAGE,
    MB_ICONERROR, MSG, MessageBoxW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLIPBOARDUPDATE, WM_HOTKEY,
};
use windows::core::{HSTRING, w};

pub use panel::run_panel;
use store::Store;
pub(crate) use store::compression::saved_bytes;

const HOTKEY_ID: i32 = 0x5343;

fn db_path(root: &Path) -> PathBuf {
    root.join("data").join("local-clipboard.db")
}

pub(super) fn show_error(message: &str) {
    let text = HSTRING::from(message);
    unsafe { MessageBoxW(None, &text, w!("本地剪贴板历史"), MB_ICONERROR) };
}

pub(super) struct QuickHistory {
    window: Listener,
    hotkey: Hotkey,
    wake: Option<SyncSender<()>>,
    errors: Receiver<String>,
    worker: Option<JoinHandle<()>>,
    compression: store::compression::Worker,
    panel: Option<Child>,
}

impl QuickHistory {
    pub fn new(paths: syncclipboard::client::config::AppPaths) -> Result<Self> {
        let clipboard = create_clipboard();
        let window = Listener::new()?;
        let hotkey = Hotkey::register(VK_OEM_3)?;
        let mut store = Store::open(&db_path(&paths.root))?;
        let (wake, changed) = mpsc::sync_channel(1);
        let (report, errors) = mpsc::channel();
        let compression = store::compression::Worker::start(paths, report.clone())?;
        let worker = thread::Builder::new()
            .name("local-clipboard".into())
            .spawn(move || {
                let mut previous = None;
                while changed.recv().is_ok() {
                    let sequence = clipboard.sequence();
                    if sequence == 0 || previous == Some(sequence) {
                        continue;
                    }
                    let result = read_for_local_history(sequence).and_then(|snapshot| {
                        // 不把格式标记与另一时刻的载荷混在一起。
                        if clipboard.sequence() == sequence {
                            match snapshot {
                                HistoryCapture::Snapshot(snapshot) => store.record(snapshot)?,
                                HistoryCapture::OriginalImage(bytes) => {
                                    store.record_image(bytes)?
                                }
                            }
                            previous = Some(sequence);
                        }
                        Ok(())
                    });
                    if let Err(error) = result {
                        let _ = report.send(format!("本地剪贴板采集失败：{error:#}"));
                    }
                }
            })?;
        let history = Self {
            window,
            hotkey,
            wake: Some(wake),
            errors,
            worker: Some(worker),
            compression,
            panel: None,
        };
        history.capture();
        Ok(history)
    }

    pub fn handle(&mut self, message: &MSG, exe: &Path, root: &Path) -> Result<()> {
        if message.hwnd == self.window.0 && message.message == WM_CLIPBOARDUPDATE {
            self.capture();
        } else if message.message == WM_HOTKEY && message.wParam.0 == HOTKEY_ID as usize {
            self.capture();
            self.open_panel(exe, root)?;
        }
        Ok(())
    }

    fn capture(&self) {
        if let Some(wake) = &self.wake {
            let _ = wake.try_send(());
        }
    }

    pub fn waiting_for_hotkey(&self) -> bool {
        matches!(self.hotkey, Hotkey::Waiting(_))
    }

    pub fn poll(&mut self, mut log: impl FnMut(String)) {
        match self.hotkey.retry(VK_OEM_3, Instant::now()) {
            Ok(true) => log("已重新注册 Ctrl+`，本地剪贴板面板可用".into()),
            Ok(false) => (),
            Err(error) => log(format!("无法注册本地剪贴板快捷键：{error:#}")),
        }
        for error in self.errors.try_iter() {
            log(error);
        }
        if let Err(error) = self.reap_panel() {
            log(format!("本地剪贴板面板退出异常：{error:#}"));
        }
    }

    fn reap_panel(&mut self) -> Result<()> {
        if let Some(child) = &mut self.panel
            && let Some(status) = child.try_wait()?
        {
            self.panel = None;
            ensure!(status.success(), "{status}");
        }
        Ok(())
    }

    fn open_panel(&mut self, exe: &Path, root: &Path) -> Result<()> {
        self.reap_panel()?;
        if self.panel.is_some() {
            return Ok(());
        }
        let target = unsafe { GetForegroundWindow() };
        ensure!(!target.is_invalid(), "没有可接收粘贴的前台窗口");
        let cursor = position::snapshot_cursor()?;
        let child = Command::new(exe)
            .arg("--quick-history-target")
            .arg((target.0 as isize).to_string())
            .arg(cursor.x.to_string())
            .arg(cursor.y.to_string())
            .arg("--data-dir")
            .arg(root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("无法启动本地剪贴板面板")?;
        // 若系统已把本次热键的前台权限给宿主，将权限交给面板子进程。
        let _ = unsafe { AllowSetForegroundWindow(child.id()) };
        self.panel = Some(child);
        Ok(())
    }
}

impl Drop for QuickHistory {
    fn drop(&mut self) {
        if let Some(mut child) = self.panel.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.compression.stop();
        self.wake.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Listener(HWND);

impl Listener {
    fn new() -> Result<Self> {
        let window = Self(
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!(""),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )
            }
            .context("无法创建剪贴板监听窗口")?,
        );
        unsafe { AddClipboardFormatListener(window.0) }.context("无法监听剪贴板变化")?;
        Ok(window)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        unsafe {
            let _ = RemoveClipboardFormatListener(self.0);
            let _ = DestroyWindow(self.0);
        }
    }
}

enum Hotkey {
    Registered,
    Waiting(Instant),
    Unavailable,
}

impl Hotkey {
    fn register(key: VIRTUAL_KEY) -> Result<Self> {
        let result = unsafe {
            RegisterHotKey(
                None,
                HOTKEY_ID,
                MOD_CONTROL | MOD_NOREPEAT,
                u32::from(key.0),
            )
        };
        match result {
            Ok(()) => Ok(Self::Registered),
            Err(error) if error.code() == ERROR_HOTKEY_ALREADY_REGISTERED.to_hresult() => {
                Ok(Self::Waiting(Instant::now() + Duration::from_secs(1)))
            }
            Err(error) => Err(error).context("注册本地剪贴板快捷键失败"),
        }
    }

    fn retry(&mut self, key: VIRTUAL_KEY, now: Instant) -> Result<bool> {
        if !matches!(self, Self::Waiting(deadline) if now >= *deadline) {
            return Ok(false);
        }
        *self = Self::Unavailable;
        *self = Self::register(key)?;
        Ok(matches!(self, Self::Registered))
    }
}

impl Drop for Hotkey {
    fn drop(&mut self) {
        if matches!(self, Self::Registered) {
            let _ = unsafe { UnregisterHotKey(None, HOTKEY_ID) };
        }
    }
}

#[cfg(test)]
#[test]
fn hotkey_recovers_after_another_thread_releases_it() -> Result<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_F24;

    thread::scope(|scope| {
        let (armed, observed) = mpsc::channel();
        let (release, holder) = mpsc::channel();
        let other = scope.spawn(move || -> Result<()> {
            let hotkey = Hotkey::register(VK_F24)?;
            armed.send(matches!(hotkey, Hotkey::Registered))?;
            let _ = holder.recv();
            drop(hotkey);
            Ok(())
        });
        ensure!(observed.recv()?, "测试快捷键已被外部程序占用");
        let mut hotkey = Hotkey::register(VK_F24)?;
        let Hotkey::Waiting(deadline) = hotkey else {
            anyhow::bail!("快捷键冲突没有进入等待状态");
        };
        release.send(())?;
        other.join().expect("快捷键测试线程异常")?;
        assert!(hotkey.retry(VK_F24, deadline)?);
        Ok(())
    })
}
