use super::*;
use gpui::{HighlightStyle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, StyledText};

pub(super) struct Selection {
    line: String,
    anchor: usize,
    end: usize,
    dragging: bool,
}
impl GuiApp {
    fn edit_category(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = field(name.clone(), "分类名称", false, window, cx);
        input.update(cx, |s, cx| s.focus(window, cx));
        self.snippets.category_edit = Some((name, input));
        cx.notify();
    }

    fn category_menu(
        &self,
        mut menu: gpui_component::menu::PopupMenu,
        cx: &mut Context<Self>,
    ) -> gpui_component::menu::PopupMenu {
        let p = &self.snippets;
        let (Some(name), Some(library)) = (&p.category, &p.library) else {
            return menu;
        };
        let names = &library.categories;
        let Some(index) = names.iter().position(|n| n == name) else {
            return menu;
        };
        let scope = p.scope.clone();
        let name = name.clone();
        let rename = name.clone();
        let original_scope = scope.clone();
        menu = menu.item(PopupMenuItem::new("重命名").on_click(cx.listener(
            move |app, _, window, cx| {
                if app.snippets.scope == original_scope {
                    app.edit_category(rename.clone(), window, cx);
                }
            },
        )));
        if names.len() > 1 {
            for (label, icon, delta) in [
                ("上移", IconName::ArrowUp, -1isize),
                ("下移", IconName::ArrowDown, 1),
            ] {
                let name = name.clone();
                let scope = scope.clone();
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .icon(icon)
                        .disabled(
                            index
                                .checked_add_signed(delta)
                                .is_none_or(|j| j >= names.len()),
                        )
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if app.snippets.scope != scope {
                                return;
                            }
                            app.change_snippets(
                                |l| {
                                    let Some(i) = l.categories.iter().position(|n| n == &name)
                                    else {
                                        anyhow::bail!("分类已变更");
                                    };
                                    let j = i.saturating_add_signed(delta);
                                    if j < l.categories.len() {
                                        l.categories.swap(i, j);
                                    }
                                    Ok(())
                                },
                                cx,
                            );
                        })),
                );
            }
        }
        menu.separator()
            .item(
                PopupMenuItem::new("移除分类…").on_click(cx.listener(move |_, _, window, cx| {
                    let view = cx.weak_entity();
                    let scope = scope.clone();
                    let name = name.clone();
                    window.open_dialog(cx, move |dialog, _, _| {
                        let view = view.clone();
                        let scope = scope.clone();
                        let name = name.clone();
                        dialog
                            .title("移除分类？")
                            .child(muted(format!(
                                "「{name}」中的文本会移到未分类，不会被删除。"
                            )))
                            .confirm()
                            .button_props(
                                DialogButtonProps::default()
                                    .ok_text("移除分类")
                                    .cancel_text("取消")
                                    .ok_variant(ButtonVariant::Danger),
                            )
                            .w(px(400.))
                            .on_ok(move |_, _, cx| {
                                if let Some(view) = view.upgrade() {
                                    view.update(cx, |app, cx| {
                                        if app.snippets.scope == scope
                                            && app.change_snippets(|l| l.rename(&name, ""), cx)
                                        {
                                            app.snippets.category = Some(String::new());
                                        }
                                    });
                                }
                                true
                            })
                    });
                })),
            )
    }

    fn category_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some((old, input)) = &self.snippets.category_edit else {
            return h_flex()
                .flex_shrink_0()
                .pl_4()
                .pr_2()
                .pt_2()
                .pb_1()
                .child(muted("分类").flex_1())
                .child(
                    Button::new("add-cat")
                        .small()
                        .ghost()
                        .icon(IconName::Plus)
                        .tooltip("新增分类")
                        .on_click(cx.listener(|app, _, window, cx| {
                            app.edit_category(String::new(), window, cx);
                        })),
                )
                .into_any_element();
        };
        let old = old.clone();
        let field = input.clone();
        v_flex()
            .flex_shrink_0()
            .gap_2()
            .p_2()
            .border_b_1()
            .border_color(rgb(colors().line))
            .child(
                muted(if old.is_empty() {
                    "新增分类"
                } else {
                    "重命名分类"
                })
                .px_1(),
            )
            .child(private_input(input, cx))
            .child(
                h_flex()
                    .justify_end()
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
                                if name == old && !name.is_empty() {
                                    app.snippets.category_edit = None;
                                    cx.notify();
                                    return;
                                }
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
            )
            .into_any_element()
    }

    pub(super) fn categories(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = &self.snippets;
        let library = p.library.as_ref().unwrap();
        let names = &library.categories;
        let mut totals = std::collections::HashMap::new();
        let mut deleted = 0;
        for e in library.entries.values() {
            if e.deleted {
                deleted += 1;
            } else {
                *totals.entry(e.category.as_str()).or_insert(0) += 1;
            }
        }
        let mut list = v_flex().gap_1();
        let filters = [
            (None, "全部".to_string(), false),
            (Some(String::new()), "未分类".into(), false),
        ]
        .into_iter()
        .chain(names.iter().map(|n| (Some(n.clone()), n.clone(), false)))
        .chain([(None, "回收站".into(), true)]);
        for (i, (category, label, trash)) in filters.enumerate() {
            let active = p.category == category && p.trash == trash;
            let count = if trash {
                deleted
            } else if let Some(name) = category.as_deref() {
                totals.get(name).copied().unwrap_or(0)
            } else {
                library.entries.len() - deleted
            };
            let show_menu = active
                && p.category_edit.is_none()
                && category.as_ref().is_some_and(|name| !name.is_empty());
            list = list.child(
                h_flex()
                    .id(("filter", i))
                    .flex_shrink_0()
                    .gap_1()
                    .h(px(36.))
                    .cursor_pointer()
                    .pl_2()
                    .pr_2()
                    .rounded_md()
                    .when(active, |d| {
                        d.bg(rgb(colors().tint)).text_color(rgb(colors().accent))
                    })
                    .when(!active, |d| d.hover(|d| d.bg(rgb(colors().hover))))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .when(show_menu, |row| {
                        let view = cx.weak_entity();
                        row.child(
                            Button::new(("category-actions", i))
                                .small()
                                .ghost()
                                .icon(IconName::Ellipsis)
                                .dropdown_menu_with_anchor(
                                    gpui::Corner::TopRight,
                                    move |menu, _, cx| {
                                        let Some(view) = view.upgrade() else {
                                            return menu;
                                        };
                                        view.update(cx, |app, cx| app.category_menu(menu, cx))
                                    },
                                ),
                        )
                    })
                    .child(div().text_xs().child(count.to_string()))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.snippets.category = category.clone();
                        app.snippets.trash = trash;
                        app.snippets.limit = 30;
                        app.snippets.category_edit = None;
                        cx.notify();
                    })),
            );
        }
        v_flex()
            .w(px(164.))
            .flex_shrink_0()
            .h_full()
            .bg(rgb(colors().panel))
            .border_1()
            .border_color(rgb(colors().line))
            .rounded_lg()
            .child(self.category_header(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .id("snippet-categories")
                    .overflow_y_scrollbar()
                    .child(list.px_2().py_1()),
            )
            .into_any_element()
    }

    fn change_entry(&mut self, id: &str, cx: &mut Context<Self>, change: impl FnOnce(&mut Entry)) {
        self.change_snippets(
            |library| {
                let Some(entry) = library.entries.get_mut(id) else {
                    anyhow::bail!("文本已变更，请刷新后重试");
                };
                change(entry);
                Ok(())
            },
            cx,
        );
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
        let mut list = v_flex().gap_3();
        if entries.is_empty() {
            list = list.child(
                v_flex()
                    .items_center()
                    .gap_3()
                    .py_8()
                    .child(
                        Icon::new(if q.is_empty() {
                            IconName::Inbox
                        } else {
                            IconName::Search
                        })
                        .size_6()
                        .text_color(rgb(colors().muted)),
                    )
                    .child(muted(if !q.is_empty() {
                        "没有匹配的文本，试试其他关键词"
                    } else if p.trash {
                        "回收站为空"
                    } else {
                        "这里还没有文本，点击右上角新增"
                    })),
            );
        }
        for (id, e) in entries.iter().take(p.limit) {
            let mut row = h_flex()
                .gap_2()
                .when(e.pinned && !e.deleted, |d| {
                    d.child(
                        Icon::new(IconName::ArrowUp)
                            .size_4()
                            .text_color(rgb(colors().accent)),
                    )
                })
                .child(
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
                row = row.child(
                    muted(e.category.clone())
                        .max_w(px(92.))
                        .truncate()
                        .text_xs()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(colors().canvas)),
                );
            }
            if !e.deleted {
                let key = (*id).clone();
                row = row.child(
                    Button::new(SharedString::from(format!("copy-{id}")))
                        .small()
                        .ghost()
                        .icon(IconName::Copy)
                        .tooltip("复制全部")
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
            let key = (*id).clone();
            if e.deleted {
                row = row.child(
                    Button::new(SharedString::from(format!("restore-{id}")))
                        .small()
                        .ghost()
                        .icon(IconName::Undo2)
                        .label("恢复")
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.change_entry(&key, cx, |entry| entry.deleted = false);
                        })),
                );
            } else {
                let view = cx.weak_entity();
                let scope = p.scope.clone();
                let pinned = e.pinned;
                let item = move |label: &'static str, delete: bool| {
                    let key = key.clone();
                    let view = view.clone();
                    let scope = scope.clone();
                    PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        if let Some(view) = view.upgrade() {
                            view.update(cx, |app, cx| {
                                if app.snippets.scope == scope {
                                    app.change_entry(&key, cx, |entry| {
                                        if delete {
                                            entry.deleted = true;
                                        } else {
                                            entry.pinned = !pinned;
                                        }
                                    });
                                }
                            });
                        }
                    })
                };
                row = row.child(
                    Button::new(SharedString::from(format!("more-{id}")))
                        .small()
                        .ghost()
                        .icon(IconName::Ellipsis)
                        .dropdown_menu_with_anchor(gpui::Corner::TopRight, move |menu, _, _| {
                            menu.item(item(if pinned { "取消置顶" } else { "置顶" }, false))
                                .item(item("移至回收站", true))
                        }),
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
                .child(
                    row.pb_2()
                        .mb_1()
                        .border_b_1()
                        .border_color(rgb(colors().line)),
                );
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
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .id("snippet-list")
            .overflow_y_scrollbar()
            .child(list)
            .into_any_element()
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
