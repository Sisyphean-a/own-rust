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
                "剪贴板中的一个或多个文件已不存在"
            );
        }
        self.activate()?;
        Ok(PendingPaste {
            content,
            deadline: Instant::now() + Duration::from_millis(600),
        })
    }

    pub fn complete(&self, paste: &PendingPaste) -> Result<bool> {
        if !self.is_active() || modifiers_held() {
            ensure!(
                Instant::now() < paste.deadline,
                "未能恢复原窗口焦点，或修饰键仍按住，未执行粘贴"
            );
            return Ok(false);
        }
        let clipboard = create_clipboard();
        write_local_history_replay(&paste.content).context("无法把条目写入剪贴板")?;
        let sequence = clipboard.sequence();
        ensure!(
            clipboard.is_local_history_replay()?,
            "剪贴板已被其他程序更新，未发送粘贴"
        );
        ensure!(
            self.is_active() && !modifiers_held() && clipboard.sequence() == sequence,
            "焦点、修饰键或剪贴板已变化，未发送粘贴"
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
        ensure!(thread != 0, "打开面板前的窗口已关闭");
        let focus = focused_control(thread);
        Ok(Self {
            window,
            thread,
            focus,
        })
    }

    fn activate(&self) -> Result<()> {
        let thread = unsafe { GetWindowThreadProcessId(self.window, None) };
        ensure!(thread == self.thread, "原窗口已关闭，未执行粘贴");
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

fn modifiers_held() -> bool {
    [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
        .into_iter()
        .any(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0)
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
        bail!("Windows 未接受自动粘贴（目标可能以管理员权限运行）；条目已放入剪贴板");
    }
    Ok(())
}
