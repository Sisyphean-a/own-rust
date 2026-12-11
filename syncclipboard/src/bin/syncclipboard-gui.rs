//! SyncClipboard 桌面设置与状态窗口。

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
#[path = "syncclipboard-gui/windows_host.rs"]
mod windows_host;

#[path = "syncclipboard-gui/app/mod.rs"]
mod app;
#[cfg(windows)]
#[path = "syncclipboard-gui/native_window.rs"]
mod native_window;
#[cfg(windows)]
#[path = "syncclipboard-gui/quick_history.rs"]
mod quick_history;
#[path = "syncclipboard-gui/theme.rs"]
mod theme;

use std::path::PathBuf;

use app::GuiApp;
use eframe::egui;
use syncclipboard::client::config::{AppPaths, ClientConfig};
use syncclipboard::client::desktop::icon;
use syncclipboard::client::history::ClientHistoryStore;
use theme::{install_fonts, install_theme};

fn window_icon() -> egui::IconData {
    const SIZE: u32 = 64;
    egui::IconData {
        rgba: icon::rgba(SIZE as usize),
        width: SIZE,
        height: SIZE,
    }
}

#[cfg(windows)]
#[derive(PartialEq, Eq)]
enum DesktopMode {
    Show,
    Background,
    Viewer,
    QuickHistory { target: isize, cursor: [i32; 2] },
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut data_dir = None;
    let mut no_proxy = false;
    let mut smoke_test = false;
    #[cfg(windows)]
    let mut mode = DesktopMode::Show;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--data-dir") => {
                data_dir = Some(PathBuf::from(args.next().ok_or("缺少数据目录")?))
            }
            Some("--no-proxy") => no_proxy = true,
            Some("--smoke-test") => smoke_test = true,
            #[cfg(windows)]
            Some("--agent-view") => mode = DesktopMode::Viewer,
            #[cfg(windows)]
            Some("--background") => mode = DesktopMode::Background,
            #[cfg(windows)]
            Some("--quick-history-target") => {
                let target = args.next().ok_or("缺少粘贴目标窗口")?;
                let x = args.next().ok_or("缺少鼠标横坐标")?;
                let y = args.next().ok_or("缺少鼠标纵坐标")?;
                mode = DesktopMode::QuickHistory {
                    target: target.to_str().ok_or("粘贴目标无效")?.parse()?,
                    cursor: [
                        x.to_str().ok_or("鼠标横坐标无效")?.parse()?,
                        y.to_str().ok_or("鼠标纵坐标无效")?.parse()?,
                    ],
                };
            }
            _ => return Err("未知的桌面启动参数".into()),
        }
    }
    let paths = AppPaths::resolve(data_dir)?;
    if smoke_test {
        let _store = ClientHistoryStore::open(&paths.database_path, &paths.history_dir)?;
        return Ok(());
    }
    #[cfg(windows)]
    if let DesktopMode::QuickHistory { target, cursor } = mode {
        if let Err(error) = quick_history::run_panel(&paths.root, target, cursor) {
            quick_history::show_error(&format!("{error:#}"));
            return Err(error.into());
        }
        return Ok(());
    }
    #[cfg(windows)]
    if mode != DesktopMode::Viewer {
        if let Err(error) = windows_host::run(paths, no_proxy, mode == DesktopMode::Show) {
            use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
            let text = windows::core::HSTRING::from(format!("桌面后台运行失败：{error:#}"));
            unsafe {
                MessageBoxW(None, &text, windows::core::w!("剪贴板同步"), MB_ICONERROR);
            }
            return Err(error.into());
        }
        return Ok(());
    }
    #[cfg(not(windows))]
    let Some(_instance) = syncclipboard::client::platform::acquire_instance()? else {
        return Ok(());
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let config = ClientConfig::load(&paths)?;
    let app = GuiApp::new(paths, config, no_proxy)?;
    eframe::run_native(
        "SyncClipboard",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([1000.0, 640.0])
                .with_min_inner_size([700.0, 400.0])
                .with_title("剪贴板同步")
                .with_icon(window_icon()),
            centered: true,
            persist_window: false,
            ..Default::default()
        },
        Box::new(move |cc| {
            #[cfg(windows)]
            native_window::configure_native_window(cc);
            install_fonts(&cc.egui_ctx);
            install_theme(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )?;
    Ok(())
}
