use super::*;
use gpui::{HighlightStyle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, StyledText};

pub(super) struct Selection {
    line: String,
    anchor: usize,
    end: usize,
    dragging: bool,
}
impl GuiApp {
    pub(super) fn categories(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = &self.snippets;
        let names = &p.library.as_ref().unwrap().categories;
        let mut list = v_flex()
            .w(px(160.))
            .flex_shrink_0()
            .h_full()
            .gap_1()
            .id("snippet-categories")
            .overflow_y_scrollbar();
        let filters = [
            (None, "全部".to_string(), false),
            (Some(String::new()), "未分类".into(), false),
        ]
        .into_iter()
        .chain(names.iter().map(|n| (Some(n.clone()), n.clone(), false)))
        .chain([(None, "回收站".into(), true)]);
        for (i, (category, label, trash)) in filters.enumerate() {
            let active = p.category == category && p.trash == trash;
            list = list.child(
                div()
                    .id(("filter", i))
                    .cursor_pointer()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .truncate()
                    .when(active, |d| {
                        d.bg(rgb(colors().tint)).text_color(rgb(colors().accent))
                    })
                    .hover(|d| d.bg(rgb(colors().hover)))
                    .child(label)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.snippets.category = category.clone();
                        app.snippets.trash = trash;
                        app.snippets.limit = 30;
                        app.snippets.category_edit = None;
                        cx.notify();
                    })),
            );
        }
        if let Some((old, input)) = &p.category_edit {
            let old = old.clone();
            let field = input.clone();
            list = list.child(private_input(input, cx)).child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("cancel-name")
                            .small()
                            .ghost()
                            .label("取消")
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.snippets.category_edit = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("save-name")
                            .small()
                            .primary()
                            .label("保存")
                            .on_click(cx.listener(move |app, _, _, cx| {
                                let name = field.read(cx).value().trim().to_string();
                                if app.change_snippets(
                                    |l| {
                                        ensure!(!name.is_empty(), "请输入分类名称");
                                        if old.is_empty() {
                                            ensure!(!l.categories.contains(&name), "分类已存在");
                                            l.add_category(&name);
                                        } else {
                                            l.rename(&old, &name)?;
                                        }
                                        Ok(())
                                    },
                                    cx,
                                ) {
                                    app.snippets.category_edit = None;
                                    app.snippets.category = Some(name);
                                    app.snippets.trash = false;
                                }
                            })),
                    ),
            );
        } else {
            for (id, label, old) in [
                ("add-cat", "＋ 新增分类", String::new()),
                (
                    "rename-cat",
                    "重命名",
                    p.category.clone().unwrap_or_default(),
                ),
            ] {
                if id == "rename-cat" && old.is_empty() {
                    continue;
                }
                list = list.child(Button::new(id).small().outline().label(label).on_click(
                    cx.listener(move |app, _, window, cx| {
                        let input = field(old.clone(), "分类名称", false, window, cx);
                        input.update(cx, |s, cx| s.focus(window, cx));
                        app.snippets.category_edit = Some((old.clone(), input));
                        cx.notify();
                    }),
                ));
            }
            if let Some(name) = p.category.clone().filter(|n| !n.is_empty()) {
                let mut row = h_flex().gap_1();
                for (id, label, delta) in [("up-cat", "↑", -1isize), ("down-cat", "↓", 1)] {
                    let name = name.clone();
                    row = row.child(Button::new(id).small().ghost().label(label).on_click(
                        cx.listener(move |app, _, _, cx| {
                            app.change_snippets(
                                |l| {
                                    if let Some(i) = l.categories.iter().position(|n| n == &name) {
                                        let j = i.saturating_add_signed(delta);
                                        if j < l.categories.len() {
                                            l.categories.swap(i, j);
                                        }
                                    }
                                    Ok(())
                                },
                                cx,
                            );
                        }),
                    ));
                }
                list = list.child(
                    row.child(
                        Button::new("del-cat")
                            .small()
                            .ghost()
                            .label("移除分类")
                            .tooltip("保留文本，移到未分类")
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if app.change_snippets(|l| l.rename(&name, ""), cx) {
                                    app.snippets.category = Some(String::new());
                                }
                            })),
                    ),
                );
            }
        }
        list.into_any_element()
    }
    pub(super) fn snippet_cards(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = &self.snippets;
        let q = p
            .query
            .as_ref()
            .unwrap()
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let mut entries: Vec<_> = p
            .library
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .filter(|(_, e)| {
                e.deleted == p.trash
                    && p.category.as_ref().is_none_or(|n| n == &e.category)
                    && (q.is_empty()
                        || [&e.title, &e.category, &e.body]
                            .iter()
                            .any(|v| v.to_lowercase().contains(&q)))
            })
            .collect();
        entries.sort_by_key(|(_, e)| std::cmp::Reverse((e.pinned, e.modified)));
        let mut list = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap_2()
            .id("snippet-list")
            .overflow_y_scrollbar();
        if entries.is_empty() {
            list = list.child(
                muted(if !q.is_empty() {
                    "没有匹配的文本"
                } else if p.trash {
                    "回收站为空"
                } else {
                    "暂无文本，点击右上角新增"
                })
                .p_4(),
            );
        }
        for (id, e) in entries.iter().take(p.limit) {
            let mut row = h_flex().gap_1().child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if e.title.is_empty() {
                        "无标题".into()
                    } else {
                        e.title.clone()
                    }),
            );
            if !e.category.is_empty() {
                row = row.child(muted(e.category.clone()).max_w(px(112.)).truncate());
            }
            if !e.deleted {
                let key = (*id).clone();
                row = row.child(
                    Button::new(SharedString::from(format!("copy-{id}")))
                        .small()
                        .outline()
                        .label("复制全部")
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if let Some(e) = app
                                .snippets
                                .library
                                .as_ref()
                                .and_then(|l| l.entries.get(&key))
                            {
                                app.copy_snippet(&e.body.clone(), cx);
                            }
                        })),
                );
                let key = (*id).clone();
                row = row.child(
                    Button::new(SharedString::from(format!("edit-{id}")))
                        .small()
                        .ghost()
                        .label("编辑")
                        .on_click(cx.listener(move |app, _, window, cx| {
                            if let Some(e) = app
                                .snippets
                                .library
                                .as_ref()
                                .and_then(|l| l.entries.get(&key))
                            {
                                app.edit_snippet(Some(key.clone()), e.clone(), window, cx);
                            }
                        })),
                );
            }
            for (action, label) in [
                ("pin", if e.pinned { "取消置顶" } else { "置顶" }),
                ("delete", if e.deleted { "恢复" } else { "删除" }),
            ] {
                if e.deleted && action == "pin" {
                    continue;
                }
                let key = (*id).clone();
                row = row.child(
                    Button::new(SharedString::from(format!("{action}-{id}")))
                        .small()
                        .ghost()
                        .label(label)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.change_snippets(
                                |l| {
                                    if let Some(e) = l.entries.get_mut(&key) {
                                        if action == "pin" {
                                            e.pinned = !e.pinned;
                                        } else {
                                            e.deleted = !e.deleted;
                                        }
                                    }
                                    Ok(())
                                },
                                cx,
                            );
                        })),
                );
            }
            let mut card = v_flex()
                .p_3()
                .gap_1()
                .bg(rgb(colors().panel))
                .border_1()
                .border_color(rgb(colors().line))
                .rounded_lg()
                .flex_shrink_0()
                .child(row);
            let expanded = p.expanded.contains(*id);
            for (i, line) in e.body.lines().enumerate() {
                if i == 6 && !expanded {
                    break;
                }
                card = card.child(self.snippet_line(format!("{id}-{i}"), line, cx));
            }
            if e.body.lines().nth(6).is_some() {
                let key = (*id).clone();
                card = card.child(
                    Button::new(SharedString::from(format!("expand-{id}")))
                        .small()
                        .ghost()
                        .label(if expanded { "收起" } else { "展开全文" })
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if !app.snippets.expanded.remove(&key) {
                                app.snippets.expanded.insert(key.clone());
                            }
                            cx.notify();
                        })),
                );
            }
            list = list.child(card);
        }
        if entries.len() > p.limit {
            list = list.child(
                Button::new("more-text")
                    .outline()
                    .label("显示更多")
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.snippets.limit += 30;
                        cx.notify();
                    })),
            );
        }
        list.into_any_element()
    }
    fn snippet_line(&self, key: String, line: &str, cx: &mut Context<Self>) -> AnyElement {
        if line.trim().is_empty() {
            return div().h(px(16.)).into_any_element();
        }
        let selection = self
            .snippets
            .selection
            .as_ref()
            .filter(|s| s.line == key && s.anchor != s.end);
        let mut text = StyledText::new(line.to_owned());
        if let Some(s) = selection {
            text = text.with_highlights([(
                s.anchor.min(s.end)..s.anchor.max(s.end),
                HighlightStyle {
                    background_color: Some(rgb(colors().tint).into()),
                    ..Default::default()
                },
            )]);
        }
        let down = text.layout().clone();
        let drag = down.clone();
        let id = key.clone();
        let moving = key.clone();
        let value = line.to_owned();
        div()
            .id(SharedString::from(key.clone()))
            .w_full()
            .min_w_0()
            .px_1()
            .rounded_sm()
            .cursor_pointer()
            .hover(|d| d.bg(rgb(colors().hover)))
            .child(text)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, event: &MouseDownEvent, _, cx| {
                    let at = down
                        .index_for_position(event.position)
                        .unwrap_or_else(|i| i);
                    app.snippets.selection = Some(Selection {
                        line: id.clone(),
                        anchor: at,
                        end: at,
                        dragging: true,
                    });
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(move |app, event: &MouseMoveEvent, _, cx| {
                if let Some(s) = &mut app.snippets.selection
                    && s.dragging
                    && s.line == moving
                    && event.pressed_button == Some(MouseButton::Left)
                {
                    s.end = drag
                        .index_for_position(event.position)
                        .unwrap_or_else(|i| i);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |app, _: &MouseUpEvent, _, cx| {
                    if let Some(s) = &mut app.snippets.selection
                        && s.line == key
                        && s.dragging
                    {
                        s.dragging = false;
                        if s.anchor == s.end {
                            app.copy_snippet(&value, cx);
                        } else if let Some(part) =
                            value.get(s.anchor.min(s.end)..s.anchor.max(s.end))
                        {
                            app.copy_snippet(part, cx);
                        }
                    }
                }),
            )
            .into_any_element()
    }
}
