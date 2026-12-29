mod content;

use std::path::Path;

use gpui::{
    AnyElement, ClickEvent, Context, Entity, FontWeight, SharedString, Subscription, Window, div,
    prelude::*, px, rgb,
};
use gpui_component::{
    Disableable, IconName, Sizable,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    scroll::ScrollableElement as _,
    v_flex,
};
use syncclipboard::client::config::AppPaths;
use syncclipboard::client::desktop::profile_label;
use syncclipboard::client::history::{ClientHistoryStore, LocalRecord};
use syncclipboard::client::sync::EngineCommand;
use syncclipboard::core::model::{
    HistoryQueryDto, HistoryRecordUpdateDto, ProfileType, ProfileTypeFilter,
};

use super::super::theme::{card, colors, heading, muted};
use super::GuiApp;
use super::desktop::DesktopSession;

struct HistoryInputs {
    search: Entity<InputState>,
    edit_title: Entity<InputState>,
    edit_tags: Entity<InputState>,
}

pub(super) struct HistoryPage {
    history: Option<ClientHistoryStore>,
    content: content::Content,
    editing: bool,
    edit_starred: bool,
    edit_pinned: bool,
    records: Vec<LocalRecord>,
    filter_page: i32,
    page_has_records: bool,
    filter_search: String,
    filter_types: ProfileTypeFilter,
    filter_starred: bool,
    filter_untagged: bool,
    filter_show_deleted: bool,
    selected: Option<(ProfileType, String)>,
    edit_title: String,
    edit_tags: String,
    confirm_delete: Option<(ProfileType, String)>,
    history_error: Option<String>,
    needs_history_refresh: bool,
    inputs: Option<HistoryInputs>,
    _input_subscriptions: Vec<Subscription>,
}

impl HistoryPage {
    pub(super) fn new() -> Self {
        Self {
            history: None,
            content: content::Content::default(),
            editing: false,
            edit_starred: false,
            edit_pinned: false,
            records: Vec::new(),
            filter_page: 1,
            page_has_records: false,
            filter_search: String::new(),
            filter_types: ProfileTypeFilter::ALL,
            filter_starred: false,
            filter_untagged: false,
            filter_show_deleted: false,
            selected: None,
            edit_title: String::new(),
            edit_tags: String::new(),
            confirm_delete: None,
            history_error: None,
            needs_history_refresh: true,
            inputs: None,
            _input_subscriptions: Vec::new(),
        }
    }

    pub(super) fn request_refresh(&mut self) {
        self.needs_history_refresh = true;
    }

    fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<GuiApp>) {
        if self.inputs.is_some() {
            return;
        }
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("内容、文件名或备注"));
        let edit_title = cx.new(|cx| InputState::new(window, cx).placeholder("可选，方便之后搜索"));
        let edit_tags =
            cx.new(|cx| InputState::new(window, cx).placeholder("用逗号分隔，例如：工作，待办"));

        let search_subscription = cx.subscribe_in(
            &search,
            window,
            |app: &mut GuiApp, input, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value();
                    let changed = app.history.filter_search.as_str() != value.as_ref();
                    app.history.filter_search = value.to_string();
                    if changed {
                        app.history.filter_page = 1;
                    }
                    app.history.needs_history_refresh = true;
                    cx.notify();
                }
            },
        );
        let title_subscription = cx.subscribe_in(
            &edit_title,
            window,
            |app: &mut GuiApp, input, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    app.history.edit_title = input.read(cx).value().to_string();
                    cx.notify();
                }
            },
        );
        let tags_subscription = cx.subscribe_in(
            &edit_tags,
            window,
            |app: &mut GuiApp, input, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    app.history.edit_tags = input.read(cx).value().to_string();
                    cx.notify();
                }
            },
        );

        self._input_subscriptions =
            vec![search_subscription, title_subscription, tags_subscription];
        self.inputs = Some(HistoryInputs {
            search,
            edit_title,
            edit_tags,
        });
    }

    fn refresh_history(&mut self, paths: &AppPaths, desktop: &mut DesktopSession) {
        self.needs_history_refresh = false;
        if self.history.is_none() {
            match ClientHistoryStore::open(&paths.database_path, &paths.history_dir) {
                Ok(store) => self.history = Some(store),
                Err(error) => {
                    desktop.log(format!("无法打开本地历史库：{error:#}"));
                    self.history_error = Some("无法打开本地历史库，请检查数据目录后刷新。".into());
                    return;
                }
            }
        }
        let Some(store) = &self.history else { return };
        let query = HistoryQueryDto {
            only_untagged: self.filter_untagged,
            page: self.filter_page,
            types: self.filter_types,
            search_text: if self.filter_search.trim().is_empty() {
                None
            } else {
                Some(self.filter_search.clone())
            },
            starred: if self.filter_starred {
                Some(true)
            } else {
                None
            },
            search_titles: true,
            sort_by_last_accessed: true,
            ..Default::default()
        };
        match store.list(&query) {
            Ok(mut records) => {
                // 删除标记在分页后过滤，不能依据可见行数禁用翻页。
                self.page_has_records = !records.is_empty();
                if !self.filter_show_deleted {
                    records.retain(|record| !record.is_deleted);
                }
                self.content.refresh(&records);
                self.records = records;
                self.history_error = None;
            }
            Err(error) => {
                let message = format!("无法读取历史记录：{error:#}。请检查数据目录后刷新。");
                desktop.log(&message);
                self.history_error = Some(message);
            }
        }
    }

    fn selected_record(&self) -> Option<LocalRecord> {
        let (profile_type, hash) = self.selected.as_ref()?;
        self.records
            .iter()
            .find(|record| record.profile_type == *profile_type && record.hash == *hash)
            .cloned()
    }

    fn apply_history_update(
        &mut self,
        desktop: &mut DesktopSession,
        profile_type: ProfileType,
        hash: &str,
        update: HistoryRecordUpdateDto,
    ) {
        let Some(store) = &self.history else {
            return;
        };
        match store.mark_dirty(update, profile_type, hash) {
            Ok(Some(record)) => {
                desktop.log(format!(
                    "已更新{}记录：{}（本地版本 {}）",
                    profile_label(record.profile_type),
                    record.hash,
                    record.version
                ));
                self.needs_history_refresh = true;
                if desktop
                    .state
                    .active_server
                    .as_ref()
                    .is_some_and(|remote| remote.history_sync)
                    && desktop.command_unavailable().is_none()
                {
                    desktop.send_command(EngineCommand::SyncHistory);
                }
            }
            Ok(None) => self.history_error = Some("这条历史记录已不存在，请刷新列表。".into()),
            Err(error) => self.history_error = Some(format!("无法更新历史记录：{error:#}")),
        }
    }
}

impl GuiApp {
    pub(super) fn ui_history(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.history.ensure_inputs(window, cx);
        if self.history.needs_history_refresh {
            self.history.refresh_history(&self.paths, &mut self.desktop);
        }
        let stale_selection = self.history.confirm_delete.is_none()
            && self.history.selected.is_some()
            && self.history.selected_record().is_none();
        if stale_selection {
            self.history.selected = None;
            self.history.editing = false;
        }
        if self.history.confirm_delete.is_some() {
            return self.history_confirm_view(cx);
        }
        if self.history.selected.is_some() {
            return self.history_detail_view(window, cx);
        }
        self.history_list_view(window, cx)
    }

    fn open_history_detail(&mut self, id: i64) {
        let Some(record) = self.history.records.iter().find(|r| r.id == id) else {
            return;
        };
        self.history.selected = Some((record.profile_type, record.hash.clone()));
        self.history.editing = false;
        self.history.confirm_delete = None;
        self.history.history_error = None;
    }

    fn history_list_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let auto_upload = self
            .desktop
            .state
            .active_server
            .as_ref()
            .is_some_and(|server| server.auto_upload);
        let filtered = self.history.filter_types.0 != ProfileTypeFilter::ALL.0
            || self.history.filter_untagged
            || self.history.filter_show_deleted;
        let has_reset =
            filtered || self.history.filter_starred || !self.history.filter_search.is_empty();
        let search_input = self
            .history
            .inputs
            .as_ref()
            .expect("history inputs initialized")
            .search
            .clone();

