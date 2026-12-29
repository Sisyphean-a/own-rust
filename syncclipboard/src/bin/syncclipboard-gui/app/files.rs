mod editor;

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, Context, ElementId, FontWeight, SharedString, Window, div, prelude::*, px,
    relative, rgb, rgba,
};
use gpui_component::{
    ActiveTheme, Disableable, Icon, IconName, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    menu::{DropdownMenu, PopupMenuItem},
    v_flex,
};
use syncclipboard::client::{
    desktop::DesktopAction,
    file_sync::{Action, Conflict, Offer, Status, Task, TaskPhase},
};
use syncclipboard::core::file_sync::Head;

use super::super::theme::{card, colors, heading, muted};
use super::GuiApp;
use editor::{Editor, Tick};

fn pick() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("选择要同步的文件夹")
        .pick_folder()
}

fn display(path: &Path) -> String {
    let name = path.to_string_lossy();
    name.strip_prefix(r"\\?\").unwrap_or(&name).to_string()
}

fn size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.)
    } else {
        format!("{:.1} MiB", bytes as f64 / 1048576.)
    }
}

fn elem_id(name: String) -> ElementId {
    ElementId::Name(SharedString::from(name))
}

fn scope_summary(id: impl Into<ElementId>, paths: &[String]) -> AnyElement {
    let mut row = h_flex().flex_wrap().gap_1p5();
    for path in paths {
        let folder = path.ends_with('/');
        let color = if folder {
            colors().accent
        } else {
            colors().text
        };
        let bg = if folder {
            colors().tint
        } else {
            colors().hover
        };
        row = row.child(
            div()
                .px_2()
                .py_1()
                .rounded(px(5.))
                .bg(rgb(bg))
                .text_color(rgb(color))
                .text_xs()
                .child(path.clone()),
        );
    }
    div()
        .id(id)
        .w_full()
        .max_h(px(110.))
        .overflow_y_scroll()
        .child(row)
        .into_any_element()
}

fn card_title(
    id: impl Into<ElementId>,
    name: &str,
    detail: String,
    stats: Option<String>,
) -> impl IntoElement {
    let full_title = format!("{name}\n{detail}");
    h_flex()
        .id(id)
        .tooltip(move |window, cx| {
            gpui_component::tooltip::Tooltip::new(full_title.clone()).build(window, cx)
        })
        .flex_1()
        .min_w(px(200.))
        .items_center()
        .gap_3()
        .child(
            h_flex()
                .justify_center()
                .flex_shrink_0()
                .size(px(34.))
                .rounded_lg()
                .bg(rgb(colors().tint))
                .text_color(rgb(colors().accent))
                .child(Icon::new(IconName::Folder).size_5()),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    h_flex()
                        .gap_3()
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::MEDIUM)
                                .truncate()
                                .child(name.to_owned()),
                        )
                        .when_some(stats, |row, stats| row.child(muted(stats).flex_shrink_0())),
                )
                .child(muted(detail).w_full().truncate()),
        )
}

#[derive(Default)]
pub(super) struct Page {
    editor: Option<Editor>,
    leave: Option<String>,
    error: String,
    dismissed: Vec<Conflict>,
    selected: Option<Conflict>,
    restore: Option<(Head, i64)>,
    scope: String,
    files_open: std::collections::BTreeSet<String>,
}

fn send(desktop: &mut super::desktop::DesktopSession, action: Action) {
    desktop.action(DesktopAction::Files(
        desktop.state.files.scope.clone(),
        action,
    ));
}

