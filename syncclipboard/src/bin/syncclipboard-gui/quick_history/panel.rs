use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, EM_SETSEL, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx,
    ODS_SELECTED, SetWindowTheme,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::Ime::{
    GCS_COMPSTR, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetKeyState, ReleaseCapture, SetFocus, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_MENU,
    VK_RETURN, VK_UP,
};
use windows::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_ICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use super::paste::{PasteTarget, PendingPaste};
use super::position::{PANEL_SIZE, detail_bounds, place_at_cursor, work_area};
use super::store::{Entry, Kind, Store};
use super::thumbnails::{Thumbnail, Thumbnails};
use crate::theme::colors;

const CLASS: PCWSTR = w!("SyncClipboard.QuickHistory");
const SEARCH: u16 = 1;
const LIST: u16 = 2;
const PASTE: u16 = 3;
const CLOSE: u16 = 4;
const SEARCH_LABEL: u16 = 5;
const EMPTY: u16 = 6;
const ROW: i32 = 45;
const TITLE: i32 = 26;

pub fn run_panel(root: &Path, window: isize, cursor: [i32; 2]) -> Result<()> {
    ensure!(
        !unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
            .0
            .is_null(),
        "无法启用面板的多显示器 DPI"
    );
    let controls = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_STANDARD_CLASSES,
    };
    ensure!(
        unsafe { InitCommonControlsEx(&controls) }.as_bool(),
        "无法初始化原生面板控件"
    );
    crate::theme::load(root)?;
    let target = PasteTarget::new(HWND(window as *mut _))?;
    let database = super::db_path(root);
    let store = Store::open(&database)?;
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }?.0);
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        hIcon: unsafe { LoadIconW(Some(instance), PCWSTR(std::ptr::without_provenance(1))) }?,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }?,
        lpszClassName: CLASS,
        hbrBackground: unsafe { GetSysColorBrush(COLOR_WINDOW) },
        ..Default::default()
    };
    ensure!(
        unsafe { RegisterClassW(&class) } != 0,
        "无法注册本地剪贴板窗口"
    );
    let main = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS,
            w!("本地剪贴板历史"),
            WS_POPUP | WS_THICKFRAME | WS_CLIPCHILDREN,
            0,
            0,
            PANEL_SIZE[0],
            PANEL_SIZE[1],
            None,
            None,
            Some(instance),
            None,
        )
    }
    .context("无法创建本地剪贴板面板")?;
    place_at_cursor(main, cursor)?;
    let tooltip = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            CLASS,
            w!("剪贴板预览"),
            WS_POPUP | WS_BORDER,
            0,
            0,
            0,
            0,
            Some(main),
            None,
            Some(instance),
            None,
        )
    }?;
    let empty = child(main, w!("STATIC"), w!(""), EMPTY, WINDOW_STYLE(0))?;
    let list = child(
        main,
        w!("LISTBOX"),
        w!(""),
        LIST,
        WS_VSCROLL
            | WS_CLIPSIBLINGS
            | WS_TABSTOP
            | WINDOW_STYLE(
                (LBS_NOTIFY | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS | LBS_NOINTEGRALHEIGHT) as u32,
            ),
    )?;
    let search_label = child(
        main,
        w!("STATIC"),
        w!("搜索"),
        SEARCH_LABEL,
        WINDOW_STYLE(0),
    )?;
    let search = child(
        main,
        w!("EDIT"),
        w!(""),
        SEARCH,
        WS_BORDER | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
    )?;
    if colors().dark {
        unsafe {
            SetWindowTheme(list, w!("DarkMode_Explorer"), None)?;
            SetWindowTheme(search, w!("DarkMode_CFD"), None)?;
        }
    }
    let paste = child(
        main,
        w!("BUTTON"),
        w!("粘贴"),
        PASTE,
        WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
    )?;
    let close = child(
        main,
        w!("BUTTON"),
        w!("关闭"),
        CLOSE,
        WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
    )?;
    let status = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!(""),
            WS_CHILD,
            0,
            0,
            0,
            0,
            Some(main),
            None,
            None,
            None,
        )
    }?;

    let state = Box::new(WindowState {
        main,
        panel: RefCell::new(Panel {
            main,
            tooltip,
            search_label,
            search,
            list,
            paste,
            close,
            status,
            empty,
            store,
            target,
            thumbnails: Thumbnails::new(database),
            entries: Vec::new(),
            pending: None,
            version: 0,
            checked: Instant::now(),
            query: String::new(),
            icons: RefCell::new(HashMap::new()),
            font: HFONT::default(),
            hover: None,
            detail: None,
            active: false,
        }),
    });
    let data = &*state as *const WindowState as isize;
    for window in [main, tooltip] {
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, data) };
    }
    let result = run_window(&state);
    // 先销毁窗口再释放回调所引用的模型。
    if unsafe { IsWindow(Some(main)) }.as_bool() {
        let _ = unsafe { DestroyWindow(main) };
    }
    result
}

