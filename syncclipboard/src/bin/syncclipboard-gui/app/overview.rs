use super::super::theme::{card, colors, heading, muted};
use super::{GuiApp, Tab};
use gpui::{AnyElement, Context, FontWeight, div, prelude::*, px, rgb};
use gpui_component::{
    Disableable, Icon, IconName, Sizable,
    button::{Button, ButtonVariants},
    clipboard::Clipboard,
    h_flex,
    spinner::Spinner,
    v_flex,
};
use syncclipboard::client::{
    desktop::{Connection, DesktopAction, Feedback, profile_label},
    sync::EngineCommand,
};

pub(super) fn status_color(status: Connection) -> u32 {
    match status {
        Connection::Ready | Connection::Realtime => colors().accent,
        Connection::Connecting | Connection::Polling => colors().warning,
        Connection::Failed => colors().danger,
        Connection::Stopped => colors().muted,
    }
}
impl GuiApp {
    fn start_sync(&mut self) {
        if let Err(error) = self.settings.save_for_start(&self.paths) {
            let text = format!("无法启动同步：{error}。请检查设置后重试。");
            self.desktop.log(&text);
            self.desktop.state.feedback = Some(Feedback { text, error: true });
            return;
        }
        self.desktop.action(DesktopAction::Start);
    }
    fn controls(&self, cx: &mut Context<Self>) -> gpui::Div {
        let reason = self.desktop.command_unavailable();
        let busy = self.settings.task_pending();
        let row = h_flex().gap_2().flex_wrap();
        if self.desktop.state.status == Connection::Connecting {
            return row.child(Spinner::new()).child(
                Button::new("cancel")
                    .label("取消连接")
                    .on_click(cx.listener(|app, _, _, _| app.desktop.stop_sync())),
            );
        }
        if !self.desktop.running() {
            return if self.settings.config().server.is_configured() {
                row.child(
                    Button::new("start")
                        .label("启动同步")
                        .primary()
                        .disabled(busy)
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.start_sync();
                            cx.notify();
                        })),
                )
            } else {
                row.child(
                    Button::new("configure")
                        .primary()
                        .label("配置远端")
                        .icon(IconName::Plus)
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.settings.open_remote_page();
                            app.navigate(Tab::Settings, cx);
                        })),
                )
            };
        }
        let hint = if self
            .desktop
            .state
            .active_server
            .as_ref()
            .is_some_and(|s| s.history_sync)
        {
            "同步剪贴板和历史记录，不改变自动同步设置"
        } else {
            "同步剪贴板，不改变自动同步设置"
        };
        row.child(
            Button::new("sync")
                .label("立即同步")
                .icon(IconName::Replace)
                .primary()
                .disabled(reason.is_some())
                .tooltip(reason.unwrap_or(hint))
                .on_click(
                    cx.listener(|app, _, _, _| app.desktop.send_command(EngineCommand::SyncNow)),
                ),
        )
        .child(
            Button::new("stop")
                .outline()
                .label("停止同步")
                .on_click(cx.listener(|app, _, _, _| app.desktop.stop_sync())),
        )
        .child(
            Button::new("more")
                .ghost()
                .icon(IconName::Ellipsis)
                .tooltip("更多操作")
                .on_click(cx.listener(|app, _, _, cx| {
                    app.more_actions = !app.more_actions;
                    cx.notify();
                })),
        )
    }
    fn extra_actions(&self, cx: &mut Context<Self>) -> gpui::Div {
        let disabled = self.desktop.command_unavailable().is_some();
        h_flex()
            .flex_wrap()
            .gap_2()
            .child(
                Button::new("push")
                    .small()
                    .label("上传本机剪贴板")
                    .icon(IconName::ArrowUp)
                    .disabled(disabled)
                    .on_click(cx.listener(|app, _, _, _| {
                        app.desktop.send_command(EngineCommand::PushClipboard)
                    })),
            )
            .child(
                Button::new("pull")
                    .small()
                    .label("拉取远端剪贴板")
                    .icon(IconName::ArrowDown)
                    .disabled(disabled)
                    .on_click(cx.listener(|app, _, _, _| {
                        app.desktop.send_command(EngineCommand::PullRemote)
                    })),
            )
            .child(
                Button::new("restart")
                    .small()
                    .label("重启同步")
                    .tooltip("重新加载配置并重建同步引擎")
                    .disabled(self.settings.task_pending())
                    .on_click(cx.listener(|app, _, _, _| app.desktop.restart_sync())),
            )
    }
    pub(super) fn ui_overview(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.desktop.state;
        let remote = state.active_server.as_ref().filter(|_| state.running);
        let configured = self.settings.config().server.is_configured();
        let address = remote
            .map(|r| r.address.as_str())
            .unwrap_or(&self.settings.config().server.server_address);
        let status = state.status;
        let color = status_color(status);
        let setup = !configured && !state.running && state.connection_error.is_none();
        let mut summary = card().flex_shrink_0().p_4().gap_3().child(
            h_flex()
                .gap_3()
                .child(
                    h_flex()
                        .justify_center()
                        .flex_shrink_0()
                        .size(px(48.))
                        .rounded_xl()
                        .bg(rgb(colors().tint))
                        .text_color(rgb(color))
                        .child(Icon::new(IconName::Globe).large()),
                )
                .child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .gap_1()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(15.))
                                .text_color(rgb(if setup { colors().text } else { color }))
                                .child(if setup {
                                    "连接你的第一台服务器"
                                } else {
                                    status.label()
                                }),
                        )
                        .child(if address.trim().is_empty() {
                            muted("请先配置远端地址和账户。")
                        } else {
                            h_flex()
                                .gap_1()
                                .child(muted(address.to_owned()).min_w_0().truncate())
                                .child(Clipboard::new("copy-address").value(address.to_owned()))
                        }),
                )
                .child(self.controls(cx).flex_shrink_0()),
        );
        if self.more_actions && state.running && status != Connection::Connecting {
            summary = summary.child(self.extra_actions(cx));
        }
        if let Some(msg) = &state.connection_error {
            summary = summary.child(
                h_flex()
                    .gap_2()
                    .text_color(rgb(colors().danger))
                    .child(div().flex_1().child(msg.clone()))
                    .child(Clipboard::new("copy-error").value(msg.clone())),
            );
        }
        if let Some(feedback) = &state.feedback {
            summary = summary.child(
                div()
                    .text_color(rgb(if feedback.error {
                        colors().danger
                    } else {
                        colors().accent
                    }))
                    .child(feedback.text.clone()),
            );
        }
        let mut table = v_flex()
            .rounded_xl()
            .border_1()
            .border_color(rgb(colors().line))
            .bg(rgb(colors().panel))
            .overflow_hidden()
            .flex_shrink_0();
        if state.transfers.is_empty() {
            table = table.child(
                v_flex()
                    .items_center()
                    .py_8()
                    .gap_3()
                    .text_color(rgb(colors().muted))
                    .child(Icon::new(IconName::Inbox).large())
                    .child("本次运行暂无传输记录"),
            );
        } else {
            table = table.child(
                h_flex()
                    .bg(rgb(colors().hover))
                    .px_5()
                    .py_2()
                    .children(["时间", "方向", "类型"].map(|s| muted(s).flex_1())),
            );
            for (time, direction, kind) in &state.transfers {
                let upload = direction.contains("上传");
                let (icon, tone) = if upload {
                    (IconName::ArrowUp, colors().success)
                } else {
                    (IconName::ArrowDown, colors().accent)
                };
                table = table.child(
                    h_flex()
                        .px_5()
                        .py_2()
                        .border_t_1()
                        .border_color(rgb(colors().line))
                        .hover(|s| s.bg(rgb(colors().line)))
                        .child(muted(time.clone()).flex_1())
                        .child(
                            h_flex()
                                .flex_1()
                                .gap_2()
                                .text_color(rgb(tone))
                                .child(Icon::new(icon).small())
                                .child(direction.clone()),
                        )
                        .child(div().flex_1().child(profile_label(*kind))),
                );
            }
        }
        v_flex()
            .id("overview")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_3()
            .child(summary)
            .child(
                h_flex()
                    .mt_2()
                    .justify_between()
                    .child(heading("最近传输"))
                    .child(
                        Button::new("to-logs")
                            .small()
                            .ghost()
                            .label("查看日志")
                            .icon(IconName::ArrowRight)
                            .on_click(cx.listener(|app, _, _, cx| app.navigate(Tab::Logs, cx))),
                    ),
            )
            .child(table)
            .into_any_element()
    }
}
