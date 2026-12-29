mod cards;
use super::*;
use anyhow::{Result, ensure};
use gpui::{KeyDownEvent, SharedString, Subscription};
use gpui_component::{
    WindowExt as _,
    button::ButtonVariant,
    dialog::DialogButtonProps,
    input::RopeExt as _,
    menu::{DropdownMenu, PopupMenuItem},
    scroll::ScrollableElement as _,
};
use std::collections::HashSet;
use syncclipboard::client::{
    clipboard::copy_private_text,
    snippets::{self as vault, Command, Entry, Library},
};

#[derive(Default)]
pub(super) struct Page {
    scope: String,
    generation: u64,
    library: Option<Library>,
    category: Option<String>,
    trash: bool,
    query: Option<Entity<InputState>>,
    subscription: Option<Subscription>,
    recovery: Option<Entity<InputState>>,
    generated: Option<String>,
    editor: Option<Editor>,
    category_edit: Option<(String, Entity<InputState>)>,
    expanded: HashSet<String>,
    feedback: String,
    pending: Option<(String, String)>,
    limit: usize,
    selection: Option<cards::Selection>,
}
#[derive(Default)]
pub(super) struct Draft {
    editor: Option<Editor>,
    pending: Option<(String, String)>,
    category_edit: Option<(String, Entity<InputState>)>,
}
struct Editor {
    id: Option<String>,
    original: Entry,
    title: Entity<InputState>,
    category: Entity<InputState>,
    body: Entity<InputState>,
    _body_changes: Subscription,
    missing_body: bool,
}

fn private_input(input: &Entity<InputState>, cx: &mut Context<GuiApp>) -> gpui::Div {
    private_control(input, cx).child(Input::new(input))
}

fn private_control(input: &Entity<InputState>, cx: &mut Context<GuiApp>) -> gpui::Div {
    use gpui::EntityInputHandler;
    use gpui_component::input::{Copy, Cut};
    let entity = input.clone();
    let transfer =
        move |app: &mut GuiApp, cut: bool, window: &mut Window, cx: &mut Context<GuiApp>| {
            cx.stop_propagation();
            let result = entity.update(cx, |state, cx| -> Result<bool> {
                let Some(selection) = state.selected_text_range(false, window, cx) else {
                    return Ok(false);
                };
                if selection.range.is_empty() {
                    return Ok(false);
                }
                let Some(text) =
                    state.text_for_range(selection.range.clone(), &mut None, window, cx)
                else {
                    return Ok(false);
                };
                copy_private_text(&text)?;
                if cut {
                    state.replace_text_in_range(Some(selection.range), "", window, cx);
                }
                Ok(true)
            });
            app.snippets.feedback = match result {
                Ok(true) => "已复制".into(),
                Ok(false) => String::new(),
                Err(e) => format!("复制失败 · {e:#}"),
            };
            cx.notify();
        };
    let copy = transfer.clone();
    div()
        .w_full()
        .capture_action(cx.listener(move |app, _: &Copy, window, cx| copy(app, false, window, cx)))
        .capture_action(
            cx.listener(move |app, _: &Cut, window, cx| transfer(app, true, window, cx)),
        )
}