fn run_window(state: &WindowState) -> Result<()> {
    {
        let mut panel = state.panel.borrow_mut();
        panel.update_font()?;
        panel.layout();
        panel.reload(None)?;
    }
    ensure!(
        unsafe { SetTimer(Some(state.main), 1, 45, None) } != 0,
        "无法启动本地面板计时器"
    );
    unsafe {
        let _ = ShowWindow(state.main, SW_SHOW);
        let _ = SetForegroundWindow(state.main);
        let _ = SetFocus(Some(state.panel.borrow().search));
    }
    let mut msg = MSG::default();
    loop {
        match unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 {
            -1 => return Err(std::io::Error::last_os_error().into()),
            0 => return Ok(()),
            _ => (),
        }
        if msg.message == WM_KEYDOWN && state.panel.borrow_mut().key(msg.hwnd, msg.wParam.0) {
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

struct WindowState {
    main: HWND,
    panel: RefCell<Panel>,
}

unsafe extern "system" fn window_proc(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let pointer = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const WindowState;
    // SendMessage 可能重入窗口过程；初始化及重入期间不能再次取得模型的可变借用。
    if let Some(state) = unsafe { pointer.as_ref() } {
        if msg == WM_DESTROY && window == state.main {
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        if msg == WM_NCHITTEST && window != state.main {
            return LRESULT(HTTRANSPARENT as isize);
        }
        if matches!(
            msg,
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORSTATIC
        ) {
            let dc = HDC(wparam.0 as *mut _);
            let c = colors();
            let (bg, fg) = if msg == WM_CTLCOLORSTATIC {
                match unsafe { GetDlgCtrlID(HWND(lparam.0 as *mut _)) } as u16 {
                    SEARCH_LABEL => (c.canvas, c.muted),
                    EMPTY => (c.panel, c.muted),
                    _ => (c.canvas, c.danger),
                }
            } else {
                (c.panel, c.text)
            };
            unsafe {
                let _ = SetTextColor(dc, rgb(fg));
                let _ = SetBkColor(dc, rgb(bg));
                let _ = SetDCBrushColor(dc, rgb(bg));
                return LRESULT(GetStockObject(DC_BRUSH).0 as isize);
            }
        }
        if msg == WM_PAINT {
            let mut paint = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(window, &mut paint) };
            if let Ok(panel) = state.panel.try_borrow() {
                panel.paint(window, dc);
            }
            let _ = unsafe { EndPaint(window, &paint) };
            return LRESULT(0);
        }
        if msg == WM_DRAWITEM && matches!(wparam.0 as u16, LIST | CLOSE | PASTE) {
            let item = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
            if let Ok(panel) = state.panel.try_borrow() {
                if wparam.0 as u16 == LIST {
                    panel.draw_row(item);
                } else {
                    panel.draw_button(item, wparam.0 as u16 == PASTE);
                }
            }
            return LRESULT(1);
        }
        if window == state.main
            && let Ok(mut panel) = state.panel.try_borrow_mut()
        {
            match msg {
                WM_COMMAND => {
                    panel.command(wparam.0 as u16, (wparam.0 >> 16) as u16);
                    return LRESULT(0);
                }
                WM_MOVE | WM_ENTERSIZEMOVE => panel.clear_hover(),
                WM_SIZE => {
                    panel.clear_hover();
                    panel.layout();
                    return LRESULT(0);
                }
                WM_DPICHANGED => {
                    let bounds = unsafe { &*(lparam.0 as *const RECT) };
                    let moved = resize(window, *bounds, SWP_NOACTIVATE | SWP_NOZORDER);
                    if let Err(error) = moved.and_then(|()| panel.update_font()) {
                        panel.error(error.context("无法按当前屏幕缩放面板，请重新打开面板"));
                    }
                    panel.layout();
                    return LRESULT(0);
                }
                WM_TIMER if wparam.0 == 1 => {
                    panel.tick();
                    return LRESULT(0);
                }
                WM_ACTIVATE => {
                    if wparam.0 as u16 == WA_INACTIVE as u16 {
                        if panel.active && panel.pending.is_none() {
                            panel.dismiss();
                        }
                    } else {
                        panel.active = true;
                    }
                }
                WM_LBUTTONDOWN if (lparam.0 >> 16) as i16 as i32 <= px(window, TITLE) => {
                    // 放开模型借用再进入系统的窗口拖动循环。
                    drop(panel);
                    let _ = unsafe { ReleaseCapture() };
                    return unsafe {
                        SendMessageW(
                            window,
                            WM_NCLBUTTONDOWN,
                            Some(WPARAM(HTCAPTION as usize)),
                            Some(LPARAM(0)),
                        )
                    };
                }
                _ => (),
            }
        }
    }
    unsafe { DefWindowProcW(window, msg, wparam, lparam) }
}

struct Panel {
    main: HWND,
    tooltip: HWND,
    list: HWND,
    search_label: HWND,
    search: HWND,
    paste: HWND,
    close: HWND,
    status: HWND,
    empty: HWND,
    store: Store,
    target: PasteTarget,
    pending: Option<(i64, PendingPaste)>,
    version: i64,
    checked: Instant,
    query: String,
    entries: Vec<Entry>,
    thumbnails: Thumbnails,
    icons: RefCell<HashMap<String, HICON>>,
    font: HFONT,
    hover: Option<(i64, Instant)>,
    detail: Option<Detail>,
    active: bool,
}

struct Detail {
    cursor: POINT,
    work: RECT,
    content: DetailContent,
}

enum DetailContent {
    Text(String),
    Image,
}

impl Panel {
    fn update_font(&mut self) -> Result<()> {
        let font = unsafe {
            CreateFontW(
                -px(self.main, 14),
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                DEFAULT_PITCH.0 as u32,
                w!("Microsoft YaHei UI"),
            )
        };
        ensure!(!font.is_invalid(), "无法创建本地面板字体");
        let previous = std::mem::replace(&mut self.font, font);
        for control in [
            self.search_label,
            self.search,
            self.list,
            self.paste,
            self.close,
            self.status,
            self.empty,
        ] {
            send(control, WM_SETFONT, font.0 as usize, 1);
        }
        if !previous.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(previous.0)) };
        }
        send(self.list, LB_SETITEMHEIGHT, 0, px(self.main, ROW) as isize);
        Ok(())
    }

    fn layout(&self) {
        let bounds = client_rect(self.main);
        let unit = |n| px(self.main, n);
        let margin = unit(7);
        let header = unit(TITLE);
        let footer = unit(36);
        let error_height = if unsafe { IsWindowVisible(self.status) }.as_bool() {
            unit(37)
        } else {
            0
        };
        let field_y = (bounds.bottom - footer - error_height).max(header);
        let paste_width = unit(45);
        let label_width = unit(35);

        let pos = |control: HWND, x: i32, y: i32, width: i32, height: i32| {
            let _ = unsafe { MoveWindow(control, x, y, width.max(1), height.max(1), true) };
        };
        pos(self.close, bounds.right - unit(29), 1, unit(27), header - 2);
        pos(self.list, 0, header, bounds.right, field_y - header);
        pos(
            self.search_label,
            margin,
            field_y + margin + unit(2),
            label_width,
            unit(21),
        );
        pos(
            self.empty,
            margin,
            header + unit(20),
            bounds.right - 2 * margin,
            unit(26),
        );
        pos(
            self.paste,
            bounds.right - margin - paste_width,
            field_y + margin,
            paste_width,
            unit(23),
        );
        pos(
            self.search,
            margin + label_width,
            field_y + margin,
            bounds.right - 3 * margin - paste_width - label_width,
            unit(23),
        );
        pos(
            self.status,
            margin,
            field_y + footer,
            bounds.right - 2 * margin,
            error_height,
        );
        let _ = unsafe { InvalidateRect(Some(self.main), None, false) };
    }

    fn selected(&self) -> Option<usize> {
        let index = send(self.list, LB_GETCURSEL, 0, 0) as usize;
        (index < self.entries.len()).then_some(index)
    }

    fn reload(&mut self, keep: Option<i64>) -> Result<()> {
        let version = self.store.version()?;
        let rows = self.store.entries(&self.query)?;
        send(self.list, WM_SETREDRAW, 0, 0);
        send(self.list, LB_RESETCONTENT, 0, 0);
        self.entries = rows;
        let mut failed = false;
        for entry in &self.entries {
            let label = HSTRING::from(row_label(entry));
            if send(self.list, LB_ADDSTRING, 0, label.as_ptr() as isize) < 0 {
                failed = true;
                break;
            }
        }
        if failed {
            self.entries.clear();
            send(self.list, LB_RESETCONTENT, 0, 0);
        }
        if !self.entries.is_empty() {
            let selection = keep
                .and_then(|id| self.entries.iter().position(|entry| entry.id == id))
                .unwrap_or(0);
            send(self.list, LB_SETCURSEL, selection, 0);
        }
        send(self.list, WM_SETREDRAW, 1, 0);
        let _ = unsafe { InvalidateRect(Some(self.list), None, true) };
        let _ = unsafe { EnableWindow(self.paste, !self.entries.is_empty()) };
        if self.entries.is_empty() {
            let label = if self.query.trim().is_empty() {
                w!("复制文本、图片或文件后会显示在这里")
            } else {
                w!("没有匹配的条目")
            };
            let _ = unsafe { SetWindowTextW(self.empty, label) };
            let _ = unsafe { ShowWindow(self.empty, SW_SHOWNA) };
        } else {
            let _ = unsafe { ShowWindow(self.empty, SW_HIDE) };
        }
        self.version = version;
        self.clear_hover();
        ensure!(!failed, "无法加载剪贴板列表");
        self.update_thumbnails()?;
        Ok(())
    }

    fn command(&mut self, control: u16, notification: u16) {
        match (control, notification as u32) {
            (CLOSE, BN_CLICKED) => self.dismiss(),
            (LIST, LBN_DBLCLK) | (PASTE, BN_CLICKED) => self.begin_paste(),
            (SEARCH, EN_CHANGE) => {
                let mut units =
                    vec![0u16; unsafe { GetWindowTextLengthW(self.search) }.max(0) as usize + 1];
                let count = unsafe { GetWindowTextW(self.search, &mut units) } as usize;
                self.query = String::from_utf16_lossy(&units[..count]);
                let _ = unsafe { ShowWindow(self.status, SW_HIDE) };
                self.layout();
                if let Err(error) = self.reload(None) {
                    // 搜索失败后不能把旧结果当作新查询的候选。
                    self.entries.clear();
                    send(self.list, LB_RESETCONTENT, 0, 0);
                    let _ = unsafe { EnableWindow(self.paste, false) };
                    self.error(error.context("搜索本地记录失败，请重新输入关键词"));
                }
            }
            _ => (),
        }
    }

    fn key(&mut self, focused: HWND, key: usize) -> bool {
        if focused == self.search && ime_composing(self.search) {
            return false;
        }
        let control = unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } < 0;
        let alt = unsafe { GetKeyState(i32::from(VK_MENU.0)) } < 0;
        if focused == self.search && control && !alt && key == usize::from(b'A') {
            send(self.search, EM_SETSEL, 0, -1);
            return true;
        }
        if control || alt {
            return false;
        }
        match key as u16 {
            key if key == VK_ESCAPE.0 => self.dismiss(),
            key if key == VK_RETURN.0 && focused == self.close => self.dismiss(),
            key if key == VK_RETURN.0 => self.begin_paste(),
            key if key == VK_UP.0 || key == VK_DOWN.0 => {
                if let Some(index) = self.selected() {
                    let index = if key == VK_UP.0 {
                        index.saturating_sub(1)
                    } else {
                        (index + 1).min(self.entries.len() - 1)
                    };
                    send(self.list, LB_SETCURSEL, index, 0);
                    let (top, count) = self.visible_rows();
                    if index < top || index >= top + count {
                        send(
                            self.list,
                            LB_SETTOPINDEX,
                            if index < top {
                                index
                            } else {
                                index + 1 - count
                            },
                            0,
                        );
                    }
                    if let Err(error) = self.update_thumbnails() {
                        self.error(error.context("无法加载列表缩略图"));
                    }
                }
            }
            _ => return false,
        }
        true
    }

    fn begin_paste(&mut self) {
        if self.pending.is_some() {
            return;
        }
        let Some(index) = self.selected() else {
            return;
        };
        let id = self.entries[index].id;
        self.clear_hover();
        match self
            .store
            .content(id)
            .context("未粘贴：无法读取这条记录，请重新打开面板后重试")
            .and_then(|content| self.target.start(content))
        {
            Ok(pending) => self.pending = Some((id, pending)),
            Err(error) => self.error(error),
        }
    }

    fn tick(&mut self) {
        if let Some((id, pending)) = &self.pending {
            match self.target.complete(pending) {
                Ok(false) => (),
                Ok(true) => {
                    let promotion = self.store.promote(*id);
                    self.pending = None;
                    match promotion {
                        Ok(()) => self.dismiss(),
                        Err(error) => self.error(
                            error.context("已发送 Ctrl+V，但记录未置顶。请先确认是否已粘贴"),
                        ),
                    }
                }
                Err(error) => {
                    self.pending = None;
                    self.error(error);
                    let _ = unsafe { SetForegroundWindow(self.main) };
                }
            }
            return;
        }
        if self.checked.elapsed() >= Duration::from_millis(220) {
            self.checked = Instant::now();
            let result = self.store.version().and_then(|version| {
                if version != self.version {
                    self.reload(self.selected().map(|index| self.entries[index].id))?;
                }
                Ok(())
            });
            if let Err(error) = result {
                self.error(error.context("本地记录刷新失败，列表可能不是最新的"));
            }
        }
        self.update_hover();
        if let Err(error) = self.update_thumbnails() {
            self.error(error.context("无法加载列表缩略图"));
        }
    }

    fn visible_rows(&self) -> (usize, usize) {
        let top = send(self.list, LB_GETTOPINDEX, 0, 0).max(0) as usize;
        let count = (client_rect(self.list).bottom / px(self.main, ROW)).max(1) as usize;
        (top, count)
    }

    fn update_thumbnails(&mut self) -> Result<()> {
        let (top, count) = self.visible_rows();
        let visible = self
            .entries
            .iter()
            .skip(top)
            .take(count + 1)
            .filter(|entry| entry.kind == Kind::Image || entry.image_file)
            .map(|entry| entry.id)
            .collect();
        if self.thumbnails.refresh(visible)? {
            if self.thumbnails.detail().is_some() {
                self.show_detail()?;
            }
            for window in [self.list, self.tooltip] {
                let _ = unsafe { InvalidateRect(Some(window), None, false) };
            }
        }
        Ok(())
    }

    fn update_hover(&mut self) {
        let mut cursor = POINT::default();
        if unsafe { GetCursorPos(&mut cursor) }.is_err() {
            return;
        }
        let mut local = cursor;
        let bounds = client_rect(self.list);
        if !unsafe { ScreenToClient(self.list, &mut local) }.as_bool() || !inside(bounds, local) {
            self.clear_hover();
            return;
        }
        let hit = send(
            self.list,
            LB_ITEMFROMPOINT,
            0,
            (local.x as u16 as u32 | ((local.y as u16 as u32) << 16)) as isize,
        ) as u32;
        let Some(entry) = self
            .entries
            .get(hit as u16 as usize)
            .filter(|_| hit >> 16 == 0)
        else {
            self.clear_hover();
            return;
        };
        let mut row = RECT::default();
        if send(
            self.list,
            LB_GETITEMRECT,
            hit as u16 as usize,
            &mut row as *mut RECT as isize,
        ) < 0
            || !inside(row, local)
        {
            self.clear_hover();
            return;
        }
        let (id, kind, image_file) = (entry.id, entry.kind, entry.image_file);
        let now = Instant::now();
        if !self.hover.is_some_and(|(current, _)| current == id) {
            self.clear_hover();
            self.hover = Some((id, now));
        } else if self.detail.is_none()
            && self
                .hover
                .is_some_and(|(_, since)| now - since >= Duration::from_millis(475))
            && let Err(error) = self.open_detail(id, kind, image_file, cursor)
        {
            self.error(error.context("无法显示这条记录的预览"));
        }
    }

    fn open_detail(&mut self, id: i64, kind: Kind, image_file: bool, cursor: POINT) -> Result<()> {
        let work = work_area(cursor)?;
        let content = if kind == Kind::Image || image_file {
            let padding = self.detail_padding();
            let limit = [
                (work.right - work.left - padding).max(1) as usize,
                (work.bottom - work.top - padding).max(1) as usize,
            ];
            self.thumbnails.request_detail(Some((id, limit)));
            DetailContent::Image
        } else {
            DetailContent::Text(
                self.store
                    .text_preview(id, kind)
                    .unwrap_or_else(|error| format!("无法预览：{error:#}")),
            )
        };
        self.detail = Some(Detail {
            cursor,
            work,
            content,
        });
        self.show_detail()
    }

    fn detail_padding(&self) -> i32 {
        px(self.main, 18)
    }

    fn show_detail(&self) -> Result<()> {
        let Some(detail) = &self.detail else {
            return Ok(());
        };
        let size = match (&detail.content, self.thumbnails.detail()) {
            (DetailContent::Image, Some(Ok(image))) => {
                let padding = self.detail_padding();
                [image.width + padding, image.height + padding]
            }
            (DetailContent::Image, _) => [px(self.main, 210), px(self.main, 50)],
            _ => [px(self.main, 296), px(self.main, 147)],
        };
        let mut panel = RECT::default();
        unsafe { GetWindowRect(self.main, &mut panel)? };
        let Some(bounds) = detail_bounds(
            detail.cursor,
            detail.work,
            panel,
            size,
            px(self.main, 8),
            self.detail_padding(),
        ) else {
            // 没有面板外的可用区域时，连加载提示也不能挡住列表。
            let _ = unsafe { ShowWindow(self.tooltip, SW_HIDE) };
            return Ok(());
        };
        resize(
            self.tooltip,
            bounds,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )?;
        let _ = unsafe { InvalidateRect(Some(self.tooltip), None, false) };
        Ok(())
    }

    fn clear_hover(&mut self) {
        self.hover = None;
        self.thumbnails.request_detail(None);
        if self.detail.take().is_some() {
            let _ = unsafe { ShowWindow(self.tooltip, SW_HIDE) };
        }
    }

    fn paint(&self, window: HWND, dc: HDC) {
        let mut bounds = client_rect(window);
        let c = colors();
        if window == self.tooltip {
            fill(dc, bounds, rgb(c.panel));
            bounds.left += px(self.main, 8);
            bounds.top += px(self.main, 7);
            bounds.right -= px(self.main, 8);
            bounds.bottom -= px(self.main, 7);
            match self.detail.as_ref().map(|detail| &detail.content) {
                Some(DetailContent::Image) => match self.thumbnails.detail() {
                    Some(Ok(image)) => draw_image(dc, bounds, image),
                    Some(Err(error)) => draw_text(
                        dc,
                        self.font,
                        error,
                        bounds,
                        rgb(c.text),
                        DT_WORDBREAK | DT_NOPREFIX,
                    ),
                    None => draw_text(
                        dc,
                        self.font,
                        "正在读取预览…",
                        bounds,
                        rgb(c.muted),
                        DT_NOPREFIX,
                    ),
                },
                Some(DetailContent::Text(text)) => draw_text(
                    dc,
                    self.font,
                    text,
                    bounds,
                    rgb(c.text),
                    DT_WORDBREAK | DT_END_ELLIPSIS | DT_NOPREFIX,
                ),
                None => (),
            }
        } else {
            fill(dc, bounds, rgb(c.canvas));
            bounds.left += px(self.main, 8);
            bounds.bottom = px(self.main, TITLE);
            draw_text(
                dc,
                self.font,
                "本地剪贴板",
                bounds,
                rgb(c.text),
                DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
            );
        }
    }

    fn draw_button(&self, item: &DRAWITEMSTRUCT, paste: bool) {
        let c = colors();
        let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
        let (label, background, text) = if paste {
            if self.entries.is_empty() {
                ("粘贴", c.line, c.muted)
            } else {
                (
                    "粘贴",
                    if pressed { c.tint } else { c.accent },
                    if pressed { c.accent } else { c.on_accent },
                )
            }
        } else {
            ("×", if pressed { c.line } else { c.canvas }, c.text)
        };
        fill(item.hDC, item.rcItem, rgb(background));
        draw_text(
            item.hDC,
            self.font,
            label,
            item.rcItem,
            rgb(text),
            DT_SINGLELINE | DT_CENTER | DT_VCENTER,
        );
    }

    fn draw_row(&self, item: &DRAWITEMSTRUCT) {
        let Some(entry) = self.entries.get(item.itemID as usize) else {
            return;
        };
        let dc = item.hDC;
        let rect = item.rcItem;
        let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
        let c = colors();
        let background = if selected {
            c.tint
        } else if item.itemID.is_multiple_of(2) {
            c.panel
        } else {
            c.alternate
        };
        fill(dc, rect, rgb(background));
        let pad = |n| px(self.main, n);
        if selected {
            fill(
                dc,
                RECT {
                    right: rect.left + pad(3),
                    ..rect
                },
                rgb(c.accent),
            );
        }
        let gutter = rect.left + pad(23);
        draw_text(
            dc,
            self.font,
            &(item.itemID + 1).to_string(),
            RECT {
                right: gutter,
                ..rect
            },
            rgb(if selected { c.accent } else { c.muted }),
            DT_SINGLELINE | DT_CENTER | DT_VCENTER,
        );
        fill(
            dc,
            RECT {
                left: gutter,
                right: gutter + 1,
                ..rect
            },
            rgb(c.line),
        );
        let mut left = gutter + pad(9);
        let icon_extent = px(self.main, 16);
        let icon_column = icon_extent + pad(10);
        if entry.kind == Kind::Image || entry.image_file {
            if let Some(Ok(image)) = self.thumbnails.get(entry.id) {
                draw_image(
                    dc,
                    RECT {
                        left,
                        right: left + pad(55),
                        top: rect.top + pad(4),
                        bottom: rect.bottom - pad(4),
                    },
                    image,
                );
            } else {
                // 缩略图加载中或失败时用图片类型图标兜底。
                let slot = pad(55);
                let top = rect.top + ((rect.bottom - rect.top - icon_extent) / 2).max(0);
                self.draw_icon(dc, entry, left + (slot - icon_extent) / 2, top, icon_extent);
            }
            // 缩略图未就绪时也保留列宽，避免文本左右跳动。
            left += pad(63);
        } else if matches!(entry.kind, Kind::Files | Kind::Folder) {
            let top = rect.top + ((rect.bottom - rect.top - icon_extent) / 2).max(0);
            self.draw_icon(dc, entry, left, top, icon_extent);
            left += icon_column;
        }
        draw_text(
            dc,
            self.font,
            &draw_label(entry),
            RECT {
                left,
                right: rect.right - pad(9),
                ..rect
            },
            rgb(c.text),
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }

    fn error(&self, error: anyhow::Error) {
        let _ = unsafe { SetWindowTextW(self.status, &HSTRING::from(format!("{error:#}"))) };
        let _ = unsafe { ShowWindow(self.status, SW_SHOWNA) };
        self.layout();
    }

    fn dismiss(&self) {
        let _ = unsafe { PostMessageW(Some(self.main), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }

    fn icon_for(&self, entry: &Entry) -> Option<HICON> {
        let (key, name, directory) = match entry.kind {
            Kind::Folder => (String::from("dir:"), String::from("folder"), true),
            Kind::Files => {
                let extension = Path::new(&entry.summary)
                    .extension()
                    .and_then(|value| value.to_str())
                    .map(|value| value.to_ascii_lowercase())
                    .unwrap_or_default();
                (format!("ext:{extension}"), entry.summary.clone(), false)
            }
            Kind::Image => (String::from("image:"), String::from("picture.png"), false),
            Kind::Text => return None,
        };
        let mut icons = self.icons.borrow_mut();
        if let Some(icon) = icons.get(&key) {
            return Some(*icon);
        }
        let icon = load_shell_icon(&name, directory);
        if let Some(icon) = icon {
            icons.insert(key, icon);
        }
        icon
    }

    fn draw_icon(&self, dc: HDC, entry: &Entry, left: i32, top: i32, extent: i32) {
        if let Some(icon) = self.icon_for(entry) {
            let _ = unsafe { DrawIconEx(dc, left, top, icon, extent, extent, 0, None, DI_NORMAL) };
        }
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        if !self.font.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(self.font.0)) };
        }
        for (_, icon) in self.icons.get_mut().drain() {
            let _ = unsafe { DestroyIcon(icon) };
        }
    }
}

