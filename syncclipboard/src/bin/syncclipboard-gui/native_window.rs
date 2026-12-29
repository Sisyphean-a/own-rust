use super::theme::colors;
use windows::Win32::Foundation::HWND;

fn window_handle(cc: &gpui::Window) -> Option<HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(cc).ok()?.as_raw() else {
        return None;
    };
    Some(HWND(handle.hwnd.get() as *mut std::ffi::c_void))
}

pub(super) fn refresh_titlebar(window: &gpui::Window) {
    if let Some(hwnd) = window_handle(window) {
        install_native_titlebar(hwnd);
    }
}

pub(super) fn configure_native_window(cc: &gpui::Window, cx: &mut gpui::App) {
    let Some(hwnd) = window_handle(cc) else {
        return;
    };
    install_native_titlebar(hwnd);
    // SetWindowPos 会同步回调 GPUI；等 open_window 释放应用借用后再调整。
    cx.spawn(async move |_| {
        if let Err(error) = fit_native_window(hwnd) {
            tracing::warn!("无法按显示器工作区调整启动窗口：{error}");
        }
    })
    .detach();
}

fn fit_native_window(hwnd: windows::Win32::Foundation::HWND) -> anyhow::Result<()> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    };

    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    anyhow::ensure!(
        unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool(),
        "无法读取当前显示器的工作区"
    );
    let mut window = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut window)? };
    let work = info.rcWork;
    let (available_width, available_height) = (work.right - work.left, work.bottom - work.top);
    // 工作区已排除任务栏；以外框大小限位，避免高 DPI 下连标题栏一起越界。
    let width = (window.right - window.left).min(available_width - 32);
    let height = (window.bottom - window.top).min(available_height - 32);
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            work.left + (available_width - width) / 2,
            work.top + (available_height - height) / 2,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )?;
    }
    Ok(())
}

fn install_native_titlebar(hwnd: windows::Win32::Foundation::HWND) {
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
    };
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW};

    let mut contrast = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    if unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            Some((&mut contrast as *mut HIGHCONTRASTW).cast()),
            Default::default(),
        )
    }
    .is_ok()
        && contrast.dwFlags.contains(HCF_HIGHCONTRASTON)
    {
        return;
    }

    let colorref = |color: u32| color.swap_bytes() >> 8;
    for (attribute, value) in [
        (DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(colors().dark)),
        (DWMWA_CAPTION_COLOR, colorref(colors().panel)),
        (DWMWA_TEXT_COLOR, colorref(colors().text)),
    ] {
        // 较旧的 Windows 不支持自定义标题栏颜色，仍可使用系统标题栏。
        if let Err(error) = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                attribute,
                (&value as *const u32).cast(),
                std::mem::size_of_val(&value) as u32,
            )
        } {
            tracing::debug!("系统拒绝标题栏属性 {}：{error}", attribute.0);
        }
    }
}
