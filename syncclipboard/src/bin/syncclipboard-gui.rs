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
use gpui::{
    AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use gpui_component::Root;
use syncclipboard::client::config::{AppPaths, ClientConfig};
use syncclipboard::client::history::ClientHistoryStore;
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
    theme::load(&paths.root)?;
    let config = ClientConfig::load(&paths)?;
    let app = GuiApp::new(paths, config, no_proxy)?;
    Application::new()
        .with_assets(gpui_component_assets::Assets)
        .run(move |cx| {
            gpui_component::init(cx);
            gpui_component::set_locale("zh-CN");
            theme::install(cx);
            cx.on_window_closed(|cx| cx.quit()).detach();
            let options = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("剪贴板同步".into()),
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1040.), px(700.)),
                    cx,
                ))),
                window_min_size: Some(size(px(700.), px(440.))),
                ..Default::default()
            };
            if let Err(error) = cx.open_window(options, move |window, cx| {
                #[cfg(windows)]
                {
                    native_window::configure_native_window(window, cx);
                    // 由 GPUI 销毁 HWND，避免系统默认关闭后再次注销拖放和销毁窗口。
                    window.on_window_should_close(cx, |window, _| {
                        window.remove_window();
                        false
                    });
                }
                let view = cx.new(|cx| app.attach(window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            }) {
                #[cfg(windows)]
                quick_history::show_error(&format!("无法打开管理窗口：{error:#}"));
                tracing::error!("无法打开管理窗口：{error:#}");
                cx.quit();
            }
        });
    Ok(())
}