fn load_shell_icon(name: &str, directory: bool) -> Option<HICON> {
    let mut info = SHFILEINFOW::default();
    let name = HSTRING::from(if name.is_empty() { "file" } else { name });
    let attributes = if directory {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let result = unsafe {
        SHGetFileInfoW(
            PCWSTR(name.as_ptr()),
            attributes,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES,
        )
    };
    (result != 0 && !info.hIcon.is_invalid()).then_some(info.hIcon)
}

fn child(parent: HWND, class: PCWSTR, title: PCWSTR, id: u16, style: WINDOW_STYLE) -> Result<HWND> {
    Ok(unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            title,
            WS_CHILD | WS_VISIBLE | style,
            0,
            0,
            0,
            0,
            Some(parent),
            Some(HMENU(usize::from(id) as *mut _)),
            None,
            None,
        )
    }?)
}

fn send(window: HWND, msg: u32, w: usize, l: isize) -> isize {
    unsafe { SendMessageW(window, msg, Some(WPARAM(w)), Some(LPARAM(l))) }.0
}

fn ime_composing(window: HWND) -> bool {
    let context = unsafe { ImmGetContext(window) };
    if context.is_invalid() {
        return false;
    }
    let composing = unsafe { ImmGetCompositionStringW(context, GCS_COMPSTR, None, 0) } > 0;
    let _ = unsafe { ImmReleaseContext(window, context) };
    composing
}

