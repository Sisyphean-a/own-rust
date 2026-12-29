mod desktop;
mod files;
mod history;
mod overview;
mod settings;
mod snippets;

use super::theme::{badge, colors, muted};
use desktop::DesktopSession;
use gpui::{
    AnyElement, Context, Entity, FontWeight, Render, ScrollHandle, Timer, Window, div, prelude::*,
    px, rgb,
};
use gpui_component::{
    Disableable, Icon, IconName, Root, Sizable,
    button::{Button, ButtonVariants},
    clipboard::Clipboard,
    h_flex,
    input::{Input, InputEvent, InputState},
    spinner::Spinner,
    v_flex,
};
use history::HistoryPage;
use settings::Settings;
use std::time::Duration;
use syncclipboard::client::config::{AppPaths, ClientConfig};
use syncclipboard::client::desktop::DesktopAction;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    History,
    Snippets,
    Files,
    Logs,
    Settings,
}
impl Tab {
    const ALL: [Self; 6] = [
        Self::Overview,
        Self::History,
        Self::Snippets,
        Self::Files,
        Self::Logs,
        Self::Settings,
    ];
    fn title(self) -> &'static str {
        match self {
            Self::Overview => "同步概览",
            Self::History => "剪贴板历史",
            Self::Snippets => "文本库",
            Self::Files => "文件同步",
            Self::Logs => "运行日志",
            Self::Settings => "设置",
        }
    }
    fn icon(self) -> IconName {
        match self {
            Self::Overview => IconName::LayoutDashboard,
            Self::History => IconName::GalleryVerticalEnd,
            Self::Snippets => IconName::BookOpen,
            Self::Files => IconName::Folder,
            Self::Logs => IconName::SquareTerminal,
            Self::Settings => IconName::Settings,
        }
    }
}