impl Page {
    fn offer(&self, ix: usize, o: &Offer, cx: &mut Context<GuiApp>) -> AnyElement {
        let mut actions = h_flex().flex_wrap().items_center().gap_2();
        if let Some(root) = &o.suggested {
            let offer = o.clone();
            let root = root.clone();
            actions = actions.child(
                Button::new(("offer-join", ix))
                    .outline()
                    .label("加入同步")
                    .icon(IconName::Check)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.files.editor = Some(Editor::join(&offer, root.clone(), true));
                        cx.notify();
                    })),
            );
        }
        let offer = o.clone();
        actions = actions.child(
            Button::new(("offer-choose", ix))
                .outline()
                .label(if o.suggested.is_none() {
                    "选择本机目录…"
                } else {
                    "更换目录…"
                })
                .on_click(cx.listener(move |app, _, _, cx| {
                    if let Some(root) = pick() {
                        app.files.editor = Some(Editor::join(&offer, root, false));
                        cx.notify();
                    }
                })),
        );
        if let Some(root) = &o.suggested {
            let offer = o.clone();
            let root = root.clone();
            actions = actions.child(
                Button::new(("offer-custom", ix))
                    .ghost()
                    .label("调整范围")
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.files.editor = Some(Editor::custom(&offer, root.clone()));
                        cx.notify();
                    })),
            );
        }
        let suggested = o.suggested.as_ref().map(|root| {
            h_flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(colors().accent))
                        .font_weight(FontWeight::MEDIUM)
                        .child("已匹配本机目录"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(colors().text))
                        .child(display(root)),
                )
        });
        card()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .child(card_title(
                        ("offer-title", ix),
                        &o.name,
                        format!(
                            "来自 {} · {} 个同步项 · 远端 {} 个文件",
                            o.device,
                            o.include.len(),
                            o.count
                        ),
                        None,
                    ))
                    .child(actions),
            )
            .child(scope_summary(("offer-scope", ix), &o.include))
            .children(suggested)
            .into_any_element()
    }

    fn task(&self, ix: usize, t: &Task, s: &Status, cx: &mut Context<GuiApp>) -> AnyElement {
        let detail = s
            .totals
            .get(&t.name)
            .map(|(count, bytes)| format!("{count} 个文件 · {}", size(*bytes)));
        let open = self.files_open.contains(&t.name);
        let root_display = display(&t.root);
        let root_for_open = root_display.clone();
        let name = t.name.clone();
        let app = cx.weak_entity();
        let more = Button::new(("files-more", ix))
            .ghost()
            .icon(IconName::Ellipsis)
            .dropdown_menu_with_anchor(gpui::Corner::TopRight, move |menu, _, _| {
                let Some(view) = app.upgrade() else {
                    return menu;
                };
                let open_view = view.clone();
                let root_for_open = root_for_open.clone();
                let name = name.clone();
                menu.item(
                    PopupMenuItem::new("打开目录")
                        .icon(IconName::FolderOpen)
                        .on_click(move |_, _, cx| {
                            open_view.update(cx, |app, cx| {
                                let command = if cfg!(windows) {
                                    "explorer"
                                } else if cfg!(target_os = "macos") {
                                    "open"
                                } else {
                                    "xdg-open"
                                };
                                if let Err(e) = std::process::Command::new(command)
                                    .arg(&root_for_open)
                                    .spawn()
                                {
                                    app.files.error = format!("无法打开目录：{e}");
                                }
                                cx.notify();
                            });
                        }),
                )
                .separator()
                .item(PopupMenuItem::new("停止同步…").on_click(move |_, _, cx| {
                    view.update(cx, |app, cx| {
                        app.files.leave = Some(name.clone());
                        cx.notify();
                    });
                }))
            });
        let actions = h_flex()
            .flex_shrink_0()
            .gap_2()
            .child(
                Button::new(("files-history-toggle", ix))
                    .ghost()
                    .icon(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .label("文件与版本")
                    .on_click(cx.listener({
                        let name = t.name.clone();
                        let open = !open;
                        move |app, _, _, cx| {
                            if open {
                                app.files.files_open.insert(name.clone());
                            } else {
                                app.files.files_open.remove(&name);
                            }
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new(("files-manage", ix))
                    .outline()
                    .label("管理文件")
                    .on_click(cx.listener({
                        let task = t.clone();
                        move |app, _, _, cx| {
                            app.files.editor = Some(Editor::edit(&task));
                            cx.notify();
                        }
                    })),
            )
            .child(more);
        let (label, color) = match s.phases.get(&t.name) {
            Some(TaskPhase::Syncing) => ("同步中…", colors().accent),
            Some(TaskPhase::Pending) => ("确认改动中", colors().warning),
            Some(TaskPhase::Conflict) => ("有冲突", colors().warning),
            Some(TaskPhase::Failed) => ("同步失败", colors().danger),
            Some(TaskPhase::Synced) => ("已同步", colors().accent),
            None => ("等待同步", colors().muted),
        };
        let mut root = card().child(
            h_flex()
                .gap_3()
                .child(card_title(
                    ("task-title", ix),
                    &t.name,
                    root_display,
                    detail,
                ))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_sm()
                        .text_color(rgb(color))
                        .child(label),
                )
                .child(actions),
        );
        if self.leave.as_ref() == Some(&t.name) {
            let name = t.name.clone();
            root = root.child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .rounded_md()
                    .p_2()
                    .bg(rgb(colors().warning_bg))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .text_sm()
                            .text_color(rgb(colors().warning))
                            .child("只停止本机同步，保留本机文件和服务器历史。"),
                    )
                    .child(
                        Button::new(("files-leave-cancel", ix))
                            .outline()
                            .label("取消")
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.files.leave = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("files-leave-confirm", ix))
                            .danger()
                            .label("确认停止")
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.files.leave = None;
                                app.files_send(Action::Leave(name.clone()));
                                cx.notify();
                            })),
                    ),
            );
        }
        let conflicts: Vec<(usize, &Conflict)> = s
            .conflicts
            .iter()
            .enumerate()
            .filter(|(_, c)| c.task == t.name)
            .collect();
        if !conflicts.is_empty() {
            root = root.child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .text_color(rgb(colors().warning))
                            .child(Icon::new(IconName::TriangleAlert).small())
                            .child(div().text_sm().child(format!("{} 项冲突", conflicts.len()))),
                    )
                    .children(conflicts.into_iter().map(|(ci, c)| {
                        let conflict = c.clone();
                        Button::new(("files-conflict", ci))
                            .outline()
                            .small()
                            .label(format!("选择冲突版本 · {}", c.path))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.files.selected = Some(conflict.clone());
                                cx.notify();
                            }))
                    })),
            );
        }

        if open {
            root = root.child(scope_summary(("task-scope", ix), &t.include));
            root = root.child(muted(format!(
                "{} 个文件版本 · {} 条历史",
                s.files.iter().filter(|h| h.task == t.name).count(),
                s.history.iter().filter(|h| h.task == t.name).count()
            )));
            let mut versions = v_flex()
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(rgb(colors().line))
                .bg(rgb(colors().alternate))
                .overflow_hidden();
            let mut any = false;
            for (hi, h) in s.files.iter().enumerate().filter(|(_, h)| h.task == t.name) {
                any = true;
                let task_name = t.name.clone();
                let path = h.path.clone();
                versions = versions.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .border_b_1()
                        .border_color(rgb(colors().line))
                        .child(
                            Button::new(("files-history", hi))
                                .xsmall()
                                .outline()
                                .label("历史")
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.files_send(Action::History(
                                        task_name.clone(),
                                        path.clone(),
                                    ));
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(rgb(colors().text))
                                .truncate()
                                .child(format!(
                                    "{} · v{} {}",
                                    h.path,
                                    h.version,
                                    if h.hash.is_none() { "已删除" } else { "" }
                                )),
                        ),
                );
                for (oi, old) in s
                    .history
                    .iter()
                    .enumerate()
                    .filter(|(_, old)| old.task == t.name && old.path == h.path)
                {
                    let date = chrono::DateTime::from_timestamp(old.time, 0)
                        .map(|d| {
                            d.with_timezone(&chrono::Local)
                                .format("%Y-%m-%d %H:%M:%S")
                                .to_string()
                        })
                        .unwrap_or_default();
                    let head = old.clone();
                    let restore_to = h.version;
                    let deleted = if old.hash.is_none() { "删除" } else { "" };
                    versions = versions.child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_2()
                            .pl(px(32.))
                            .pr_3()
                            .py_2()
                            .border_b_1()
                            .border_color(rgb(colors().line))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(rgb(colors().muted))
                                    .truncate()
                                    .child(format!(
                                        "v{} · {} · {} {}",
                                        old.version, date, old.device, deleted
                                    )),
                            )
                            .when(old.version < h.version, |d| {
                                d.child(
                                    Button::new(("files-restore", oi))
                                        .xsmall()
                                        .outline()
                                        .label("恢复…")
                                        .on_click(cx.listener(move |app, _, _, cx| {
                                            app.files.restore = Some((head.clone(), restore_to));
                                            cx.notify();
                                        })),
                                )
                            }),
                    );
                }
            }
            if !any {
                versions = versions.child(muted("暂无文件历史版本").p_3());
            }
            root = root.child(versions);
        }
        root.into_any_element()
    }

    fn list(&self, s: &Status, remote: Option<&str>, cx: &mut Context<GuiApp>) -> AnyElement {
        let scope_empty = s.scope.is_empty();
        let toolbar = h_flex()
            .items_center()
            .gap_2()
            .child(heading("文件同步").flex_shrink_0())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when_some(remote, |d, address| {
                        d.child(muted(address.to_owned()).truncate())
                    }),
            )
            .when(!s.message.is_empty(), |d| {
                d.child(muted(s.message.clone()).min_w_0().truncate())
            })
            .child(
                Button::new("files-refresh")
                    .ghost()
                    .tooltip("刷新同步状态")
                    .icon(IconName::Replace)
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.files_send(Action::Refresh);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("files-add")
                    .primary()
                    .label("添加同步")
                    .icon(IconName::Plus)
                    .disabled(scope_empty)
                    .when(scope_empty, |b| b.tooltip("请先连接支持文件同步的远端"))
                    .on_click(cx.listener(|app, _, _, cx| {
                        if let Some(root) = pick() {
                            app.files.editor = Some(Editor::create(root));
                            cx.notify();
                        }
                    })),
            );
        let mut root = v_flex()
            .id("files-list")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .gap_3()
            .pb_3();
        for e in [&s.action_error, &self.error] {
            if !e.is_empty() {
                root = root.child(
                    div()
                        .text_sm()
                        .text_color(rgb(colors().danger))
                        .child(e.clone()),
                );
            }
        }
        let layout = v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(toolbar.flex_shrink_0());
        if scope_empty {
            if s.message.is_empty() && s.action_error.is_empty() {
                root = root.child(muted("未连接同步服务，请先在同步概览中启动同步。"));
            }
            return layout.child(root).into_any_element();
        }
        for (ix, t) in s.tasks.iter().enumerate() {
            root = root.child(self.task(ix, t, s, cx));
        }
        if !s.available.is_empty() {
            root = root.child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(heading("其他设备的同步"))
                    .child(muted(format!("{} 项", s.available.len()))),
            );
            root = root.child(muted("加入后，修改和删除会双向同步。首次冲突会先询问。"));
            for (ix, o) in s.available.iter().enumerate() {
                root = root.child(self.offer(ix, o, cx));
            }
        } else if s.tasks.is_empty() {
            root = root.child(
                v_flex()
                    .items_center()
                    .py_8()
                    .gap_2()
                    .child(heading("还没有同步任务"))
                    .child(muted(
                        "点击“添加同步”选择本机文件夹，其他设备可加入同一任务。",
                    )),
            );
        }
        layout.child(root).into_any_element()
    }

    fn ui(&self, s: &Status, remote: Option<&str>, cx: &mut Context<GuiApp>) -> AnyElement {
        if let Some(editor) = &self.editor {
            editor.render(s, cx)
        } else {
            self.list(s, remote, cx)
        }
    }

    pub(super) fn preview_pending(&self) -> bool {
        self.editor
            .as_ref()
            .is_some_and(|editor| editor.preview_pending())
    }
}

