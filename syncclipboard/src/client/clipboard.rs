//! 系统剪贴板读写。
//!
//! Windows 和 Linux 优先读取文件列表，其次文本/图片；写入支持文本、PNG 图片和文件列表。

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

    fn sequence(&self) -> u64 {
        platform_sequence()
    }
}

#[cfg(windows)]
mod platform {
    use std::path::PathBuf;
    use std::ptr;

    use anyhow::{Context, Result, bail};
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
        OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{
        GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    use windows::Win32::UI::Shell::{DROPFILES, DragQueryFileW, HDROP};

    use super::{ClipboardSnapshot, ClipboardWrite};

    const CF_HDROP_FORMAT: u32 = 15;

    pub(super) fn read() -> Result<ClipboardSnapshot> {
        if let Some(files) = read_files()?
            && !files.is_empty()
        {
            return Ok(ClipboardSnapshot::Files(files));
        }

        let mut clipboard = arboard::Clipboard::new().context("无法打开系统剪贴板")?;
        let text = clipboard.get_text().ok();
        if let Some(text) = text {
            return Ok(ClipboardSnapshot::Text(text));
        }
        if let Ok(image) = clipboard.get_image()
            && image.width > 0
            && image.height > 0
        {
            return Ok(ClipboardSnapshot::Image {
                rgba: image.bytes.into_owned(),
                width: image.width,
                height: image.height,
            });
        }
        Ok(ClipboardSnapshot::Empty)
    }

    pub(super) fn write(content: &ClipboardWrite) -> Result<()> {
        match content {
            ClipboardWrite::Text(text) => {
                let mut clipboard = arboard::Clipboard::new().context("无法打开系统剪贴板")?;
                clipboard
                    .set_text(text.clone())
                    .context("写入剪贴板文本失败")?;
                Ok(())
            }
            ClipboardWrite::ImagePng(bytes) => {
                let image = image::load_from_memory(bytes)
                    .context("无法解码剪贴板图片")?
                    .to_rgba8();
                let (width, height) = image.dimensions();
                let mut clipboard = arboard::Clipboard::new().context("无法打开系统剪贴板")?;
                clipboard
                    .set_image(arboard::ImageData {
                        width: width as usize,
                        height: height as usize,
                        bytes: image.into_raw().into(),
                    })
                    .context("写入剪贴板图片失败")?;
                Ok(())
            }
            ClipboardWrite::Files(files) => write_files(files),
            ClipboardWrite::Empty => Ok(()),
        }
    }

    pub(super) fn sequence() -> u64 {
        unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() as u64 }
    }

    fn read_files() -> Result<Option<Vec<PathBuf>>> {
        unsafe {
            let available = IsClipboardFormatAvailable(CF_HDROP_FORMAT).is_ok();
            if !available {
                return Ok(None);
            }
            OpenClipboard(None).context("无法打开剪贴板")?;
            let result = (|| -> Result<Vec<PathBuf>> {
                let handle = GetClipboardData(CF_HDROP_FORMAT).context("无法读取剪贴板文件")?;
                let hglobal = HGLOBAL(handle.0);
                let pointer = GlobalLock(hglobal);
                if pointer.is_null() {
                    bail!("无法锁定剪贴板文件内存");
                }
                let hdrop = HDROP(handle.0);
                let count = DragQueryFileW(hdrop, u32::MAX, None);
                let mut files = Vec::with_capacity(count as usize);
                for index in 0..count {
                    let length = DragQueryFileW(hdrop, index, None);
                    if length == 0 {
                        continue;
                    }
                    let mut buffer = vec![0u16; length as usize + 1];
                    let written = DragQueryFileW(hdrop, index, Some(&mut buffer));
                    if written == 0 {
                        continue;
                    }
                    buffer.truncate(written as usize);
                    let path = String::from_utf16_lossy(&buffer);
                    files.push(PathBuf::from(path));
                }
                let _ = GlobalUnlock(hglobal);
                Ok(files)
            })();
            let _ = CloseClipboard();
            result.map(Some)
        }
    }

    pub(super) fn read_content() -> Result<super::ClipboardContent> {
        let snapshot = read()?;
        let owner = read_owner()?;
        let move_effect = read_move_effect()?;
        Ok(super::ClipboardContent {
            snapshot,
            owner,
            move_effect,
        })
    }

