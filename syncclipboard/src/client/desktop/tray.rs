//! 原生系统托盘；仅产生桌面操作，不管理窗口或运行时。

use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Clone, Copy)]
pub enum TrayAction {
    Show,
    Toggle,
    Restart,
    Exit,
}

pub struct DesktopTray {
    _icon: TrayIcon,
    menu: Menu,
    toggle: MenuItem,
    restart: MenuItem,
    running: bool,
    items: [(MenuId, TrayAction); 4],
}

impl DesktopTray {
    pub fn new() -> anyhow::Result<Self> {
        let menu = Menu::new();
        let show = MenuItem::new("显示窗口", true, None);
        let toggle = MenuItem::new("启动同步", true, None);
        let restart = MenuItem::new("重启同步", true, None);
        let separator = PredefinedMenuItem::separator();
        let exit = MenuItem::new("退出程序", true, None);
        menu.append_items(&[&show, &toggle, &separator, &exit])?;
        let icon = tray_icon::Icon::from_rgba(super::icon::rgba(32), 32, 32)?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu.clone()))
            .with_tooltip("剪贴板同步")
            .with_icon(icon)
            .build()?;
        let items = [
            (show.id().clone(), TrayAction::Show),
            (toggle.id().clone(), TrayAction::Toggle),
            (restart.id().clone(), TrayAction::Restart),
            (exit.id().clone(), TrayAction::Exit),
        ];
        Ok(Self {
            _icon: tray,
            menu,
            toggle,
            restart,
            running: false,
            items,
        })
    }

    /// 菜单只暴露当前可执行的动作：停止时只有“启动同步”，运行时多出“重启同步”。
    pub fn sync_state(&mut self, running: bool) -> anyhow::Result<()> {
        if self.running == running {
            return Ok(());
        }
        if running {
            self.menu.insert(&self.restart, 2)?;
            self.toggle.set_text("停止同步");
        } else {
            self.menu.remove(&self.restart)?;
            self.toggle.set_text("启动同步");
        }
        self.running = running;
        Ok(())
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