fn row_label(entry: &Entry) -> String {
    match entry.kind {
        Kind::Text if entry.summary.is_empty() => "（空白文本）".into(),
        Kind::Text => entry.summary.clone(),
        _ => format!("{}  {}", entry.kind.label(), entry.summary),
    }
}

/// 视觉上由图标/缩略图表达类型，只保留内容摘要。
fn draw_label(entry: &Entry) -> String {
    match entry.kind {
        Kind::Text if entry.summary.is_empty() => "（空白文本）".into(),
        _ => entry.summary.clone(),
    }
}

fn px(window: HWND, value: i32) -> i32 {
    (value * unsafe { GetDpiForWindow(window) } as i32 + 48) / 96
}
fn inside(rect: RECT, p: POINT) -> bool {
    p.x >= rect.left && p.x < rect.right && p.y >= rect.top && p.y < rect.bottom
}
fn client_rect(window: HWND) -> RECT {
    let mut rect = RECT::default();
    let _ = unsafe { GetClientRect(window, &mut rect) };
    rect
}
fn resize(window: HWND, rc: RECT, flags: SET_WINDOW_POS_FLAGS) -> Result<()> {
    Ok(unsafe {
        SetWindowPos(
            window,
            None,
            rc.left,
            rc.top,
            rc.right - rc.left,
            rc.bottom - rc.top,
            flags,
        )
    }?)
}