fn field(
    value: String,
    hint: &'static str,
    multi: bool,
    window: &mut Window,
    cx: &mut Context<GuiApp>,
) -> Entity<InputState> {
    cx.new(|cx| {
        let mut input = InputState::new(window, cx).placeholder(hint);
        if multi {
            input = input.multi_line(true).soft_wrap(true);
        }
        input.set_value(value, window, cx);
        input
    })
}
impl GuiApp {
    pub(super) fn refresh_snippets(&mut self) {
        self.desktop
            .action(DesktopAction::Snippets(Command::Refresh));
    }
    fn load_snippets(&mut self) {
        let status = &self.desktop.state.snippets;
        if self.snippets.scope != status.scope {
            // 切换服务或后台短暂断开时，草稿只在原服务重新连接后恢复。
            let old = &mut self.snippets;
            if old.editor.is_some() || old.pending.is_some() || old.category_edit.is_some() {
                self.snippet_drafts.insert(
                    old.scope.clone(),
                    Draft {
                        editor: old.editor.take(),
                        pending: old.pending.take(),
                        category_edit: old.category_edit.take(),
                    },
                );
            }
            let draft = self
                .snippet_drafts
                .remove(&status.scope)
                .unwrap_or_default();
            self.snippets = Page {
                editor: draft.editor,
                pending: draft.pending,
                category_edit: draft.category_edit,
                scope: status.scope.clone(),
                limit: 30,
                ..Page::default()
            };
        }
        if status.scope.is_empty()
            || (self.snippets.library.is_some() && self.snippets.generation >= status.generation)
        {
            return;
        }
        match vault::read(&self.paths, &status.scope) {
            Ok(Some((generation, library))) => {
                self.snippets.generation = generation;
                if self
                    .snippets
                    .category
                    .as_ref()
                    .is_some_and(|c| !c.is_empty() && !library.categories.contains(c))
                {
                    self.snippets.category = None;
                }
                self.snippets.library = Some(library);
                self.snippets.recovery = None;
                self.snippets.generated = None;
                self.snippets.selection = None;
            }
            Ok(None) => {
                self.snippets.library = None;
            }
            Err(e) => self.snippets.feedback = format!("{e:#}"),
        }
    }
    fn change_snippets(
        &mut self,
        change: impl FnOnce(&mut Library) -> Result<()>,
        cx: &mut Context<Self>,
    ) -> bool {
        let p = &mut self.snippets;
        cx.notify();
        match vault::edit(&self.paths, &p.scope, p.generation, change) {
            Ok((generation, library)) => {
                p.generation = generation;
                p.library = Some(library);
                p.feedback.clear();
                p.selection = None;
                self.refresh_snippets();
                true
            }
            Err(e) => {
                p.feedback = format!("{e:#}");
                self.refresh_snippets();
                false
            }
        }
    }
    fn copy_snippet(&mut self, value: &str, cx: &mut Context<Self>) {
        self.snippets.feedback = match copy_private_text(value) {
            Ok(()) => "已复制".into(),
            Err(e) => format!("复制失败 · {e:#}"),
        };
        cx.notify();
    }
    pub(super) fn start_import(&mut self, title: String, body: String, cx: &mut Context<Self>) {
        self.load_snippets();
        if self.snippets.scope.is_empty() {
            self.history.history_error = Some("请先在文本库中配置同步服务".into());
            return;
        }
        if self.snippets.editor.is_some() || self.snippets.pending.is_some() {
            self.history.history_error = Some("请先完成文本库中未保存的编辑".into());
            return;
        }
        self.snippets.pending = Some((title, body));
        self.navigate(Tab::Snippets, cx);
    }
    fn edit_snippet(
        &mut self,
        id: Option<String>,
        original: Entry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let body = field(original.body.clone(), "粘贴或输入正文", true, window, cx);
        let title = field(original.title.clone(), "添加标题", false, window, cx);
        let category = field(
            original.category.clone(),
            "选择或输入分类",
            false,
            window,
            cx,
        );
        body.update(cx, |input, cx| input.focus(window, cx));
        let body_changes = cx.subscribe(&body, |app, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(editor) = &mut app.snippets.editor
                && editor.body == input
            {
                editor.missing_body = false;
                cx.notify();
            }
        });
        self.snippets.editor = Some(Editor {
            _body_changes: body_changes,
            missing_body: false,
            id,
            original,
            title,
            category,
            body,
        });
        self.snippets.feedback.clear();
        cx.notify();
    }
    fn save_snippet(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.snippets.editor else {
            return;
        };
        let mut entry = editor.original.clone();
        entry.title = editor.title.read(cx).value().trim().into();
        entry.category = editor.category.read(cx).value().trim().into();
        entry.body = editor.body.read(cx).value().to_string();
        if entry.body.trim().is_empty() {
            editor.missing_body = true;
            cx.notify();
            return;
        }
        let mut id = editor.id.clone();
        let category = entry.category.clone();
        let conflict = id.as_ref().is_some_and(|id| {
            self.snippets
                .library
                .as_ref()
                .and_then(|l| l.entries.get(id))
                != Some(&editor.original)
        });
        if conflict {
            entry.title = format!("冲突副本 · {}", entry.title);
            id = None;
        }
        if self.change_snippets(|l| l.save(id.as_deref(), entry), cx) {
            self.snippets.editor = None;
            self.snippets.query = None;
            self.snippets.subscription = None;
            self.snippets.trash = false;
            if self.snippets.category.is_some() {
                self.snippets.category = Some(category);
            }
            if conflict {
                self.snippets.feedback = "原文已更新，本次编辑已另存为冲突副本".into();
            }
        }
    }
    fn cancel_snippet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = &self.snippets.editor else {
            return;
        };
        if e.title.read(cx).text() == e.original.title.as_str()
            && e.category.read(cx).text() == e.original.category.as_str()
            && e.body.read(cx).text() == e.original.body.as_str()
        {
            self.snippets.editor = None;
            self.snippets.feedback.clear();
            cx.notify();
            return;
        }
        let body = e.body.entity_id();
        let view = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let view = view.clone();
            dialog
                .title("放弃未保存的修改？")
                .child(muted("放弃后，本次编辑的内容将无法恢复。"))
                .confirm()
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("放弃修改")
                        .cancel_text("继续编辑")
                        .ok_variant(ButtonVariant::Danger),
                )
                .w(px(400.))
                .on_ok(move |_, _, cx| {
                    if let Some(view) = view.upgrade() {
                        view.update(cx, |app, cx| {
                            let p = &mut app.snippets;
                            if p.editor
                                .as_ref()
                                .is_some_and(|e| e.body.entity_id() == body)
                            {
                                p.editor = None;
                                p.feedback.clear();
                                cx.notify();
                            }
                        });
                    }
                    true
                })
        });
    }

    fn snippet_editor(&self, cx: &mut Context<Self>) -> AnyElement {
        let e = self.snippets.editor.as_ref().unwrap();
        let c = colors();
        let mut category = Input::new(&e.category).bg(rgb(c.alternate));
        if !self
            .snippets
            .library
            .as_ref()
            .unwrap()
            .categories
            .is_empty()
        {
            let view = cx.weak_entity();
            category = category.suffix(
                Button::new("choose-category")
                    .small()
                    .ghost()
                    .icon(IconName::ChevronDown)
                    .dropdown_menu_with_anchor(gpui::Corner::TopRight, move |menu, _, cx| {
                        let Some(app) = view.upgrade() else {
                            return menu;
                        };
                        let p = &app.read(cx).snippets;
                        let (Some(library), Some(editor)) = (&p.library, &p.editor) else {
                            return menu;
                        };
                        let current = editor.category.read(cx).value();
                        let mut menu = menu.min_w(px(180.)).scrollable(true);
                        for name in
                            std::iter::once("").chain(library.categories.iter().map(String::as_str))
                        {
                            let input = editor.category.clone();
                            let value = name.to_owned();
                            menu = menu.item(
                                PopupMenuItem::new(if name.is_empty() {
                                    "未分类".to_owned()
                                } else {
                                    value.clone()
                                })
                                .checked(current.trim() == name)
                                .on_click(move |_, window, cx| {
                                    input
                                        .update(cx, |s, cx| s.set_value(value.clone(), window, cx));
                                }),
                            );
                        }
                        menu
                    }),
            );
        }
        let text = e.body.read(cx).text();
        let stats = format!("{} 行  ·  {} 字节", text.lines_len(), text.len());
        let label = |name| div().font_weight(FontWeight::SEMIBOLD).child(name);
        let optional = |name| h_flex().gap_2().child(label(name)).child(muted("选填"));
        v_flex()
            .id("snippet-edit")
            .flex_1()
            .min_h_0()
            .rounded_xl()
            .border_1()
            .border_color(rgb(c.line))
            .bg(rgb(c.panel))
            .overflow_hidden()
            .on_key_down(cx.listener(|app, event: &KeyDownEvent, _, cx| {
                if event.keystroke.modifiers.control && event.keystroke.key == "s" {
                    app.save_snippet(cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_4()
                    .p_4()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .child(optional("标题"))
                            .child(
                                private_control(&e.title, cx)
                                    .child(Input::new(&e.title).bg(rgb(c.alternate))),
                            ),
                    )
                    .child(
                        v_flex()
                            .w(gpui::relative(0.36))
                            .gap_2()
                            .child(optional("分类"))
                            .child(private_control(&e.category, cx).child(category)),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .mx_4()
                    .border_t_1()
                    .border_color(rgb(c.line))
                    .pt_3()
                    .child(label("正文"))
                    .child(
                        private_control(&e.body, cx).flex_1().min_h_0().child(
                            Input::new(&e.body)
                                .appearance(false)
                                .h_full()
                                .px_0()
                                .py_2()
                                .text_size(px(15.))
                                .line_height(px(24.)),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(rgb(c.line))
                    .bg(rgb(c.alternate))
                    .px_4()
                    .py_3()
                    .gap_2()
                    .child(muted(stats).flex_1())
                    .when(e.missing_body, |row| {
                        row.child(muted("请输入正文").text_color(rgb(c.danger)))
                    })
                    .child(
                        Button::new("cancel-text").ghost().label("取消").on_click(
                            cx.listener(|app, _, window, cx| app.cancel_snippet(window, cx)),
                        ),
                    )
                    .child(
                        Button::new("save-text")
                            .primary()
                            .label("保存")
                            .child(div().text_xs().opacity(0.85).child("Ctrl+S"))
                            .on_click(cx.listener(|app, _, _, cx| app.save_snippet(cx))),
                    ),
            )
            .into_any_element()
    }
    fn authorization(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = &mut self.snippets;
        let input = p.recovery.get_or_insert_with(|| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("输入另一台设备创建的恢复码")
            })
        });
        let mut panel = v_flex()
            .gap_3()
            .max_w(px(580.))
            .p_4()
            .rounded_lg()
            .bg(rgb(colors().panel))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("启用加密文本库"),
            )
            .child(muted(
                "仅在首次授权时需要恢复码。此后当前 Windows 用户可直接查看和复制原文。",
            ));
        if let Some(code) = p.generated.clone() {
            panel = panel
                .child(muted(
                    "请将恢复码保存在安全位置。换机或重装时需要它，服务端无法找回。",
                ))
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(code.clone()))
                        .child(
                            Button::new("copy-code")
                                .outline()
                                .label("复制恢复码")
                                .on_click(
                                    cx.listener(move |app, _, _, cx| app.copy_snippet(&code, cx)),
                                ),
                        ),
                )
                .child(
                    Button::new("back-code")
                        .ghost()
                        .label("使用已有恢复码")
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.snippets.generated = None;
                            cx.notify();
                        })),
                );
        } else {
            panel = panel.child(private_input(input, cx)).child(
                Button::new("generate-code")
                    .outline()
                    .label("首次使用，创建新库")
                    .on_click(cx.listener(|app, _, _, cx| {
                        match vault::recovery_code() {
                            Ok(code) => app.snippets.generated = Some(code),
                            Err(e) => app.snippets.feedback = e.to_string(),
                        };
                        cx.notify();
                    })),
            );
        }
        let create = p.generated.is_some();
        panel
            .child(
                Button::new("authorize")
                    .primary()
                    .label(if create {
                        "我已保存恢复码，创建文本库"
                    } else {
                        "授权此设备"
                    })
                    .disabled(p.scope.is_empty())
                    .on_click(cx.listener(move |app, _, _, cx| {
                        let p = &mut app.snippets;
                        let code = p.generated.clone().unwrap_or_else(|| {
                            p.recovery.as_ref().unwrap().read(cx).value().to_string()
                        });
                        match Command::authorize(p.scope.clone(), &code, create) {
                            Ok(cmd) => {
                                p.feedback.clear();
                                app.desktop.action(DesktopAction::Snippets(cmd));
                            }
                            Err(e) => p.feedback = format!("授权失败 · {e}"),
                        }
                        cx.notify();
                    })),
            )
            .into_any_element()
    }
    pub(super) fn ui_snippets(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.load_snippets();
        let s = &self.desktop.state.snippets;
        let message = if self.snippets.generation > s.generation && s.message == "已同步" {
            "已保存在本机，等待同步".into()
        } else {
            s.message.clone()
        };
        let conflicts = self.snippets.library.as_ref().map_or(0, |l| {
            l.entries
                .values()
                .filter(|e| !e.deleted && e.title.starts_with("冲突副本 · "))
                .count()
        });
        let c = colors();
        let editing = self.snippets.library.is_some()
            && (self.snippets.editor.is_some() || self.snippets.pending.is_some());
        let synced = message == "已同步";
        let sync_hint = self
            .desktop
            .state
            .active_server
            .as_ref()
            .filter(|_| self.desktop.state.running)
            .map_or_else(|| "立即同步文本库".to_owned(), |r| r.address.clone());
        let mut page = v_flex().size_full().gap_3().child(
            h_flex()
                .flex_shrink_0()
                .gap_2()
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .flex_shrink_0()
                        .id("back-to-library")
                        .when(editing, |d| {
                            d.text_color(rgb(c.muted))
                                .cursor_pointer()
                                .hover(|s| s.text_color(rgb(c.accent)))
                                .on_click(
                                    cx.listener(|app, _, window, cx| {
                                        app.cancel_snippet(window, cx)
                                    }),
                                )
                        })
                        .child("文本库"),
                )
                .when(editing, |bar| {
                    let existing = self
                        .snippets
                        .editor
                        .as_ref()
                        .is_some_and(|e| e.id.is_some());
                    bar.child(
                        Icon::new(IconName::ChevronRight)
                            .size_4()
                            .text_color(rgb(c.muted)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(if existing {
                                "编辑文本"
                            } else {
                                "新增文本"
                            }),
                    )
                })
                .child(div().flex_1())
                .when(self.snippets.feedback == "已复制", |bar| {
                    bar.child(muted("已复制").text_color(rgb(c.accent)).mr_2())
                })
                .when(synced, |bar| {
                    bar.child(
                        Icon::new(IconName::CircleCheck)
                            .size_4()
                            .text_color(rgb(c.success)),
                    )
                })
                .child(
                    muted(message.clone())
                        .min_w_0()
                        .truncate()
                        .id("sync-message")
                        .tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(message.clone()).build(window, cx)
                        }),
                )
                .child(
                    Button::new("sync-text")
                        .small()
                        .ghost()
                        .label("立即同步")
                        .tooltip(sync_hint)
                        .on_click(cx.listener(|app, _, _, _| app.refresh_snippets())),
                ),
        );
        if conflicts > 0 {
            page = page.child(
                muted(format!("{conflicts} 条冲突副本，请搜索核对")).text_color(rgb(c.warning)),
            );
        }
        if !matches!(self.snippets.feedback.as_str(), "" | "已复制") {
            page = page.child(muted(self.snippets.feedback.clone()).text_color(rgb(c.accent)));
        }
        if self.snippets.library.is_none() {
            return page
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .id("authorization")
                        .overflow_y_scrollbar()
                        .child(
                            v_flex()
                                .items_center()
                                .child(self.authorization(window, cx)),
                        ),
                )
                .into_any_element();
        }
        if let Some((title, body)) = self.snippets.pending.take() {
            self.edit_snippet(
                None,
                Entry {
                    title,
                    body,
                    ..Default::default()
                },
                window,
                cx,
            );
        }
        if self.snippets.editor.is_some() {
            return page.child(self.snippet_editor(cx)).into_any_element();
        }
        if self.snippets.query.is_none() {
            let input = field(String::new(), "搜索标题、分类或正文", false, window, cx);
            self.snippets.subscription =
                Some(cx.subscribe(&input, |app, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        app.snippets.limit = 30;
                        cx.notify();
                    }
                }));
            self.snippets.query = Some(input);
        }
        let query = self.snippets.query.as_ref().unwrap();
        page = page.child(
            h_flex()
                .gap_2()
                .child(
                    div().flex_1().child(
                        private_control(query, cx).child(
                            Input::new(query)
                                .bg(rgb(c.panel))
                                .prefix(
                                    Icon::new(IconName::Search)
                                        .size_4()
                                        .text_color(rgb(c.muted)),
                                )
                                .cleanable(true),
                        ),
                    ),
                )
                .child(
                    Button::new("add-text")
                        .primary()
                        .icon(IconName::Plus)
                        .label("新增文本")
                        .on_click(cx.listener(|app, _, window, cx| {
                            let category = app.snippets.category.clone().unwrap_or_default();
                            app.edit_snippet(
                                None,
                                Entry {
                                    category,
                                    ..Default::default()
                                },
                                window,
                                cx,
                            );
                        })),
                ),
        );
        page.child(
            h_flex()
                .items_start()
                .gap_3()
                .flex_1()
                .min_h_0()
                .child(self.categories(cx))
                .child(self.snippet_cards(cx)),
        )
        .into_any_element()
    }
}
