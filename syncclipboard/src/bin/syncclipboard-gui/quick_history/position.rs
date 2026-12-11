use anyhow::{Context, Result, bail, ensure};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};

pub(super) const PANEL_SIZE: [i32; 2] = [370, 400];
const CURSOR_GAP: i32 = 8;
const BASE_DPI: i32 = 96;

pub(super) fn place_at_cursor(cc: &eframe::CreationContext<'_>, [x, y]: [i32; 2]) -> Result<()> {
    let handle = cc.window_handle().context("无法取得本地面板的窗口句柄")?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        bail!("本地面板不是 Windows 窗口");
    };
    let window = HWND(handle.hwnd.get() as *mut _);
    let cursor = POINT { x, y };
    let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    ensure!(
        unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool(),
        "无法读取鼠标所在显示器的工作区"
    );
    let work = info.rcWork;
    ensure!(
        work.left < work.right && work.top < work.bottom,
        "显示器工作区无效"
    );

    // eframe 首帧前隐藏窗口；先移到目标屏，再用窗口在该屏的实际 DPI 校正。
    let initial_dpi = window_dpi(window)?;
    move_to(window, panel_bounds(cursor, work, initial_dpi))?;
    let monitor_dpi = window_dpi(window)?;
    if monitor_dpi != initial_dpi {
        move_to(window, panel_bounds(cursor, work, monitor_dpi))?;
    }
    Ok(())
}

fn window_dpi(window: HWND) -> Result<i32> {
    let dpi = unsafe { GetDpiForWindow(window) } as i32;
    ensure!(dpi > 0, "无法读取面板的 DPI");
    Ok(dpi)
}

fn move_to(window: HWND, bounds: RECT) -> Result<()> {
    unsafe {
        SetWindowPos(
            window,
            None,
            bounds.left,
            bounds.top,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
    }
    .context("无法在鼠标所在显示器定位面板")
}

fn panel_bounds(cursor: POINT, work: RECT, dpi: i32) -> RECT {
    let scale = |value| (value * dpi + BASE_DPI / 2) / BASE_DPI;
    let gap = scale(CURSOR_GAP);
    let width = scale(PANEL_SIZE[0]).min(work.right - work.left);
    let height = scale(PANEL_SIZE[1]).min(work.bottom - work.top);
    let left = next_to(cursor.x, work.left, work.right, width, gap);
    let top = next_to(cursor.y, work.top, work.bottom, height, gap);
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

fn next_to(cursor: i32, start: i32, end: i32, size: i32, gap: i32) -> i32 {
    let after = cursor + gap;
    let before = cursor - gap - size;
    let latest = end - size;
    let preferred = if after <= latest || (before < start && end - cursor >= cursor - start) {
        after
    } else {
        before
    };
    preferred.clamp(start, latest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_below_and_to_the_right_with_a_scaled_gap() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 3200,
            bottom: 1904,
        };
        let placed = panel_bounds(POINT { x: 500, y: 500 }, work, 192);
        assert_eq!(
            placed,
            RECT {
                left: 516,
                top: 516,
                right: 1256,
                bottom: 1316
            }
        );
    }

    #[test]
    fn flips_on_a_secondary_display_above_the_primary() {
        let work = RECT {
            left: 500,
            top: -1680,
            right: 3060,
            bottom: -80,
        };
        let placed = panel_bounds(POINT { x: 3056, y: -90 }, work, 144);
        assert_eq!(
            placed,
            RECT {
                left: 2489,
                top: -702,
                right: 3044,
                bottom: -102
            }
        );
    }

    #[test]
    fn fits_a_small_work_area_even_with_the_cursor_over_the_taskbar() {
        let work = RECT {
            left: -640,
            top: -300,
            right: -280,
            bottom: 0,
        };
        let placed = panel_bounds(POINT { x: -500, y: 25 }, work, 192);
        assert_eq!(placed, work);
    }
}
