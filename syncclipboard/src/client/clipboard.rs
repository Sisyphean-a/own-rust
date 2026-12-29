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
#[cfg(windows)]
pub use platform::copy_private_text;
#[cfg(all(windows, feature = "gui"))]
pub use platform::{HistoryCapture, read_for_local_history, write_local_history_replay};

/// 非 Windows 平台没有可靠的私有剪贴板排除机制，显式报错而不是静默写入。
#[cfg(not(windows))]
pub fn copy_private_text(_text: &str) -> Result<()> {
    bail!("当前平台没有可靠的私有文本剪贴板复制机制")
}

use std::path::PathBuf;

use crate::core::profile::Profile;
use anyhow::{Result, anyhow, bail};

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

impl ClipboardWrite {
    /// 同步拉取和手动复制历史共用原始内容，不能用文件名或文本摘要代替。
    pub async fn from_profile(profile: &mut Profile) -> Result<Self> {
        let local = profile.localize().await?;
        Ok(match profile {
            Profile::Text(_) => ClipboardWrite::Text(local.text),
            Profile::Image(_) => {
                let path = local
                    .file_paths
                    .first()
                    .ok_or_else(|| anyhow!("图片 profile 缺少本地文件"))?;
                let bytes = tokio::fs::read(path).await?;
                ClipboardWrite::ImagePng(bytes)
            }
            Profile::File(_) | Profile::Group(_) => {
                if local.file_paths.iter().any(|path| !path.exists()) {
                    bail!("写入剪贴板的文件不存在");
                }
                ClipboardWrite::Files(local.file_paths)
            }
        })
    }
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
