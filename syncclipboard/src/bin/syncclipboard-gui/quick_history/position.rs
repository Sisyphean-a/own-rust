use anyhow::{Context, Result, ensure};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetPhysicalCursorPos, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
};

pub(super) const PANEL_SIZE: [i32; 2] = [370, 400];
const CURSOR_GAP: i32 = 8;
const BASE_DPI: i32 = 96;

pub(super) fn snapshot_cursor() -> Result<POINT> {
    // 混合缩放下，托盘线程必须先进入逐屏 DPI 上下文，否则鼠标坐标可能被虚拟化。
    let original =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    ensure!(!original.0.is_null(), "无法在逐屏 DPI 上下文中读取鼠标位置");
    let mut cursor = POINT::default();
    let read = unsafe { GetPhysicalCursorPos(&mut cursor) };
    let restored = unsafe { SetThreadDpiAwarenessContext(original) };
    ensure!(!restored.0.is_null(), "无法恢复托盘线程的 DPI 上下文");
    read.context("无法读取鼠标位置")?;
    Ok(cursor)
}

pub(super) fn work_area(cursor: POINT) -> Result<RECT> {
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
    Ok(work)
}

pub(super) fn place_at_cursor(window: HWND, [x, y]: [i32; 2]) -> Result<()> {
    let cursor = POINT { x, y };
    let work = work_area(cursor)?;
    // 在显示前移到目标屏，再用该屏的实际 DPI 校正。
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

pub(super) fn detail_bounds(
    cursor: POINT,
    work: RECT,
    panel: RECT,
    [width, height]: [i32; 2],
    gap: i32,
) -> RECT {
    let width = width.min(work.right - work.left);
    let height = height.min(work.bottom - work.top);
    let right = panel.right + gap;
    let left = panel.left - gap - width;
    let x = if right + width <= work.right {
        right
    } else if left >= work.left {
        left
    } else {
        next_to(cursor.x, work.left, work.right, width, gap)
    }
    .clamp(work.left, work.right - width);
    let y = next_to(cursor.y, work.top, work.bottom, height, gap);
    RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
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
