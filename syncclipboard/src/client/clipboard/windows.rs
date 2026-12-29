use std::path::PathBuf;
use std::ptr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{E_ACCESSDENIED, GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetOpenClipboardWindow,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock,
};
use windows::Win32::UI::Shell::{DROPFILES, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows::core::{PCWSTR, w};

use super::{ClipboardSnapshot, ClipboardWrite};

const CF_HDROP_FORMAT: u32 = 15;
const CF_UNICODETEXT_FORMAT: u32 = 13;
const EXCLUDE_MONITOR_FORMAT: PCWSTR = w!("ExcludeClipboardContentFromMonitorProcessing");
const CAN_INCLUDE_HISTORY_FORMAT: PCWSTR = w!("CanIncludeInClipboardHistory");
const CAN_UPLOAD_CLOUD_FORMAT: PCWSTR = w!("CanUploadToCloudClipboard");

pub(super) fn read() -> Result<ClipboardSnapshot> {
    // 标记检查与 arboard 读取分两次打开剪贴板，期间内容变化时不能沿用旧标记。
    let before = sequence();
    if has_format(EXCLUDE_MONITOR_FORMAT)? {
        return Ok(ClipboardSnapshot::Empty);
    }
    let snapshot = read_snapshot()?;
    if before != sequence() {
        return Ok(ClipboardSnapshot::Empty);
    }
    Ok(snapshot)
}

fn read_snapshot() -> Result<ClipboardSnapshot> {
    if let Some(files) = read_files()?
        && !files.is_empty()
    {
        return Ok(ClipboardSnapshot::Files(files));
    }

    let mut clipboard = arboard::Clipboard::new().context("无法打开系统剪贴板")?;
    match clipboard.get_text() {
        Ok(text) => return Ok(ClipboardSnapshot::Text(text)),
        Err(error @ arboard::Error::ClipboardOccupied) => return Err(error.into()),
        Err(_) => (),
    }
    match clipboard.get_image() {
        Ok(image) if image.width > 0 && image.height > 0 => {
            return Ok(ClipboardSnapshot::Image {
                rgba: image.bytes.into_owned(),
                width: image.width,
                height: image.height,
            });
        }
        Err(error @ arboard::Error::ClipboardOccupied) => return Err(error.into()),
        _ => (),
    }
    Ok(ClipboardSnapshot::Empty)
}

const REPLAY_FORMAT: PCWSTR = w!("SyncClipboard.LocalHistoryReplay");

pub(super) fn write(content: &ClipboardWrite) -> Result<()> {
    write_formats(content, false)
}

/// 只写入可显式粘贴的文本，并用系统格式排除历史、云剪贴板、监视器及本应用采集/同步。
pub fn copy_private_text(text: &str) -> Result<()> {
    anyhow::ensure!(!text.contains('\0'), "Windows 文本剪贴板不支持空字符");
    let formats = private_text_formats(text)?;
    // 先提交所有排除标记，再提交文本；任一步失败都不会留下无标记的敏感文本。
    let _open = replace_clipboard(&formats)?;
    drop(formats);
    #[cfg(feature = "gui")]
    if let Some(slot) = ORIGINAL.get() {
        *slot.lock().expect("本地图片交接锁") = None;
    }
    Ok(())
}

fn private_text_formats(text: &str) -> Result<Vec<(u32, Vec<u8>)>> {
    Ok(vec![
        (
            registered_format(EXCLUDE_MONITOR_FORMAT)?,
            0u32.to_le_bytes().to_vec(),
        ),
        (
            registered_format(CAN_INCLUDE_HISTORY_FORMAT)?,
            0u32.to_le_bytes().to_vec(),
        ),
        (
            registered_format(CAN_UPLOAD_CLOUD_FORMAT)?,
            0u32.to_le_bytes().to_vec(),
        ),
        (CF_UNICODETEXT_FORMAT, unicode_text_payload(text)),
    ])
}

fn unicode_text_payload(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

pub(super) fn is_local_history_replay() -> Result<bool> {
    has_format(REPLAY_FORMAT)
}

#[cfg(feature = "gui")]
pub fn write_local_history_replay(content: &ClipboardWrite) -> Result<()> {
    write_formats(content, true)
}

#[cfg(feature = "gui")]
pub enum HistoryCapture {
    Snapshot(ClipboardSnapshot),
    OriginalImage(Vec<u8>),
}

// 交给本进程的采集线程，不额外向系统剪贴板暴露照片元数据。
#[cfg(feature = "gui")]
struct OriginalImage {
    sequence: u64,
    bytes: Vec<u8>,
}

#[cfg(feature = "gui")]
static ORIGINAL: std::sync::OnceLock<std::sync::Mutex<Option<OriginalImage>>> =
    std::sync::OnceLock::new();

#[cfg(feature = "gui")]
pub fn read_for_local_history(expected_sequence: u64) -> Result<HistoryCapture> {
    let slot = ORIGINAL.get_or_init(Default::default);
    if is_local_history_replay()?
        || has_format(EXCLUDE_MONITOR_FORMAT)?
        || windows_history_excluded()?
        || read_move_effect()?
    {
        return Ok(HistoryCapture::Snapshot(ClipboardSnapshot::Empty));
    }
    {
        let mut pending = slot.lock().expect("本地图片交接锁");
        // 采集旧通知时不能消费新一轮写入的原图。
        if sequence() != expected_sequence {
            return Ok(HistoryCapture::Snapshot(ClipboardSnapshot::Empty));
        }
        if let Some(image) = pending.take()
            && image.sequence == expected_sequence
        {
            return Ok(HistoryCapture::OriginalImage(image.bytes));
        }
    }
    read().map(HistoryCapture::Snapshot)
}

fn registered_format(name: PCWSTR) -> Result<u32> {
    match unsafe { RegisterClipboardFormatW(name) } {
        0 => Err(windows::core::Error::from_thread().into()),
        format => Ok(format),
    }
}

fn has_format(name: PCWSTR) -> Result<bool> {
    let format = registered_format(name)?;
    Ok(unsafe { IsClipboardFormatAvailable(format) }.is_ok())
}

#[cfg(feature = "gui")]
fn windows_history_excluded() -> Result<bool> {
    Ok(clipboard_dword(CAN_INCLUDE_HISTORY_FORMAT)? == Some(0))
}

fn clipboard_dword(name: PCWSTR) -> Result<Option<u32>> {
    use windows::Win32::System::Memory::GlobalSize;

    let format = registered_format(name)?;
    if unsafe { IsClipboardFormatAvailable(format) }.is_err() {
        return Ok(None);
    }
    let _open = ClipboardLock::open()?;
    unsafe {
        let handle = HGLOBAL(GetClipboardData(format)?.0);
        anyhow::ensure!(
            GlobalSize(handle) >= size_of::<u32>(),
            "剪贴板标记的数据长度无效"
        );
        let pointer = GlobalLock(handle).cast::<u32>();
        if pointer.is_null() {
            return Err(windows::core::Error::from_thread().into());
        }
        let value = pointer.read_unaligned();
        let _ = GlobalUnlock(handle);
        Ok(Some(value))
    }
}

fn write_formats(content: &ClipboardWrite, replay: bool) -> Result<()> {
    let mut formats = Vec::new();
    if replay {
        // 回贴标记和载荷一起提交，避免被当作一次新的复制。
        formats.push((registered_format(REPLAY_FORMAT)?, vec![1]));
        formats.push((
            registered_format(EXCLUDE_MONITOR_FORMAT)?,
            0u32.to_le_bytes().to_vec(),
        ));
    }
    match content {
        ClipboardWrite::Text(text) => {
            formats.push((CF_UNICODETEXT_FORMAT, unicode_text_payload(text)))
        }
        ClipboardWrite::ImagePng(bytes) => append_image_formats(&mut formats, bytes)?,
        ClipboardWrite::Files(files) if !files.is_empty() => {
            formats.push((CF_HDROP_FORMAT, build_dropfiles_payload(files)));
        }
        ClipboardWrite::FilesWithImage { files, image } => {
            formats.push((CF_HDROP_FORMAT, build_dropfiles_payload(files)));
            append_image_formats(&mut formats, image)?;
        }
        _ => return Ok(()),
    }
    let _open = replace_clipboard(&formats)?;
    drop(formats);
    // 在 CloseClipboard 通知监听器前绑定序号；只保留最近一次成功写入。
    #[cfg(feature = "gui")]
    if let Some(slot) = ORIGINAL.get() {
        *slot.lock().expect("本地图片交接锁") = match content {
            ClipboardWrite::ImagePng(bytes)
                if !replay
                    && matches!(
                        image::guess_format(bytes),
                        Ok(image::ImageFormat::Jpeg | image::ImageFormat::Png)
                    ) =>
            {
                Some(OriginalImage {
                    sequence: sequence(),
                    bytes: bytes.clone(),
                })
            }
            _ => None,
        };
    }
    Ok(())
}

fn append_image_formats(formats: &mut Vec<(u32, Vec<u8>)>, bytes: &[u8]) -> Result<()> {
    let image = image::load_from_memory(bytes)
        .context("无法解码剪贴板图片")?
        .into_rgba8();
    let png = if image::guess_format(bytes)? == image::ImageFormat::Png {
        bytes.to_vec()
    } else {
        let mut png = std::io::Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png)?;
        png.into_inner()
    };
    formats.push((registered_format(w!("PNG"))?, png));
    formats.push((17, dib_v5(image)?)); // CF_DIBV5
    Ok(())
}

fn dib_v5(image: image::RgbaImage) -> Result<Vec<u8>> {
    // 顶向下的 BGRA，保留透明通道；PNG 与 DIB 分别覆盖现代与原生 Windows 目标。
    let width = i32::try_from(image.width())?;
    let height = i32::try_from(image.height())?;
    let pixels = image.into_raw();
    let size = u32::try_from(pixels.len())?;
    let mut dib = vec![0; 124];
    for (offset, value) in [
        (0, 124),
        (4, width as u32),
        (8, (-height) as u32),
        (12, 1 | (32 << 16)),
        (16, 3),
        (20, size),
        (40, 0x00ff0000),
        (44, 0x0000ff00),
        (48, 0x000000ff),
        (52, 0xff000000),
        (56, 0x73524742),
        (108, 4),
    ] {
        dib[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    dib.reserve(pixels.len());
    for &[r, g, b, a] in pixels.as_chunks::<4>().0 {
        dib.extend_from_slice(&[b, g, r, a]);
    }
    Ok(dib)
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
        let _open = ClipboardLock::open()?;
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
        Ok(Some(files))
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
    Ok(clipboard_dword(w!("Preferred DropEffect"))?.is_some_and(|effect| effect & 2 != 0))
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

struct ClipboardLock;

impl ClipboardLock {
    fn open() -> Result<Self> {
        // 只等待打开阶段的短暂争用，清空后不能重放写入。
        let deadline = Instant::now() + Duration::from_millis(250);
        loop {
            match unsafe { OpenClipboard(None) } {
                Ok(()) => return Ok(Self),
                Err(error) if error.code() == E_ACCESSDENIED => {
                    if Instant::now() >= deadline {
                        return Err(error).with_context(clipboard_busy_message);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error).context("无法打开剪贴板"),
            }
        }
    }
}

fn clipboard_busy_message() -> String {
    let mut pid = 0;
    unsafe {
        if let Ok(window) = GetOpenClipboardWindow() {
            GetWindowThreadProcessId(window, Some(&mut pid));
        }
    }
    if pid == 0 {
        "重试后仍无法打开剪贴板".into()
    } else {
        format!("重试后仍无法打开剪贴板（当前占用窗口进程 PID：{pid}）")
    }
}

impl Drop for ClipboardLock {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

#[cfg(test)]
#[test]
#[ignore = "短暂独占系统剪贴板，需在交互式 Windows 桌面单独运行"]
fn clipboard_recovers_after_brief_contention() -> Result<()> {
    let (ready, wait) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || -> Result<()> {
        // 两端都传空窗口时，Windows 可能允许同进程再次打开。
        use windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow;
        unsafe { OpenClipboard(Some(GetDesktopWindow())) }.with_context(clipboard_busy_message)?;
        let _lock = ClipboardLock;
        ready.send(())?;
        std::thread::sleep(std::time::Duration::from_millis(60));
        Ok(())
    });
    let acquired = wait.recv().map(|_| ClipboardLock::open());
    holder.join().unwrap()?;
    acquired?.map(drop)
}

struct ClipboardMemory(Option<HGLOBAL>);

impl ClipboardMemory {
    fn new(payload: &[u8]) -> Result<Self> {
        unsafe {
            let allocation = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, payload.len())?;
            let memory = Self(Some(allocation));
            let pointer = GlobalLock(allocation).cast::<u8>();
            if pointer.is_null() {
                bail!("无法锁定剪贴板内存");
            }
            ptr::copy_nonoverlapping(payload.as_ptr(), pointer, payload.len());
            let _ = GlobalUnlock(allocation);
            Ok(memory)
        }
    }
}

impl Drop for ClipboardMemory {
    fn drop(&mut self) {
        if let Some(handle) = self.0 {
            let _ = unsafe { GlobalFree(Some(handle)) };
        }
    }
}

fn replace_clipboard(formats: &[(u32, Vec<u8>)]) -> Result<ClipboardLock> {
    let allocations = formats
        .iter()
        .map(|(_, bytes)| ClipboardMemory::new(bytes))
        .collect::<Result<Vec<_>>>()?;
    let open = ClipboardLock::open()?;
    unsafe { EmptyClipboard() }.context("无法清空剪贴板")?;
    for ((format, _), mut memory) in formats.iter().zip(allocations) {
        unsafe { SetClipboardData(*format, memory.0.map(|h| HANDLE(h.0))) }
            .context("写入剪贴板格式失败")?;
        memory.0 = None;
    }
    Ok(open)
}

#[cfg(test)]
#[test]
fn native_image_payload_retains_row_order_and_alpha() -> Result<()> {
    let rgba = image::RgbaImage::from_raw(
        2,
        2,
        vec![
            250, 90, 10, 40, 10, 70, 80, 255, 30, 120, 90, 150, 200, 190, 40, 0,
        ],
    )
    .unwrap();
    let dib = dib_v5(rgba.clone())?;
    // BMP 文件头只用于把同一份 DIB 交给独立解码器验证。
    let mut bmp = b"BM".to_vec();
    bmp.extend_from_slice(&(14 + dib.len() as u32).to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&(14 + 124u32).to_le_bytes());
    bmp.extend_from_slice(&dib);
    let decoded = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp)?.to_rgba8();
    assert_eq!(decoded, rgba);
    Ok(())
}

#[cfg(test)]
#[test]
fn private_text_formats_mark_history_cloud_and_monitor_exclusions() -> Result<()> {
    let formats = private_text_formats("机密🔒")?;
    let payload_for = |name: PCWSTR| -> Result<&[u8]> {
        let format = registered_format(name)?;
        let payload = formats
            .iter()
            .find(|(id, _)| *id == format)
            .map(|(_, payload)| payload.as_slice())
            .context("缺少剪贴板排除格式")?;
        Ok(payload)
    };

    assert_eq!(
        payload_for(w!("ExcludeClipboardContentFromMonitorProcessing"))?,
        0u32.to_le_bytes()
    );
    assert_eq!(
        payload_for(w!("CanIncludeInClipboardHistory"))?,
        0u32.to_le_bytes()
    );
    assert_eq!(
        payload_for(w!("CanUploadToCloudClipboard"))?,
        0u32.to_le_bytes()
    );
    let text = formats
        .iter()
        .find(|(format, _)| *format == CF_UNICODETEXT_FORMAT)
        .map(|(_, payload)| payload.as_slice())
        .context("缺少 CF_UNICODETEXT")?;
    assert_eq!(text, unicode_text_payload("机密🔒"));
    // 排除标记必须位于文本载荷之前，部分写入失败时不暴露未标记文本。
    assert_eq!(
        formats.last().map(|(format, _)| *format),
        Some(CF_UNICODETEXT_FORMAT)
    );
    Ok(())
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
