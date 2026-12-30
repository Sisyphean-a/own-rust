use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use syncclipboard::client::clipboard::{
    ClipboardWrite, create_clipboard, write_local_history_replay,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
    SetForegroundWindow,
};

pub(super) struct PendingPaste {
    content: ClipboardWrite,
    deadline: Instant,
}

impl PasteTarget {
    pub fn start(&self, content: ClipboardWrite) -> Result<PendingPaste> {
        let paths = match &content {
            ClipboardWrite::Files(paths) => Some(paths),
            ClipboardWrite::FilesWithImage { files, .. } => Some(files),
            _ => None,
        };
        if let Some(paths) = paths {
            ensure!(
                paths.iter().all(|path| path.exists()),
                "未粘贴：找不到部分文件。请确认文件位置后重新复制。"
            );
        }
        self.activate()?;
        Ok(PendingPaste {
            content,
            deadline: Instant::now() + Duration::from_millis(600),
        })
    }

    pub fn complete(&self, paste: &PendingPaste) -> Result<bool> {
        if !self.is_active() {
            ensure!(
                Instant::now() < paste.deadline,
                "未粘贴：未能切回原输入位置。请点击要粘贴的位置，再打开面板。"
            );
            return Ok(false);
        }
        if let Some(key) = held_modifier() {
            ensure!(
                Instant::now() < paste.deadline,
                "未粘贴：{key} 键仍按着。请松开后重试。"
            );
            return Ok(false);
        }
        let clipboard = create_clipboard();
        write_local_history_replay(&paste.content)
            .context("未粘贴：无法写入系统剪贴板，请稍后重试")?;
        let sequence = clipboard.sequence();
        ensure!(
            clipboard
                .is_local_history_replay()
                .context("未粘贴：无法核对剪贴板内容，请重试")?,
            "未粘贴：剪贴板内容已被替换。请重新选择记录粘贴。"
        );
        ensure!(
            self.is_active(),
            "未粘贴：输入焦点已改变。请点击要粘贴的位置，再打开面板。"
        );
        if let Some(key) = held_modifier() {
            bail!("未粘贴：检测到 {key} 键按下。请松开后重试。");
        }
        ensure!(
            clipboard.sequence() == sequence,
            "未粘贴：剪贴板刚刚又有更新。请重新选择记录粘贴。"
        );
        send_paste()?;
        Ok(true)
    }
}

pub(super) struct PasteTarget {
    window: HWND,
    thread: u32,
    focus: Option<HWND>,
}

impl PasteTarget {
    pub fn new(window: HWND) -> Result<Self> {
        let thread = unsafe { GetWindowThreadProcessId(window, None) };
        ensure!(
            thread != 0,
            "原窗口已关闭。请点击要粘贴的位置，再打开面板。"
        );
        let focus = focused_control(thread);
        Ok(Self {
            window,
            thread,
            focus,
        })
    }

    fn activate(&self) -> Result<()> {
        let thread = unsafe { GetWindowThreadProcessId(self.window, None) };
        ensure!(
            thread == self.thread,
            "未粘贴：原窗口已关闭。请在目标窗口重新打开面板。"
        );
        // 跨线程激活可能异步完成，只有实际恢复焦点后才写入剪贴板。
        let _ = unsafe { SetForegroundWindow(self.window) };
        Ok(())
    }

    fn is_active(&self) -> bool {
        (unsafe { GetForegroundWindow() }) == self.window
            && (unsafe { GetWindowThreadProcessId(self.window, None) }) == self.thread
            && self
                .focus
                .is_none_or(|hwnd| focused_control(self.thread) == Some(hwnd))
    }
}

fn focused_control(thread: u32) -> Option<HWND> {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetGUIThreadInfo(thread, &mut info) }.ok()?;
    (!info.hwndFocus.is_invalid()).then_some(info.hwndFocus)
}

fn held_modifier() -> Option<&'static str> {
    [
        (VK_CONTROL, "Ctrl"),
        (VK_SHIFT, "Shift"),
        (VK_MENU, "Alt"),
        (VK_LWIN, "左 Win"),
        (VK_RWIN, "右 Win"),
    ]
    .into_iter()
    .find_map(|(key, name)| (unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0).then_some(name))
}

fn send_paste() -> Result<()> {
    let key = |vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let v = VIRTUAL_KEY(b'V' as u16);
    let events = [
        key(VK_CONTROL, Default::default()),
        key(v, Default::default()),
        key(v, KEYEVENTF_KEYUP),
        key(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    let sent = unsafe { SendInput(&events, size_of::<INPUT>() as i32) };
    if sent != events.len() as u32 {
        if sent != 0 {
            unsafe { SendInput(&events[2..], size_of::<INPUT>() as i32) };
        }
        bail!("Windows 未完整发送 Ctrl+V。内容已复制，若未粘贴请手动按 Ctrl+V。");
    }
    Ok(())
}
