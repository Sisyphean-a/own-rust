use eframe::egui;

use super::theme::{PANEL, TEXT};

pub(super) fn configure_native_window(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;

    let Ok(handle) = cc.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(handle.hwnd.get() as *mut std::ffi::c_void);
    if let Err(error) = fit_native_window(hwnd) {
        tracing::warn!("无法按显示器工作区调整启动窗口：{error}");
    }
    install_native_titlebar(hwnd);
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

    let colorref = |color: egui::Color32| u32::from_le_bytes([color.r(), color.g(), color.b(), 0]);
    // eframe 此时尚未显示窗口。背景与文字一起设定，避免首帧使用不同主题的颜色。
    for (attribute, value) in [
        (DWMWA_USE_IMMERSIVE_DARK_MODE, 1),
        (DWMWA_CAPTION_COLOR, colorref(PANEL)),
        (DWMWA_TEXT_COLOR, colorref(TEXT)),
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
