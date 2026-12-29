mod cards;
use super::*;
use anyhow::{Result, ensure};
use gpui::{KeyDownEvent, SharedString, Subscription};
use gpui_component::scroll::ScrollableElement as _;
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
}
fn private_input(input: &Entity<InputState>, cx: &mut Context<GuiApp>) -> impl IntoElement + use<> {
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
        .child(Input::new(input))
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
            input = input.multi_line(true).rows(12).soft_wrap(true);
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
        let title = field(original.title.clone(), "标题（可选）", false, window, cx);
        let category = field(
            original.category.clone(),
            "分类（可选，可直接创建）",
            false,
            window,
            cx,
        );
        body.update(cx, |input, cx| input.focus(window, cx));
        self.snippets.editor = Some(Editor {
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
        let Some(editor) = &self.snippets.editor else {
            return;
        };
        let mut entry = editor.original.clone();
        entry.title = editor.title.read(cx).value().trim().into();
        entry.category = editor.category.read(cx).value().trim().into();
        entry.body = editor.body.read(cx).value().to_string();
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
    fn snippet_editor(&self, cx: &mut Context<Self>) -> AnyElement {
        let e = self.snippets.editor.as_ref().unwrap();
        let mut choices = h_flex().flex_wrap().gap_1();
        for (i, name) in self
            .snippets
            .library
            .as_ref()
            .unwrap()
            .categories
            .iter()
            .enumerate()
        {
            let input = e.category.clone();
            let name = name.clone();
            choices = choices.child(
                Button::new(("choose", i))
                    .small()
                    .ghost()
                    .label(name.clone())
                    .on_click(cx.listener(move |_, _, window, cx| {
                        input.update(cx, |s, cx| s.set_value(name.clone(), window, cx));
                    })),
            );
        }
        v_flex()
            .id("snippet-edit")
            .gap_3()
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .on_key_down(cx.listener(|app, event: &KeyDownEvent, _, cx| {
                if event.keystroke.modifiers.control && event.keystroke.key == "s" {
                    app.save_snippet(cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(
                        if e.id.is_some() {
                            "编辑文本"
                        } else {
                            "新增文本"
                        },
                    ))
                    .child(
                        Button::new("cancel-text")
                            .ghost()
                            .label("取消")
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.snippets.editor = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("save-text")
                            .primary()
                            .label("保存  Ctrl+S")
                            .on_click(cx.listener(|app, _, _, cx| app.save_snippet(cx))),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(private_input(&e.title, cx)))
                    .child(div().flex_1().child(private_input(&e.category, cx))),
            )
            .child(choices)
            .child(private_input(&e.body, cx))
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
        let message = if conflicts > 0 {
            format!("{message} · {conflicts} 条冲突副本，请搜索核对")
        } else {
            message
        };
        let mut page = v_flex().size_full().gap_3().child(
            h_flex()
                .gap_2()
                .child(muted(message).flex_1().min_w_0())
                .child(
                    div()
                        .text_color(rgb(colors().accent))
                        .child(self.snippets.feedback.clone()),
                )
                .child(
                    Button::new("sync-text")
                        .small()
                        .outline()
                        .label("立即同步")
                        .on_click(cx.listener(|app, _, _, _| app.refresh_snippets())),
                ),
        );
        if self.snippets.library.is_none() {
            return page
                .child(self.authorization(window, cx))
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
        page = page.child(
            h_flex()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .child(private_input(self.snippets.query.as_ref().unwrap(), cx)),
                )
                .child(
                    Button::new("add-text")
                        .primary()
                        .label("＋ 新增文本")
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
