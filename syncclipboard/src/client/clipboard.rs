//! 系统剪贴板读写。
//!
//! Windows 和 Linux 优先读取文件列表，其次文本/图片；写入支持文本、PNG 图片和文件列表。

#[cfg(not(windows))]
mod arboard_clipboard;
#[cfg(windows)]
#[path = "clipboard/windows.rs"]
mod platform;

#[cfg(not(windows))]
use arboard_clipboard::platform_read;
#[cfg(all(windows, feature = "gui"))]
pub use platform::{read_for_local_history, write_local_history_replay};

use std::path::PathBuf;

use anyhow::Result;

use crate::core::owner_filter::WindowInfo;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardSnapshot {
    Empty,
    Text(String),
    Image {
        rgba: Vec<u8>,
        width: usize,
        height: usize,
    },
    Files(Vec<PathBuf>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardContent {
    pub snapshot: ClipboardSnapshot,
    pub owner: Option<WindowInfo>,
    pub move_effect: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardWrite {
    Text(String),
    ImagePng(Vec<u8>),
    Files(Vec<PathBuf>),
    /// 同时提供文件列表与图片数据，兼容只读取图片的接收方。
    FilesWithImage {
        files: Vec<PathBuf>,
        image: Vec<u8>,
    },
    Empty,
}

pub trait Clipboard: Send + Sync {
    fn read(&self) -> Result<ClipboardSnapshot>;
    fn read_content(&self) -> Result<ClipboardContent> {
        Ok(ClipboardContent {
            snapshot: self.read()?,
            owner: None,
            move_effect: false,
        })
    }
    fn write(&self, content: &ClipboardWrite) -> Result<()>;
    fn write_synced(&self, content: &ClipboardWrite) -> Result<()> {
        self.write(content)
    }
    fn is_local_history_replay(&self) -> Result<bool> {
        Ok(false)
    }
    /// 系统剪贴板变化序号；不支持时返回 0。
    fn sequence(&self) -> u64;
}

pub fn create_clipboard() -> std::sync::Arc<dyn Clipboard> {
    std::sync::Arc::new(SystemClipboard::default())
}

#[derive(Default)]
pub struct SystemClipboard {
    // Linux 的接收方需要剪贴板所有者保持存活，不能在写入后立即关闭句柄。
    #[cfg(target_os = "linux")]
    clipboard: std::sync::Mutex<Option<arboard::Clipboard>>,
}

impl Clipboard for SystemClipboard {
    fn read(&self) -> Result<ClipboardSnapshot> {
        #[cfg(windows)]
        return platform::read();
        #[cfg(not(windows))]
        self.with_arboard(platform_read)
    }

    fn read_content(&self) -> Result<ClipboardContent> {
        #[cfg(windows)]
        return platform::read_content();
        #[cfg(not(windows))]
        Ok(ClipboardContent {
            snapshot: self.read()?,
            owner: None,
            move_effect: false,
        })
    }

    fn write(&self, content: &ClipboardWrite) -> Result<()> {
        #[cfg(windows)]
        return platform::write(content);
        #[cfg(not(windows))]
        self.write_arboard(content)
    }

    #[cfg(windows)]
    fn write_synced(&self, content: &ClipboardWrite) -> Result<()> {
        platform::write_synced(content)
    }

    #[cfg(windows)]
    fn is_local_history_replay(&self) -> Result<bool> {
        platform::is_local_history_replay()
    }

    fn sequence(&self) -> u64 {
        platform_sequence()
    }
}

#[cfg(windows)]
fn platform_sequence() -> u64 {
    platform::sequence()
}

#[cfg(not(windows))]
fn platform_sequence() -> u64 {
    0
}