fn rgb(value: u32) -> COLORREF {
    COLORREF(value.swap_bytes() >> 8)
}
fn fill(dc: HDC, rect: RECT, color: COLORREF) {
    let brush = unsafe { CreateSolidBrush(color) };
    unsafe {
        FillRect(dc, &rect, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}
fn draw_text(
    dc: HDC,
    font: HFONT,
    text: &str,
    mut rect: RECT,
    color: COLORREF,
    format: DRAW_TEXT_FORMAT,
) {
    let mut text: Vec<_> = text.encode_utf16().collect();
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let _ = SetBkMode(dc, TRANSPARENT);
        let _ = SetTextColor(dc, color);
        DrawTextW(dc, &mut text, &mut rect, format);
        let _ = SelectObject(dc, old);
    }
}
fn draw_image(dc: HDC, rect: RECT, image: &Thumbnail) {
    let scale = (f64::from(rect.right - rect.left) / f64::from(image.width))
        .min(f64::from(rect.bottom - rect.top) / f64::from(image.height))
        .min(1.0);
    let width = (scale * f64::from(image.width)).round() as i32;
    let height = (scale * f64::from(image.height)).round() as i32;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: image.width,
            biHeight: -image.height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let _ = unsafe {
        StretchDIBits(
            dc,
            rect.left + (rect.right - rect.left - width) / 2,
            rect.top + (rect.bottom - rect.top - height) / 2,
            width,
            height,
            0,
            0,
            image.width,
            image.height,
            Some(image.pixels.as_ptr().cast()),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        )
    };
}