fn modal_shell(id: &'static str, width: f32, content: gpui::Div) -> AnyElement {
    div()
        .id(id)
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .bottom_0()
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(colors().overlay))
        .p_5()
        .child(content.max_w(px(width)).flex_shrink_0())
        .into_any_element()
}

fn restore_modal(h: Head, version: i64, cx: &mut Context<GuiApp>) -> AnyElement {
    let dialog = card()
        .p_5()
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    h_flex()
                        .justify_center()
                        .size(px(32.))
                        .rounded_lg()
                        .bg(rgb(colors().tint))
                        .text_color(rgb(colors().accent))
                        .child(Icon::new(IconName::Undo2).size_4()),
                )
                .child(heading("确认恢复")),
        )
        .child(
            div()
                .text_sm()
                .text_color(rgb(colors().text))
                .child(format!(
                    "将 {} 恢复到 v{}，作为新版本同步到其他设备？",
                    h.path, h.version
                )),
        )
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .pt_2()
                .child(
                    Button::new("restore-cancel")
                        .outline()
                        .label("取消")
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.files.restore = None;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("restore-confirm")
                        .primary()
                        .label("恢复")
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.files.restore = None;
                            app.files_send(Action::Restore(h.clone(), version));
                            cx.notify();
                        })),
                ),
        );
    modal_shell("files-restore-modal", 460., dialog)
}