        let refresh = Button::new("history-refresh")
            .label("刷新")
            .icon(IconName::Replace)
            .small()
            .ghost()
            .tooltip("重新读取本地历史")
            .on_click(
                cx.listener(|app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                    app.history.needs_history_refresh = true;
                    cx.notify();
                }),
            );
        let mut search_row = h_flex().w_full().items_center().gap_2().child(
            div().flex_1().min_w_0().max_w(px(520.0)).child(
                Input::new(&search_input)
                    .prefix(IconName::Search)
                    .cleanable(true)
                    .w_full(),
            ),
        );
        if has_reset {
            search_row = search_row.child(
                Button::new("history-reset")
                    .label("重置")
                    .small()
                    .ghost()
                    .on_click(cx.listener(|app: &mut GuiApp, _: &ClickEvent, window, cx| {
                        app.history.filter_types = ProfileTypeFilter::ALL;
                        app.history.filter_untagged = false;
                        app.history.filter_show_deleted = false;
                        app.history.filter_starred = false;
                        app.history.filter_search.clear();
                        app.history.filter_page = 1;
                        app.history.needs_history_refresh = true;
                        let search = app
                            .history
                            .inputs
                            .as_ref()
                            .map(|inputs| inputs.search.clone());
                        if let Some(input) = search {
                            input.update(cx, |state, cx| {
                                state.set_value("", window, cx);
                            });
                        }
                        cx.notify();
                    })),
            );
        }
        search_row = search_row.child(refresh);

        let all_selected = self.history.filter_types.0 == ProfileTypeFilter::ALL.0;
        let mut all_button = Button::new("history-type-all").label("全部").small();
        all_button = if all_selected {
            all_button.primary()
        } else {
            all_button.ghost()
        };
        let mut type_row = h_flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(muted("类型"))
            .child(all_button.on_click(cx.listener(
                |app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                    app.history.filter_types = ProfileTypeFilter::ALL;
                    app.history.filter_page = 1;
                    app.history.needs_history_refresh = true;
                    cx.notify();
                },
            )));
        for kind in [
            ProfileType::Text,
            ProfileType::Image,
            ProfileType::File,
            ProfileType::Group,
        ] {
            let selected = !all_selected && self.history.filter_types.contains(kind);
            let mut chip = Button::new(SharedString::from(format!(
                "history-type-{}",
                kind.as_str().to_lowercase()
            )))
            .label(profile_label(kind))
            .small();
            chip = if selected {
                chip.primary()
            } else {
                chip.ghost()
            };
            type_row = type_row.child(chip.on_click(cx.listener(
                move |app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                    let filter = &mut app.history.filter_types;
                    filter.0 = if all_selected {
                        kind.bit()
                    } else {
                        filter.0 ^ kind.bit()
                    };
                    if filter.0 == 0 {
                        *filter = ProfileTypeFilter::ALL;
                    }
                    app.history.filter_page = 1;
                    app.history.needs_history_refresh = true;
                    cx.notify();
                },
            )));
        }

        let condition_row = h_flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .child(
                Checkbox::new("history-starred")
                    .label("只看收藏")
                    .checked(self.history.filter_starred)
                    .small()
                    .on_click(
                        cx.listener(|app: &mut GuiApp, checked: &bool, _window, cx| {
                            app.history.filter_starred = *checked;
                            app.history.filter_page = 1;
                            app.history.needs_history_refresh = true;
                            cx.notify();
                        }),
                    ),
            )
            .child(
                Checkbox::new("history-untagged")
                    .label("仅无标签")
                    .checked(self.history.filter_untagged)
                    .small()
                    .on_click(
                        cx.listener(|app: &mut GuiApp, checked: &bool, _window, cx| {
                            app.history.filter_untagged = *checked;
                            app.history.filter_page = 1;
                            app.history.needs_history_refresh = true;
                            cx.notify();
                        }),
                    ),
            )
            .child(
                Checkbox::new("history-show-deleted")
                    .label("显示已删除")
                    .checked(self.history.filter_show_deleted)
                    .small()
                    .on_click(
                        cx.listener(|app: &mut GuiApp, checked: &bool, _window, cx| {
                            app.history.filter_show_deleted = *checked;
                            app.history.filter_page = 1;
                            app.history.needs_history_refresh = true;
                            cx.notify();
                        }),
                    ),
            );

        let filter_card = v_flex().gap_2().flex_shrink_0().child(search_row).child(
            h_flex()
                .flex_wrap()
                .gap_3()
                .justify_between()
                .child(type_row)
                .child(condition_row),
        );

        let mut list = v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap_3()
            .child(filter_card);
        if let Some(error) = self.history.history_error.clone() {
            list = list.child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(colors().danger))
                    .bg(rgb(colors().danger_bg))
                    .text_sm()
                    .text_color(rgb(colors().danger))
                    .child(error),
            );
        }

        let records = &self.history.records;
        let dir = self.paths.history_dir.clone();
        let mut scroll = v_flex()
            .id("history-list-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .gap_2()
            .overflow_y_scrollbar();
        if records.is_empty() {
            if self.history.history_error.is_none() {
                scroll = scroll.child(
                    v_flex()
                        .w_full()
                        .py_16()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors().text))
                                .child("本页没有匹配的记录"),
                        )
                        .child(muted("可调整筛选条件，或复制内容后刷新。")),
                );
            }
        } else {
            for (index, record) in records.iter().enumerate() {
                scroll = scroll.child(Self::history_row(
                    &mut self.history.content,
                    index,
                    record,
                    &dir,
                    window,
                    cx,
                ));
            }
        }

        let prev_enabled = self.history.filter_page > 1;
        let mut prev = Button::new("history-prev")
            .label("上一页")
            .small()
            .outline()
            .disabled(!prev_enabled);
        if !prev_enabled {
            prev = prev.tooltip("已是第一页");
        }
        let prev = prev.on_click(
            cx.listener(|app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                if app.history.filter_page > 1 {
                    app.history.filter_page -= 1;
                    app.history.needs_history_refresh = true;
                    cx.notify();
                }
            }),
        );
        let next = Button::new("history-next")
            .label("下一页")
            .disabled(!self.history.page_has_records)
            .small()
            .outline()
            .on_click(
                cx.listener(|app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                    app.history.filter_page = app.history.filter_page.saturating_add(1);
                    app.history.needs_history_refresh = true;
                    cx.notify();
                }),
            );
        let footer = h_flex()
            .w_full()
            .flex_shrink_0()
            .justify_between()
            .items_center()
            .gap_3()
            .pt_2()
            .border_t_1()
            .border_color(rgb(colors().line))
            .child(muted(format!(
                "本页 {} 条 · 最近使用优先",
                self.history.records.len()
            )))
            .when(auto_upload, |bar| bar.child(muted("复制后可能自动上传")))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(prev)
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(colors().muted))
                            .child(format!("第 {} 页", self.history.filter_page)),
                    )
                    .child(next),
            );

        list.child(scroll).child(footer).into_any_element()
    }

    fn history_row(
        content: &mut content::Content,
        index: usize,
        record: &LocalRecord,
        dir: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let record_id = record.id;
        let media = if record.profile_type == ProfileType::Image && !record.is_deleted {
            let thumbnail = content.thumbnail(record, dir, window, cx);
            div()
                .id(("history-thumb", record.id as u64))
                .w(px(64.0))
                .h(px(44.0))
                .flex_shrink_0()
                .cursor_pointer()
                .rounded_md()
                .overflow_hidden()
                .on_click(
                    cx.listener(move |app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                        app.open_history_detail(record_id);
                        cx.notify();
                    }),
                )
                .child(thumbnail)
        } else {
            div()
                .id(("history-type-tile", record.id as u64))
                .w(px(64.0))
                .h(px(30.0))
                .flex_shrink_0()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .bg(rgb(colors().canvas))
                .border_1()
                .border_color(rgb(colors().line))
                .on_click(
                    cx.listener(move |app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                        app.open_history_detail(record_id);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors().muted))
                        .child(profile_label(record.profile_type)),
                )
        };

        let title = record.title.as_deref().filter(|title| !title.is_empty());
        let raw = title.unwrap_or(&record.text).replace(['\n', '\r'], " ");
        let name = if raw.trim().is_empty() {
            profile_label(record.profile_type).to_string()
        } else {
            raw
        };
        let mut meta = Vec::new();
        if record.starred {
            meta.push("已收藏".into());
        }
        if record.pinned {
            meta.push("已置顶".into());
        }
        if let Some(tags) = &record.tags
            && !tags.is_empty()
        {
            meta.push(tags.join("、"));
        }
        if title.is_some() && !record.text.trim().is_empty() {
            meta.push(record.text.replace(['\n', '\r'], " "));
        }
        let summary = v_flex()
            .id(("history-summary", record.id as u64))
            .flex_1()
            .min_w_0()
            .gap_1()
            .cursor_pointer()
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_sm()
                    .text_color(rgb(if record.is_deleted {
                        colors().muted
                    } else {
                        colors().text
                    }))
                    .child(name),
            )
            .when(!meta.is_empty(), |summary| {
                summary.child(
                    div()
                        .w_full()
                        .truncate()
                        .text_xs()
                        .text_color(rgb(colors().muted))
                        .child(meta.join("  ·  ")),
                )
            })
            .on_click(
                cx.listener(move |app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                    app.open_history_detail(record_id);
                    cx.notify();
                }),
            );

        let mut actions = h_flex().flex_shrink_0().items_center().gap_2();
        if record.is_deleted {
            actions = actions
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .bg(rgb(colors().danger_bg))
                        .text_xs()
                        .text_color(rgb(colors().danger))
                        .child("已删除"),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "history-view-deleted-{}",
                        record.id
                    )))
                    .label("查看并恢复")
                    .small()
                    .ghost()
                    .on_click(cx.listener(
                        move |app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                            app.open_history_detail(record_id);
                            cx.notify();
                        },
                    )),
                );
        } else {
            actions = actions.child(content.copy_button(record, false, cx));
            actions = actions.child(
                Button::new(SharedString::from(format!("history-detail-{}", record.id)))
                    .label("详情")
                    .small()
                    .ghost()
                    .on_click(
                        cx.listener(move |app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                            app.open_history_detail(record_id);
                            cx.notify();
                        }),
                    ),
            );
        }

        div()
            .id(("history-row", index))
            .flex_shrink_0()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(rgb(colors().line))
            .hover(|style| {
                style
                    .bg(rgb(colors().hover))
                    .border_color(rgb(colors().input))
            })
            .child(media)
            .child(summary)
            .child(actions)
            .into_any_element()
    }

    fn history_detail_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(record) = self.history.selected_record() else {
            return self.history_list_view(window, cx);
        };
        let editing = self.history.editing;
        let dir = self.paths.history_dir.clone();
        let inputs = self
            .history
            .inputs
            .as_ref()
            .expect("history inputs initialized");
        let title_input = inputs.edit_title.clone();
        let tags_input = inputs.edit_tags.clone();

        let close = Button::new("history-detail-close")
            .label("关闭")
            .small()
            .ghost()
            .on_click(
                cx.listener(|app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                    app.history.selected = None;
                    app.history.editing = false;
                    app.history.history_error = None;
                    cx.notify();
                }),
            );
        let header = h_flex()
            .w_full()
            .flex_shrink_0()
            .justify_between()
            .items_start()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(heading(if editing {
                        "整理记录"
                    } else {
                        profile_label(record.profile_type)
                    }))
                    .child(muted(activity_time(&record))),
            )
            .child(close);

        let mut body = v_flex().w_full().gap_3();
        if editing {
            body = body
                .child(muted("备注名（方便搜索，不修改原内容）"))
                .child(Input::new(&title_input).w_full())
                .child(muted("标签（可选，用逗号分隔）"))
                .child(Input::new(&tags_input).w_full())
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .items_center()
                        .gap_4()
                        .child(
                            Checkbox::new("history-edit-starred")
                                .label("收藏，方便在「只看收藏」里找到")
                                .checked(self.history.edit_starred)
                                .small()
                                .on_click(cx.listener(
                                    |app: &mut GuiApp, checked: &bool, _window, cx| {
                                        app.history.edit_starred = *checked;
                                        cx.notify();
                                    },
                                )),
                        )
                        .child(
                            Checkbox::new("history-edit-pinned")
                                .label("标为置顶（本页仍按最近使用排序）")
                                .checked(self.history.edit_pinned)
                                .small()
                                .on_click(cx.listener(
                                    |app: &mut GuiApp, checked: &bool, _window, cx| {
                                        app.history.edit_pinned = *checked;
                                        cx.notify();
                                    },
                                )),
                        ),
                );
        } else {
            if record.profile_type == ProfileType::Image && !record.is_deleted {
                body = body.child(content::detail_image(&record, &dir, window, cx));
            }
            if !record.text.is_empty() {
                body = body.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_sm()
                        .text_color(rgb(colors().text))
                        .child(record.text.clone()),
                );
            }
            if record.profile_type == ProfileType::Text
                && record.size > record.text.encode_utf16().count() as i64
            {
                body = body.child(muted("这里只显示开头部分。"));
            }
            if let Some(title) = record.title.as_deref().filter(|title| !title.is_empty()) {
                body = body.child(muted(format!("备注：{title}")));
            }
            if let Some(tags) = &record.tags
                && !tags.is_empty()
            {
                body = body.child(muted(format!("标签：{}", tags.join("、"))));
            }
        }
        if let Some(error) = self.history.history_error.clone() {
            body = body.child(
                div()
                    .w_full()
                    .text_sm()
                    .text_color(rgb(colors().danger))
                    .child(error),
            );
        }

        let detail_scroll = v_flex()
            .id("history-detail-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .gap_3()
            .overflow_y_scrollbar()
            .child(body);

        let mut actions = h_flex()
            .w_full()
            .flex_shrink_0()
            .flex_wrap()
            .items_center()
            .gap_2();
        if editing {
            let record_save = record.clone();
            actions = actions
                .child(
                    Button::new("history-edit-save")
                        .label("保存")
                        .primary()
                        .on_click(cx.listener(
                            move |app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                                app.save_history_edit(&record_save, cx);
                            },
                        )),
                )
                .child(
                    Button::new("history-edit-cancel")
                        .label("取消")
                        .ghost()
                        .on_click(
                            cx.listener(|app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                                app.history.editing = false;
                                app.history.history_error = None;
                                cx.notify();
                            }),
                        ),
                );
        } else if record.is_deleted {
            let record_restore = record.clone();
            actions = actions.child(
                Button::new("history-restore")
                    .label("恢复记录")
                    .primary()
                    .on_click(
                        cx.listener(move |app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                            app.restore_history_record(&record_restore, cx);
                        }),
                    ),
            );
        } else {
            actions = actions.child(self.history.content.copy_button(&record, true, cx));
            let record_edit = record.clone();
            actions = actions.child(
                Button::new("history-edit-start")
                    .label("整理")
                    .outline()
                    .tooltip("添加备注、标签、收藏或置顶标记")
                    .on_click(
                        cx.listener(move |app: &mut GuiApp, _: &ClickEvent, window, cx| {
                            app.begin_history_edit(&record_edit, window, cx);
                        }),
                    ),
            );
            let record_delete = record.clone();
            actions = actions.child(
                Button::new("history-delete-start")
                    .label("删除")
                    .danger()
                    .on_click(
                        cx.listener(move |app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                            app.history.confirm_delete =
                                Some((record_delete.profile_type, record_delete.hash.clone()));
                            app.history.selected = None;
                            app.history.editing = false;
                            app.history.history_error = None;
                            cx.notify();
                        }),
                    ),
            );
        }

        let detail_card = card()
            .flex_1()
            .min_h_0()
            .max_w(px(880.0))
            .child(header)
            .child(
                div()
                    .w_full()
                    .h(px(1.0))
                    .flex_shrink_0()
                    .bg(rgb(colors().line)),
            )
            .child(detail_scroll)
            .child(
                div()
                    .w_full()
                    .h(px(1.0))
                    .flex_shrink_0()
                    .bg(rgb(colors().line)),
            )
            .child(actions);

        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .child(detail_card)
            .into_any_element()
    }

    fn history_confirm_view(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let sync_history = self.settings.config().sync.history_sync_on;
        let Some((profile_type, hash)) = self.history.confirm_delete.clone() else {
            return div().into_any_element();
        };
        let message = if sync_history {
            "开启历史同步时，删除会同步给其他设备。可从已删除列表恢复。"
        } else {
            "关闭历史同步时，仅删除本地记录。可从已删除列表恢复。"
        };
        let cancel = Button::new("history-delete-cancel")
            .label("取消")
            .ghost()
            .on_click(
                cx.listener(|app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                    app.history.confirm_delete = None;
                    cx.notify();
                }),
            );
        let confirm = Button::new("history-delete-confirm")
            .label("删除记录")
            .danger()
            .on_click(
                cx.listener(move |app: &mut GuiApp, _: &ClickEvent, _window, cx| {
                    app.history.confirm_delete = None;
                    app.history.history_error = None;
                    let history = &mut app.history;
                    let desktop = &mut app.desktop;
                    history.apply_history_update(
                        desktop,
                        profile_type,
                        &hash,
                        HistoryRecordUpdateDto {
                            is_delete: Some(true),
                            ..Default::default()
                        },
                    );
                    cx.notify();
                }),
            );

        let dialog = card()
            .max_w(px(520.0))
            .child(heading("删除这条历史记录"))
            .child(
                div()
                    .w_full()
                    .whitespace_normal()
                    .text_sm()
                    .text_color(rgb(colors().text))
                    .child(message),
            )
            .child(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(cancel)
                    .child(confirm),
            );
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .child(dialog)
            .into_any_element()
    }

    fn begin_history_edit(
        &mut self,
        record: &LocalRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = record.title.clone().unwrap_or_default();
        let tags = record
            .tags
            .as_ref()
            .map(|tags| tags.join("，"))
            .unwrap_or_default();
        let (title_input, tags_input) = self
            .history
            .inputs
            .as_ref()
            .map(|inputs| (inputs.edit_title.clone(), inputs.edit_tags.clone()))
            .expect("history inputs initialized");
        {
            let history = &mut self.history;
            history.edit_title = title.clone();
            history.edit_tags = tags.clone();
            history.edit_starred = record.starred;
            history.edit_pinned = record.pinned;
            history.editing = true;
            history.history_error = None;
        }
        title_input.update(cx, |state, cx| {
            state.set_value(title, window, cx);
            state.focus(window, cx);
        });
        tags_input.update(cx, |state, cx| state.set_value(tags, window, cx));
        cx.notify();
    }

    fn save_history_edit(&mut self, record: &LocalRecord, cx: &mut Context<Self>) {
        let history = &mut self.history;
        let tags: Vec<String> = history
            .edit_tags
            .split([',', '，'])
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(ToString::to_string)
            .collect();
        let update = HistoryRecordUpdateDto {
            title: (record.title.as_deref().unwrap_or_default() != history.edit_title.as_str())
                .then(|| history.edit_title.clone()),
            tags: (record.tags.as_deref().unwrap_or_default() != tags.as_slice()).then_some(tags),
            starred: (history.edit_starred != record.starred).then_some(history.edit_starred),
            pinned: (history.edit_pinned != record.pinned).then_some(history.edit_pinned),
            ..Default::default()
        };
        history.history_error = None;
        let desktop = &mut self.desktop;
        history.apply_history_update(desktop, record.profile_type, &record.hash, update);
        if history.history_error.is_none() {
            history.selected = None;
            history.editing = false;
        }
        cx.notify();
    }

    fn restore_history_record(&mut self, record: &LocalRecord, cx: &mut Context<Self>) {
        let history = &mut self.history;
        history.history_error = None;
        let desktop = &mut self.desktop;
        history.apply_history_update(
            desktop,
            record.profile_type,
            &record.hash,
            HistoryRecordUpdateDto {
                is_delete: Some(false),
                ..Default::default()
            },
        );
        if history.history_error.is_none() {
            history.selected = None;
            history.editing = false;
        }
        cx.notify();
    }
}

fn activity_time(record: &LocalRecord) -> String {
    record
        .last_accessed
        .utc()
        .with_timezone(&chrono::Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}