    fn read_owner() -> Result<Option<crate::core::owner_filter::WindowInfo>> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        };
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextW, GetWindowThreadProcessId};
        unsafe {
            let hwnd = match windows::Win32::System::DataExchange::GetClipboardOwner() {
                Ok(hwnd) => hwnd,
                Err(_) => return Ok(None),
            };
            if hwnd.0.is_null() {
                return Ok(None);
            }
            let mut process_id = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut process_id));
            if process_id == 0 {
                return Ok(None);
            }
            let mut executable_name = String::new();
            if let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) {
                let mut path = vec![0u16; 2048];
                let mut length = path.len() as u32;
                if QueryFullProcessImageNameW(
                    handle,
                    PROCESS_NAME_WIN32,
                    windows::core::PWSTR(path.as_mut_ptr()),
                    &mut length,
                )
                .is_ok()
                {
                    executable_name = String::from_utf16_lossy(&path[..length as usize]);
                }
                let _ = CloseHandle(handle);
            }
            let mut title = vec![0u16; 512];
            let title_length = GetWindowTextW(hwnd, &mut title);
            if title_length > 0 {
                title.truncate(title_length as usize);
            } else {
                title.clear();
            }
            let window_title = String::from_utf16_lossy(&title);
            let process_name = std::path::Path::new(&executable_name)
                .file_stem()
                .map(|value| value.to_string_lossy().to_string())
                .unwrap_or_default();
            if window_title.is_empty() && executable_name.is_empty() {
                return Ok(None);
            }
            Ok(Some(crate::core::owner_filter::WindowInfo {
                process_name,
                window_title,
                executable_name,
            }))
        }
    }

    fn read_move_effect() -> Result<bool> {
        use windows::Win32::System::DataExchange::{GetClipboardData, RegisterClipboardFormatW};
        use windows::core::w;
        unsafe {
            let format = RegisterClipboardFormatW(w!("Preferred DropEffect"));
            if format == 0 || IsClipboardFormatAvailable(format).is_err() {
                return Ok(false);
            }
            OpenClipboard(None)?;
            let result = (|| -> Result<bool> {
                let handle = GetClipboardData(format)?;
                let hglobal = HGLOBAL(handle.0);
                let pointer = GlobalLock(hglobal) as *const u32;
                if pointer.is_null() {
                    return Ok(false);
                }
                let effect = pointer.read_unaligned();
                let _ = GlobalUnlock(hglobal);
                Ok(effect & 2 != 0)
            })();
            let _ = CloseClipboard();
            result
        }
    }

    fn build_dropfiles_payload(files: &[PathBuf]) -> Vec<u8> {
        let mut paths: Vec<u16> = Vec::new();
        for file in files {
            let text = file.to_string_lossy();
            paths.extend(text.encode_utf16());
            paths.push(0);
        }
        paths.push(0);
        let header_size = std::mem::size_of::<DROPFILES>();
        let payload_size = paths.len() * std::mem::size_of::<u16>();
        let mut payload = vec![0u8; header_size + payload_size];
        let header = DROPFILES {
            pFiles: header_size as u32,
            pt: Default::default(),
            fNC: windows::core::BOOL(0),
            fWide: windows::core::BOOL(1),
        };
        unsafe {
            ptr::copy_nonoverlapping(
                &header as *const DROPFILES as *const u8,
                payload.as_mut_ptr(),
                header_size,
            );
            ptr::copy_nonoverlapping(
                paths.as_ptr() as *const u8,
                payload.as_mut_ptr().add(header_size),
                payload_size,
            );
        }
        payload
    }

    fn write_files(files: &[PathBuf]) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        let payload = build_dropfiles_payload(files);
        unsafe {
            let hglobal = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, payload.len())?;
            let pointer = GlobalLock(hglobal) as *mut u8;
            if pointer.is_null() {
                bail!("无法分配剪贴板文件内存");
            }
            ptr::copy_nonoverlapping(payload.as_ptr(), pointer, payload.len());
            let _ = GlobalUnlock(hglobal);

            OpenClipboard(None).context("无法打开剪贴板")?;
            let result = (|| -> Result<()> {
                EmptyClipboard().context("无法清空剪贴板")?;
                SetClipboardData(CF_HDROP_FORMAT, Some(HANDLE(hglobal.0)))
                    .context("写入剪贴板文件失败")?;
                Ok(())
            })();
            let _ = CloseClipboard();
            if result.is_err() {
                let _ = GlobalFree(Some(hglobal));
            }
            result
        }
    }

    #[cfg(test)]
    #[test]
    fn dropfiles_payload_is_wide_and_null_terminated() {
        let payload = build_dropfiles_payload(&[
            PathBuf::from("C:\\temp\\a.txt"),
            PathBuf::from("C:\\temp\\b.txt"),
        ]);
        assert_eq!(u32::from_ne_bytes(payload[0..4].try_into().unwrap()), 20);
        assert_eq!(u32::from_ne_bytes(payload[16..20].try_into().unwrap()), 1);
        let wide: Vec<u16> = payload[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|chunk| u16::from_ne_bytes([chunk[0], chunk[1]]))
            .collect();
        let first_null = wide.iter().position(|value| *value == 0).unwrap();
        let first = String::from_utf16(&wide[..first_null]).unwrap();
        assert_eq!(first, "C:\\temp\\a.txt");
        assert!(wide.ends_with(&[0, 0]));
    }
}