fn conflict_modal(c: Conflict, cx: &mut Context<GuiApp>) -> AnyElement {
    let local_deleted = c.local.is_none();
    let remote_deleted = c.remote.is_none();
    let mut preview = v_flex()
        .id("conflict-preview")
        .flex_1()
        .min_h_0()
        .max_h(px(340.))
        .overflow_scroll()
        .gap_1()
        .p_3()
        .rounded_lg()
        .border_1()
        .border_color(rgb(colors().line))
        .bg(rgb(colors().canvas));
    let mono = cx.theme().mono_font_family.clone();
    let mut has_lines = false;
    for line in c.preview.lines() {
        has_lines = true;
        let color = match line.chars().next() {
            Some('+') => colors().success,
            Some('-') => colors().danger,
            _ => colors().text,
        };
        preview = preview.child(
            div()
                .font_family(mono.clone())
                .text_xs()
                .text_color(rgb(color))
                .child(line.to_owned()),
        );
    }
    if !has_lines {
        preview = preview.child(muted("没有可显示的文本差异"));
    }
    let keep_local = c.clone();
    let take_remote = c.clone();
    let later = c.clone();
    let dialog = card()
        .p_5()
        .max_h(relative(0.9))
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    h_flex()
                        .justify_center()
                        .size(px(32.))
                        .rounded_lg()
                        .bg(rgb(colors().warning_bg))
                        .text_color(rgb(colors().warning))
                        .child(Icon::new(IconName::TriangleAlert).size_4()),
                )
                .child(heading("文件冲突 · 请选择保留版本")),
        )
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(colors().text))
                .child(format!("{} / {}", c.task, c.path)),
        )
        .child(
            h_flex()
                .flex_wrap()
                .gap_3()
                .text_sm()
                .child(div().text_color(rgb(colors().danger)).child(format!(
                    "− 本机{}",
                    if local_deleted { "（删除）" } else { "" }
                )))
                .child(div().text_color(rgb(colors().accent)).child(format!(
                    "+ 服务器 v{}{}",
                    c.version,
                    if remote_deleted { "（删除）" } else { "" }
                ))),
        )
        .child(preview)
        .child(
            h_flex()
                .justify_end()
                .flex_wrap()
                .gap_2()
                .pt_2()
                .child(
                    Button::new("conflict-later")
                        .ghost()
                        .label("稍后处理")
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.files.dismissed.push(later.clone());
                            app.files.selected = None;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("conflict-local")
                        .outline()
                        .label("保留本机")
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.files.dismissed.push(keep_local.clone());
                            app.files.selected = None;
                            app.files_send(Action::Choose(keep_local.clone(), true));
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("conflict-remote")
                        .primary()
                        .label("采用服务器")
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.files.dismissed.push(take_remote.clone());
                            app.files.selected = None;
                            app.files_send(Action::Choose(take_remote.clone(), false));
                            cx.notify();
                        })),
                ),
        );
    modal_shell("files-conflict-modal", 640., dialog)
}