pub(super) struct GuiApp {
    paths: AppPaths,
    settings: Settings,
    desktop: DesktopSession,
    history: HistoryPage,
    snippets: snippets::Page,
    snippet_drafts: std::collections::HashMap<String, snippets::Draft>,
    files: files::Page,
    tab: Tab,
    log_search: Option<Entity<InputState>>,
    log_scroll: ScrollHandle,
    confirm_clear_logs: bool,
    show_log_details: bool,
    more_actions: bool,
}
impl GuiApp {
    pub(super) fn new(
        paths: AppPaths,
        config: ClientConfig,
        no_proxy: bool,
    ) -> anyhow::Result<Self> {
        let desktop = DesktopSession::new(&paths, no_proxy)?;
        Ok(Self {
            paths,
            settings: Settings::new(config, no_proxy),
            desktop,
            history: HistoryPage::new(),
            snippets: snippets::Page::default(),
            snippet_drafts: Default::default(),
            files: files::Page::default(),
            tab: Tab::Overview,
            log_search: None,
            log_scroll: ScrollHandle::new(),
            confirm_clear_logs: false,
            show_log_details: false,
            more_actions: false,
        })
    }
    pub(super) fn attach(mut self, window: &mut Window, cx: &mut Context<Self>) -> Self {
        #[cfg(not(windows))]
        {
            let view = cx.weak_entity();
            window.on_window_should_close(cx, move |window, cx| {
                if view
                    .upgrade()
                    .is_some_and(|v| v.read(cx).desktop.has_tray())
                {
                    window.minimize_window();
                    false
                } else {
                    true
                }
            });
        }
        self.desktop.tick(window);
        cx.spawn_in(window, async move |view, cx| {
            loop {
                Timer::after(Duration::from_millis(200)).await;
                if view
                    .update_in(cx, |app, window, cx| app.tick(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        self
    }
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let busy = self.settings.task_pending();
        if self.settings.poll_task() {
            self.desktop.action(DesktopAction::ApplySaved);
        }
        let changed = self.desktop.tick(window);
        if self.desktop.take_history_changed() {
            self.history.request_refresh();
        }
        let preview_pending = self.tab == Tab::Files && self.files.preview_pending();
        if changed || busy != self.settings.task_pending() || preview_pending {
            if !self.desktop.running() {
                self.more_actions = false;
            }
            if self.tab == Tab::Logs
                && self.log_scroll.offset().y + self.log_scroll.max_offset().height <= px(1.)
            {
                self.log_scroll.scroll_to_bottom();
            }
            cx.notify();
        }
    }
    fn navigate(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.confirm_clear_logs = false;
        self.more_actions = false;
        self.tab = tab;
        if tab == Tab::Snippets {
            self.refresh_snippets();
        }
        if tab == Tab::Files && !self.desktop.state.files.scope.is_empty() {
            self.desktop.action(DesktopAction::Files(
                self.desktop.state.files.scope.clone(),
                syncclipboard::client::file_sync::Action::Refresh,
            ));
        }
        if tab == Tab::Logs {
            self.log_scroll.scroll_to_bottom();
        }
        cx.notify();
    }
    fn sidebar(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut side = v_flex()
            .w(px(if compact { 64. } else { 184. }))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(colors().panel))
            .border_r_1()
            .border_color(rgb(colors().line))
            .p_3()
            .gap_1()
            .child(
                h_flex()
                    .h(px(40.))
                    .gap_2()
                    .justify_center()
                    .mb_2()
                    .child(
                        h_flex()
                            .justify_center()
                            .size(px(32.))
                            .rounded_lg()
                            .bg(rgb(colors().accent))
                            .text_color(rgb(colors().on_accent))
                            .child(
                                v_flex()
                                    .items_center()
                                    .child(Icon::new(IconName::ArrowRight).size_5().mb(px(-5.)))
                                    .child(Icon::new(IconName::ArrowLeft).size_5().mt(px(-5.))),
                            ),
                    )
                    .when(!compact, |d| {
                        d.child(
                            div()
                                .font_weight(FontWeight::BOLD)
                                .text_base()
                                .child("SyncClipboard"),
                        )
                    }),
            );
        for tab in Tab::ALL {
            if !cfg!(windows) && tab == Tab::Snippets {
                continue;
            }
            let active = self.tab == tab;
            side = side.child(
                h_flex()
                    .id(tab.title())
                    .tab_index(0)
                    .on_key_down(cx.listener(move |app, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            app.navigate(tab, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .focus(|s| s.border_2().border_color(rgb(colors().accent)))
                    .h(px(36.))
                    .px_3()
                    .gap_3()
                    .rounded_lg()
                    .cursor_pointer()
                    .when(compact, |d| {
                        d.justify_center().tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(tab.title()).build(window, cx)
                        })
                    })
                    .when(active, |d| {
                        d.bg(rgb(colors().tint))
                            .text_color(rgb(colors().accent))
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!active, |d| {
                        d.text_color(rgb(colors().muted))
                            .hover(|s| s.bg(rgb(colors().line)).text_color(rgb(colors().text)))
                    })
                    .child(Icon::new(tab.icon()).size_5())
                    .when(!compact, |d| d.child(tab.title()))
                    .on_click(cx.listener(move |app, _, _, cx| app.navigate(tab, cx))),
            );
        }
        let (icon, label) = if colors().dark {
            (IconName::Sun, "切换到浅色")
        } else {
            (IconName::Moon, "切换到深色")
        };
        side.child(div().flex_1()).child(
            Button::new("switch-theme")
                .ghost()
                .icon(icon)
                .when(!compact, |b| b.label(label))
                .tooltip(label)
                .on_click(cx.listener(|app, _, window, cx| {
                    if let Err(error) = crate::theme::toggle(&app.paths.root, cx) {
                        use gpui_component::{WindowExt, notification::Notification};
                        window.push_notification(
                            Notification::error(format!("无法保存主题：{error}")),
                            cx,
                        );
                        return;
                    }
                    #[cfg(windows)]
                    crate::native_window::refresh_titlebar(window);
                    window.refresh();
                    cx.notify();
                })),
        )
    }
    fn ui_logs(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let search = self.log_search.get_or_insert_with(|| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("搜索日志"));
            cx.subscribe(&input, |app, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    app.log_scroll.scroll_to_bottom();
                    cx.notify();
                }
            })
            .detach();
            input
        });
        let query = search.read(cx).value();
        let logs = &self.desktop.state.logs;
        let mut list = v_flex()
            .id("logs")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.log_scroll)
            .rounded_lg()
            .bg(rgb(colors().panel));
        let mut count = 0;
        let query = query.trim();
        for (ix, entry) in logs.iter().enumerate() {
            let summary_match = entry.time.contains(query) || entry.message.contains(query);
            if !summary_match && !entry.detail.as_ref().is_some_and(|s| s.contains(query)) {
                continue;
            }
            count += 1;
            let mut body = v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(entry.message.clone());
            let mut line = format!("[{}] {}", entry.time, entry.message);
            if let Some(detail) = &entry.detail {
                line.push_str(" · ");
                line.push_str(detail);
                if self.show_log_details || !summary_match {
                    body = body.child(muted(detail.clone()).w_full().whitespace_normal());
                }
            }
            list = list.child(
                h_flex()
                    .flex_shrink_0()
                    .items_start()
                    .px_3()
                    .py_1()
                    .min_h(px(32.))
                    .text_size(px(13.))
                    .gap_3()
                    .border_b_1()
                    .border_color(rgb(colors().line))
                    .hover(|d| d.bg(rgb(colors().line)))
                    .child(muted(entry.time.clone()).flex_shrink_0())
                    .child(body)
                    .child(Clipboard::new(("copy-log", ix)).value(line)),
            );
        }
        if count == 0 {
            list = list.child(
                muted(if logs.is_empty() {
                    "还没有运行日志。启动同步后，新日志会显示在这里。"
                } else {
                    "没有匹配的日志，试试其他关键词"
                })
                .p_6(),
            );
        }
        let toolbar = if self.confirm_clear_logs {
            h_flex()
                .gap_2()
                .child(muted("清空本次运行的日志？不会删除剪贴板历史。").flex_1())
                .child(
                    Button::new("cancel-clear")
                        .label("取消")
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.confirm_clear_logs = false;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("confirm-clear")
                        .danger()
                        .label("确认清空")
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.confirm_clear_logs = false;
                            app.desktop.action(DesktopAction::ClearLogs);
                            cx.notify();
                        })),
                )
        } else {
            h_flex()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .max_w(px(340.))
                        .child(Input::new(search).prefix(IconName::Search).cleanable(true)),
                )
                .child(muted(format!("{count} / {} 条", logs.len())))
                .child(div().flex_1())
                .child(
                    Button::new("log-details")
                        .ghost()
                        .label(if self.show_log_details {
                            "收起详情"
                        } else {
                            "展开详情"
                        })
                        .disabled(logs.is_empty())
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.show_log_details = !app.show_log_details;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("clear")
                        .outline()
                        .label("清空日志")
                        .disabled(logs.is_empty())
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.confirm_clear_logs = true;
                            cx.notify();
                        })),
                )
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .gap_4()
            .child(toolbar)
            .child(list)
            .into_any_element()
    }
}
impl Render for GuiApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = window.viewport_size().width < px(900.);
        let page = match self.tab {
            Tab::Overview => self.ui_overview(cx),
            Tab::Snippets => self.ui_snippets(window, cx),
            Tab::Files => self.ui_files(window, cx),
            Tab::History => self.ui_history(window, cx),
            Tab::Settings => self.ui_settings(window, cx),
            Tab::Logs => self.ui_logs(window, cx),
        };
        let popup = self.files_popup(window, cx);
        let state = &self.desktop.state;
        let remote = state.active_server.as_ref().filter(|_| state.running);
        let busy = state.pending;
        h_flex()
            .relative()
            .size_full()
            .bg(rgb(colors().canvas))
            .text_color(rgb(colors().text))
            .text_sm()
            .child(self.sidebar(compact, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .when(!matches!(self.tab, Tab::Files | Tab::Snippets), |page| {
                        page.child(
                            h_flex()
                                .h(px(48.))
                                .px_4()
                                .gap_4()
                                .flex_shrink_0()
                                .border_b_1()
                                .border_color(rgb(colors().line))
                                .child(
                                    div()
                                        .text_size(px(15.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(self.tab.title()),
                                )
                                .when(self.tab != Tab::Overview, |bar| {
                                    bar.when_some(remote, |bar, server| {
                                        bar.child(
                                            muted(server.address.clone()).min_w_0().truncate(),
                                        )
                                    })
                                }),
                        )
                    })
                    .child(v_flex().flex_1().min_h_0().px_4().py_3().child(page))
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .h(px(32.))
                            .px_4()
                            .gap_3()
                            .bg(rgb(colors().panel))
                            .border_t_1()
                            .border_color(rgb(colors().line))
                            .child(badge(
                                state.status.label(),
                                overview::status_color(state.status),
                            ))
                            .when(busy, |bar| {
                                bar.child(Spinner::new().small()).child(muted("同步中…"))
                            })
                            .when_some(remote, |bar, r| {
                                bar.child(div().flex_1()).child(muted(format!(
                                    "自动上传 {}　自动拉取 {}　历史同步 {}",
                                    if r.auto_upload { "开" } else { "关" },
                                    if r.auto_pull { "开" } else { "关" },
                                    if r.history_sync { "开" } else { "关" }
                                )))
                            }),
                    ),
            )
            .children(popup)
            .children(Root::render_dialog_layer(window, cx))
            .children(Root::render_notification_layer(window, cx))
    }
}
