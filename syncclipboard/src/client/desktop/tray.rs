//! 原生系统托盘；仅产生桌面操作，不管理窗口或运行时。

use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Clone, Copy)]
pub enum TrayAction {
    Show,
    Start,
    Stop,
    Exit,
}

pub struct DesktopTray {
    _icon: TrayIcon,
    items: [(MenuId, TrayAction); 4],
}

impl DesktopTray {
    pub fn new() -> anyhow::Result<Self> {
        let menu = Menu::new();
        let show = MenuItem::new("显示窗口", true, None);
        let start = MenuItem::new("启动同步", true, None);
        let stop = MenuItem::new("停止同步", true, None);
        let separator = PredefinedMenuItem::separator();
        let exit = MenuItem::new("退出程序", true, None);
        menu.append_items(&[&show, &start, &stop, &separator, &exit])?;
        let icon = tray_icon::Icon::from_rgba(super::icon::rgba(32), 32, 32)?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("剪贴板同步")
            .with_icon(icon)
            .build()?;
        Ok(Self {
            _icon: tray,
            items: [
                (show.id().clone(), TrayAction::Show),
                (start.id().clone(), TrayAction::Start),
                (stop.id().clone(), TrayAction::Stop),
                (exit.id().clone(), TrayAction::Exit),
            ],
        })
    }

    pub fn actions(&self) -> Vec<TrayAction> {
        let mut actions = Vec::new();
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if let Some((_, action)) = self.items.iter().find(|(id, _)| *id == event.id) {
                actions.push(*action);
            }
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                actions.push(TrayAction::Show);
            }
        }
        actions
    }
}