impl GuiApp {
    pub(super) fn files_send(&mut self, action: Action) {
        send(&mut self.desktop, action);
    }

    pub(super) fn ui_files(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let scope = self.desktop.state.files.scope.clone();
        if self.files.scope != scope {
            self.files = Page {
                scope,
                ..Default::default()
            };
        }
        let mut action = None;
        let mut close = false;
        if let Some(editor) = self.files.editor.as_mut() {
            editor.ensure_inputs(window, cx);
            match editor.tick(&self.desktop.state.files) {
                Tick::Close => close = true,
                Tick::Action(a) => action = Some(a),
                Tick::Render => {}
            }
        }
        if close {
            self.files.editor = None;
        }
        if let Some(action) = action {
            self.files_send(action);
        }
        let s = &self.desktop.state.files;
        let state = &self.desktop.state;
        let remote = state
            .active_server
            .as_ref()
            .filter(|_| state.running)
            .map(|server| server.address.as_str());
        let page = self.files.ui(s, remote, cx);
        v_flex()
            .id("files-page")
            .flex_1()
            .min_h_0()
            .w_full()
            .child(page)
            .into_any_element()
    }

    pub(super) fn files_popup(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let scope = self.desktop.state.files.scope.clone();
        if self.files.scope != scope {
            self.files = Page {
                scope,
                ..Default::default()
            };
        }
        if let Some((h, version)) = self.files.restore.clone() {
            return Some(restore_modal(h, version, cx));
        }
        let s = &self.desktop.state.files;
        self.files.dismissed.retain(|c| s.conflicts.contains(c));
        let selected = self
            .files
            .selected
            .clone()
            .filter(|c| s.conflicts.contains(c))
            .or_else(|| {
                s.conflicts
                    .iter()
                    .find(|c| !self.files.dismissed.contains(c))
                    .cloned()
            });
        let Some(c) = selected else {
            self.files.selected = None;
            return None;
        };
        self.files.selected = Some(c.clone());
        Some(conflict_modal(c, cx))
    }
}