#[cfg(windows)]
fn platform_sequence() -> u64 {
    platform::sequence()
}

#[cfg(not(windows))]
fn platform_read(clipboard: &mut arboard::Clipboard) -> Result<ClipboardSnapshot> {
    #[cfg(target_os = "linux")]
    {
        use anyhow::Context;
        match clipboard.get().file_list() {
            Ok(files) if !files.is_empty() => return Ok(ClipboardSnapshot::Files(files)),
            Ok(_) | Err(arboard::Error::ContentNotAvailable) => (),
            Err(err) => return Err(err).context("读取剪贴板文件列表失败"),
        }
    }

    if let Ok(text) = clipboard.get_text() {
        return Ok(ClipboardSnapshot::Text(text));
    }
    if let Ok(image) = clipboard.get_image() {
        if image.width > 0 && image.height > 0 {
            return Ok(ClipboardSnapshot::Image {
                rgba: image.bytes.into_owned(),
                width: image.width,
                height: image.height,
            });
        }
    }
    Ok(ClipboardSnapshot::Empty)
}

#[cfg(not(windows))]
impl SystemClipboard {
    fn with_arboard<T>(&self, op: impl FnOnce(&mut arboard::Clipboard) -> Result<T>) -> Result<T> {
        use anyhow::Context;
        let open = || arboard::Clipboard::new().context("无法打开系统剪贴板");
        #[cfg(target_os = "linux")]
        {
            let mut clipboard = self
                .clipboard
                .lock()
                .map_err(|_| anyhow::anyhow!("系统剪贴板锁已损坏"))?;
            let clipboard = match clipboard.as_mut() {
                Some(clipboard) => clipboard,
                None => clipboard.insert(open()?),
            };
            op(clipboard)
        }
        #[cfg(not(target_os = "linux"))]
        op(&mut open()?)
    }

    fn write_arboard(&self, content: &ClipboardWrite) -> Result<()> {
        use anyhow::Context;
        match content {
            ClipboardWrite::Text(text) => self.with_arboard(|clipboard| {
                clipboard
                    .set_text(text.clone())
                    .context("写入剪贴板文本失败")
            }),
            ClipboardWrite::ImagePng(bytes) => {
                let image = image::load_from_memory(bytes)
                    .context("无法解码剪贴板图片")?
                    .to_rgba8();
                let (width, height) = image.dimensions();
                self.with_arboard(|clipboard| {
                    clipboard
                        .set_image(arboard::ImageData {
                            width: width as usize,
                            height: height as usize,
                            bytes: image.into_raw().into(),
                        })
                        .context("写入剪贴板图片失败")
                })
            }
            #[cfg(target_os = "linux")]
            ClipboardWrite::Files(files) => self.with_arboard(|clipboard| {
                clipboard
                    .set()
                    .file_list(files)
                    .context("写入剪贴板文件列表失败")
            }),
            #[cfg(not(target_os = "linux"))]
            ClipboardWrite::Files(_) => {
                anyhow::bail!("当前平台的剪贴板文件写入尚未实现；文本和图片同步可用")
            }
            ClipboardWrite::Empty => Ok(()),
        }
    }
}

#[cfg(not(windows))]
fn platform_sequence() -> u64 {
    0
}
