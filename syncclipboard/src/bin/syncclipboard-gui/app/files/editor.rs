use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::mpsc,
};

use gpui::{
    AnyElement, Context, Entity, FontWeight, SharedString, Subscription, Window, div, prelude::*,
    px, rgb,
};
use gpui_component::{
    Disableable, Icon, IconName, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    spinner::Spinner,
    v_flex,
};
use syncclipboard::client::file_sync::{
    Action, Offer, SelectionInfo, Status, Task, browse, sensitive,
};

use super::super::GuiApp;
use super::{display, elem_id, pick, scope_summary, size};
use crate::theme::{card, colors, muted};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Create,
    Join,
    Edit,
}

#[derive(Default)]
struct Tree {
    children: BTreeMap<String, Vec<String>>,
    expanded: BTreeSet<String>,
    selected: BTreeSet<String>,
    filter: String,
    only_selected: bool,
}

impl Tree {
    fn contains(&self, path: &str) -> bool {
        self.selected.contains(path)
            || path
                .match_indices('/')
                .any(|(i, _)| self.selected.contains(&path[..=i]))
    }

    fn partial(&self, path: &str) -> bool {
        path.ends_with('/')
            && self
                .selected
                .range(path.to_owned()..)
                .next()
                .is_some_and(|s| s.starts_with(path))
    }

    fn toggle(&mut self, path: &str, on: bool) {
        // 取消被整目录覆盖的子项时，只拆开通往该子项的祖先，保留兄弟目录的递归语义。
        if !on {
            for (i, _) in path.match_indices('/') {
                let prefix = &path[..=i];
                if prefix != path && self.selected.remove(prefix) {
                    self.selected.extend(self.children[prefix].iter().cloned());
                }
            }
        }
        self.selected
            .retain(|s| s != path && !(path.ends_with('/') && s.starts_with(path)));
        if on {
            self.selected.insert(path.into());
        }
    }
}

pub(super) enum Tick {
    Close,
    Action(Action),
    Render,
}

pub(super) struct Editor {
    mode: Mode,
    task: Task,
    tree: Tree,
    info: Option<SelectionInfo>,
    result: Option<mpsc::Receiver<anyhow::Result<SelectionInfo>>>,
    warning_accepted: bool,
    error: String,
    submitted: bool,
    source: Option<Offer>,
    quick: bool,
    customize: bool,
    name_input: Option<Entity<InputState>>,
    filter_input: Option<Entity<InputState>>,
    subscriptions: Vec<Subscription>,
}

impl Editor {
    pub(super) fn create(root: PathBuf) -> Self {
        let name = root
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        Self::new(
            Mode::Create,
            Task {
                name,
                root,
                include: vec![],
            },
        )
    }

    pub(super) fn join(o: &Offer, root: PathBuf, quick: bool) -> Self {
        let mut editor = Self::new(
            Mode::Join,
            Task {
                name: o.name.clone(),
                root,
                include: o.include.clone(),
            },
        );
        editor.source = Some(o.clone());
        editor.quick = quick;
        editor
    }

    pub(super) fn custom(o: &Offer, root: PathBuf) -> Self {
        let mut editor = Self::join(o, root, false);
        editor.customize = true;
        editor.load("");
        editor
    }

    pub(super) fn edit(t: &Task) -> Self {
        Self::new(Mode::Edit, t.clone())
    }

    fn new(mode: Mode, task: Task) -> Self {
        let mut edit = Self {
            mode,
            task,
            tree: Tree::default(),
            info: None,
            result: None,
            error: String::new(),
            warning_accepted: false,
            submitted: false,
            source: None,
            quick: false,
            customize: mode != Mode::Join,
            name_input: None,
            filter_input: None,
            subscriptions: Vec::new(),
        };
        edit.reload();
        edit
    }

    fn load(&mut self, prefix: &str) -> bool {
        match browse(&self.task.root, prefix) {
            Ok(mut names) => {
                // 远端独有或暂时被删除的项目仍须可见、可取消。
                for item in &self.tree.selected {
                    if let Some(rest) = item.strip_prefix(prefix)
                        && !rest.is_empty()
                    {
                        let len = rest.find('/').map_or(rest.len(), |i| i + 1);
                        let child = format!("{prefix}{}", &rest[..len]);
                        if !names.contains(&child) {
                            names.push(child);
                        }
                    }
                }
                self.tree.children.insert(prefix.into(), names);
                true
            }
            Err(e) => {
                self.error = format!("无法读取文件夹：{e:#}");
                false
            }
        }
    }

    fn reload(&mut self) {
        self.tree = Tree {
            selected: self.task.include.iter().cloned().collect(),
            ..Default::default()
        };
        self.info = None;
        self.result = None;
        self.error.clear();
        if !self.task.root.as_os_str().is_empty() && (!self.customize || self.load("")) {
            self.preview();
        }
    }

    fn preview(&mut self) {
        self.info = None;
        self.error.clear();
        self.warning_accepted = false;
        self.task.include = self.tree.selected.iter().cloned().collect();
        let task = self.task.clone();
        let (tx, rx) = mpsc::channel();
        self.result = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(task.selection_info());
        });
    }

    fn poll(&mut self) {
        if let Some(rx) = &self.result {
            match rx.try_recv() {
                Ok(result) => {
                    self.result = None;
                    match result {
                        Ok(info) => self.info = Some(info),
                        Err(e) => self.error = format!("{e:#}"),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.result = None;
                    self.error = "无法完成文件统计".into();
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    pub(super) fn source_changed(&self, s: &Status) -> bool {
        self.source.as_ref().is_some_and(|source| {
            !s.available
                .iter()
                .any(|o| o.name == source.name && o.include == source.include)
        })
    }

    pub(super) fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<GuiApp>) {
        if self.mode == Mode::Create && self.name_input.is_none() {
            let initial = self.task.name.clone();
            let input = cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder("任务名称");
                if !initial.is_empty() {
                    state.set_value(initial, window, cx);
                }
                state
            });
            let subscription = cx.subscribe_in(
                &input,
                window,
                |app, emitter, event: &InputEvent, _window, cx| {
                    if matches!(event, InputEvent::Change) {
                        let value = emitter.read(cx).value().to_string();
                        if let Some(editor) = app.files.editor.as_mut() {
                            editor.task.name = value;
                        }
                        cx.notify();
                    }
                },
            );
            self.subscriptions.push(subscription);
            self.name_input = Some(input);
        }
        if self.customize && self.filter_input.is_none() {
            let initial = self.tree.filter.clone();
            let input = cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder("筛选顶层文件或目录");
                if !initial.is_empty() {
                    state.set_value(initial, window, cx);
                }
                state
            });
            let subscription = cx.subscribe_in(
                &input,
                window,
                |app, emitter, event: &InputEvent, _window, cx| {
                    if matches!(event, InputEvent::Change) {
                        let value = emitter.read(cx).value().to_string();
                        if let Some(editor) = app.files.editor.as_mut() {
                            editor.tree.filter = value;
                        }
                        cx.notify();
                    }
                },
            );
            self.subscriptions.push(subscription);
            self.filter_input = Some(input);
        }
    }

    fn sync_filter_input(&self, window: &mut Window, cx: &mut Context<GuiApp>) {
        if let Some(input) = &self.filter_input {
            let expected = SharedString::from(self.tree.filter.clone());
            if input.read(cx).value() != expected {
                let value = self.tree.filter.clone();
                input.update(cx, |state, cx| state.set_value(value, window, cx));
            }
        }
    }

    pub(super) fn preview_pending(&self) -> bool {
        self.result.is_some()
    }

    pub(super) fn tick(&mut self, s: &Status) -> Tick {
        if self.submitted {
            if s.tasks
                .iter()
                .any(|t| t.name == self.task.name && t.include == self.task.include)
            {
                return Tick::Close;
            }
            if !s.action_error.is_empty() {
                self.submitted = false;
            } else {
                return Tick::Render;
            }
        }
        self.poll();
        if self.source_changed(s) {
            return Tick::Render;
        }
        if self.quick {
            if self.result.is_some() {
                return Tick::Render;
            }
            self.quick = false;
            if self
                .info
                .as_ref()
                .is_some_and(|info| info.sensitive.is_empty())
                && self.error.is_empty()
                && !self.task.include.is_empty()
            {
                self.submitted = true;
                return Tick::Action(Action::Join(self.task.clone()));
            }
        }
        Tick::Render
    }

    fn close_on_click(
        cx: &mut Context<GuiApp>,
    ) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static {
        cx.listener(|app, _, _, cx| {
            app.files.editor = None;
            cx.notify();
        })
    }

    pub(super) fn render(&self, s: &Status, cx: &mut Context<GuiApp>) -> AnyElement {
        if self.submitted && s.action_error.is_empty() {
            return v_flex()
                .id("files-editor-saving")
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .gap_3()
                .child(Spinner::new())
                .child(
                    div()
                        .text_color(rgb(colors().text))
                        .child("正在保存并检查两端文件…"),
                )
                .child(
                    Button::new("editor-back-saving")
                        .outline()
                        .label("返回任务列表")
                        .on_click(Self::close_on_click(cx)),
                )
                .into_any_element();
        }
        if self.source_changed(s) {
            return v_flex()
                .id("files-editor-mismatch")
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .gap_3()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .text_color(rgb(colors().warning))
                        .child(Icon::new(IconName::TriangleAlert).size_5())
                        .child("其他设备的同步范围已变化，请返回查看最新内容。"),
                )
                .child(
                    Button::new("editor-back-mismatch")
                        .outline()
                        .label("返回任务列表")
                        .on_click(Self::close_on_click(cx)),
                )
                .into_any_element();
        }
        if self.quick && self.result.is_some() {
            return v_flex()
                .id("files-editor-checking")
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center()
                .gap_3()
                .child(Spinner::new())
                .child(
                    div()
                        .text_color(rgb(colors().text))
                        .child("正在检查本机文件…"),
                )
                .child(
                    Button::new("editor-cancel-checking")
                        .outline()
                        .label("取消")
                        .on_click(Self::close_on_click(cx)),
                )
                .into_any_element();
        }
        self.render_form(s, cx)
    }

    fn render_form(&self, s: &Status, cx: &mut Context<GuiApp>) -> AnyElement {
        let title = match self.mode {
            Mode::Create => "添加同步",
            Mode::Join => "加入同步",
            Mode::Edit => self.task.name.as_str(),
        };
        let mut body = v_flex()
            .id("files-editor")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .gap_3();

        let header = h_flex()
            .flex_shrink_0()
            .gap_2()
            .child(
                Button::new("editor-back")
                    .ghost()
                    .icon(IconName::ArrowLeft)
                    .tooltip("返回同步任务")
                    .on_click(Self::close_on_click(cx)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_base()
                            .truncate()
                            .child(title.to_owned()),
                    )
                    .when(self.mode == Mode::Edit, |d| {
                        d.child(muted(display(&self.task.root)).truncate())
                    }),
            );
        if self.mode != Mode::Edit {
            let name_field = if self.mode == Mode::Create {
                if let Some(input) = &self.name_input {
                    div()
                        .flex_1()
                        .min_w(px(180.))
                        .max_w(px(360.))
                        .child(Input::new(input))
                } else {
                    div().flex_1().child(muted("任务名称"))
                }
            } else {
                let mut info = v_flex().flex_1().min_w_0().gap_1().child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors().text))
                        .child(self.task.name.clone()),
                );
                if let Some(source) = &self.source {
                    info = info.child(muted(format!(
                        "来自 {} · 远端 {} 个文件",
                        source.device, source.count
                    )));
                }
                info
            };
            let root_text = if self.task.root.as_os_str().is_empty() {
                muted("请选择本机文件夹")
            } else {
                div()
                    .text_sm()
                    .text_color(rgb(colors().text))
                    .child(display(&self.task.root))
            };
            let browse = Button::new("editor-browse")
                .outline()
                .small()
                .label("浏览…")
                .icon(IconName::FolderOpen)
                .on_click(cx.listener(|app, _, window, cx| {
                    if let Some(root) = pick()
                        && let Some(editor) = app.files.editor.as_mut()
                    {
                        editor.task.root = root;
                        editor.reload();
                        editor.sync_filter_input(window, cx);
                        cx.notify();
                    }
                }));
            let mut card_body = card()
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .child(muted("任务名称").flex_shrink_0().w(px(64.)))
                        .child(name_field),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .child(muted("本机目录").flex_shrink_0().w(px(64.)))
                        .child(root_text.flex_1().min_w(px(140.)))
                        .child(browse),
                );
            if self.mode == Mode::Join && !self.customize {
                card_body = card_body
                    .child(div().w_full().h(px(1.)).bg(rgb(colors().line)))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(colors().text))
                            .child("沿用其他设备的同步范围"),
                    );
                card_body = card_body.child(scope_summary("editor-scope", &self.task.include));
                card_body = card_body.child(
                    Button::new("editor-customize")
                        .outline()
                        .small()
                        .label("调整本机范围…")
                        .on_click(cx.listener(|app, _, _, cx| {
                            if let Some(editor) = app.files.editor.as_mut() {
                                editor.customize = true;
                                editor.load("");
                            }
                            cx.notify();
                        })),
                );
            }
            body = body.child(card_body.flex_shrink_0());
        }

        if self.customize {
            body = body.child(self.selection(cx));
        } else if self.result.is_some() {
            body = body.child(Spinner::new().small());
        } else if let Some(info) = &self.info {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(rgb(colors().muted))
                    .child(format!(
                        "本机已有 {} 个文件 · {}，缺少的文件将自动下载。",
                        info.count,
                        size(info.bytes)
                    )),
            );
        }

        let sensitive = self.info.as_ref().is_some_and(|i| !i.sensitive.is_empty());
        if sensitive && let Some(info) = &self.info {
            let warning = if info.sensitive.len() == 1 {
                format!("{} 可能含有敏感信息", info.sensitive[0])
            } else {
                format!(
                    "{} 等 {} 项可能含有敏感信息",
                    info.sensitive[0],
                    info.sensitive.len()
                )
            };
            body = body.child(
                h_flex()
                    .flex_wrap()
                    .flex_shrink_0()
                    .w_full()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(rgb(colors().warning_bg))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w(px(220.))
                            .gap_2()
                            .text_color(rgb(colors().warning))
                            .child(Icon::new(IconName::TriangleAlert).small())
                            .child(div().flex_1().min_w_0().text_sm().child(warning)),
                    )
                    .child(
                        Checkbox::new("editor-warning")
                            .small()
                            .label("已检查，仍要同步")
                            .checked(self.warning_accepted)
                            .on_click(cx.listener(|app, checked: &bool, _, cx| {
                                if let Some(editor) = app.files.editor.as_mut() {
                                    editor.warning_accepted = *checked;
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        let duplicate = self.mode == Mode::Create
            && (s.tasks.iter().any(|t| t.name == self.task.name.trim())
                || s.available.iter().any(|t| t.name == self.task.name.trim()));
        if duplicate {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(rgb(colors().warning))
                    .child("已有同名任务，请更名或返回列表加入。"),
            );
        }
        if !self.error.is_empty() {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(rgb(colors().danger))
                    .child(self.error.clone()),
            );
        }
        if !s.action_error.is_empty() {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(rgb(colors().danger))
                    .child(s.action_error.clone()),
            );
        }
        let consequence = if self.mode == Mode::Join {
            "双向同步修改和删除，首次冲突会先询问。"
        } else {
            "双向同步修改和删除。取消勾选不会删除文件。"
        };

        let ready = !self.submitted
            && !duplicate
            && self.info.is_some()
            && self.error.is_empty()
            && (!sensitive || self.warning_accepted)
            && !self.task.name.trim().is_empty()
            && !self.task.include.is_empty();
        let label = match self.mode {
            Mode::Create => "开始同步",
            Mode::Join => "加入同步",
            Mode::Edit => "保存范围",
        };
        let footer = h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .pt_1()
            .child(muted(consequence).flex_1().min_w_0())
            .child(
                Button::new("editor-cancel")
                    .ghost()
                    .label("取消")
                    .on_click(Self::close_on_click(cx)),
            )
            .child(
                Button::new("editor-submit")
                    .primary()
                    .label(label)
                    .disabled(!ready)
                    .on_click(cx.listener(|app, _, window, cx| {
                        let action = {
                            let Some(editor) = app.files.editor.as_mut() else {
                                return;
                            };
                            if editor.mode == Mode::Create {
                                editor.task.name = editor.task.name.trim().to_string();
                                let trimmed = editor.task.name.clone();
                                if let Some(input) = &editor.name_input {
                                    input.update(cx, |state, cx| {
                                        state.set_value(trimmed, window, cx);
                                    });
                                }
                            }
                            let task = editor.task.clone();
                            editor.submitted = true;
                            match editor.mode {
                                Mode::Create => Action::Create(task),
                                Mode::Join => Action::Join(task),
                                Mode::Edit => Action::Edit(task),
                            }
                        };
                        app.files_send(action);
                        cx.notify();
                    })),
            );
        v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(header)
            .child(body)
            .child(footer)
            .into_any_element()
    }

    fn selection(&self, cx: &mut Context<GuiApp>) -> AnyElement {
        let mut bar = h_flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(colors().line));
        if let Some(input) = &self.filter_input {
            bar = bar.child(
                div().flex_1().min_w(px(180.)).max_w(px(320.)).child(
                    Input::new(input)
                        .prefix(Icon::new(IconName::Search).small())
                        .cleanable(true),
                ),
            );
        }
        bar = bar.child(
            Checkbox::new("tree-only-selected")
                .small()
                .label("仅看已选")
                .checked(self.tree.only_selected)
                .on_click(cx.listener(|app, checked: &bool, _, cx| {
                    if let Some(editor) = app.files.editor.as_mut() {
                        editor.tree.only_selected = *checked;
                    }
                    cx.notify();
                })),
        );
        bar = bar.child(div().flex_1());
        if self.tree.filter.is_empty() && !self.tree.only_selected {
            bar = bar.child(
                Button::new("tree-select-all")
                    .ghost()
                    .small()
                    .label("全选")
                    .tooltip("选择全部顶层文件和目录")
                    .on_click(cx.listener(|app, _, _, cx| {
                        if let Some(editor) = app.files.editor.as_mut()
                            && let Some(items) = editor.tree.children.get("").cloned()
                        {
                            editor.tree.selected = items.into_iter().collect();
                            editor.preview();
                        }
                        cx.notify();
                    })),
            );
        }
        if !self.tree.selected.is_empty() {
            bar = bar.child(
                Button::new("tree-clear-selection")
                    .ghost()
                    .small()
                    .label("清空")
                    .tooltip("清空本机选择，不删除文件")
                    .on_click(cx.listener(|app, _, _, cx| {
                        if let Some(editor) = app.files.editor.as_mut() {
                            editor.tree.selected.clear();
                            editor.preview();
                        }
                        cx.notify();
                    })),
            );
        }
        if self.source.is_some() {
            bar = bar.child(
                Button::new("tree-restore-source")
                    .outline()
                    .small()
                    .label("恢复对方选择")
                    .on_click(cx.listener(|app, _, window, cx| {
                        if let Some(editor) = app.files.editor.as_mut() {
                            if let Some(include) = editor.source.as_ref().map(|s| s.include.clone())
                            {
                                editor.task.include = include;
                            }
                            editor.customize = false;
                            editor.reload();
                            editor.sync_filter_input(window, cx);
                        }
                        cx.notify();
                    })),
            );
        }

        let rows = tree_rows(&self.tree, "", 0, cx);
        let empty = rows.is_empty();
        let mut lines = v_flex().w_full().gap_0p5().p_1p5().children(rows);
        if self.tree.only_selected && self.tree.selected.is_empty() {
            lines = lines.child(muted("还没有选择内容。关闭「仅看已选」后勾选文件。").py_2());
        } else if empty {
            lines = lines.child(muted("没有匹配项").py_2());
        }
        let mut summary = h_flex()
            .flex_wrap()
            .gap_2()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(rgb(colors().line))
            .bg(rgb(colors().alternate));
        if self.task.include.is_empty() {
            summary = summary.child(muted("勾选文件或目录。选中目录后，新增文件也会同步。"));
        } else if let Some(info) = &self.info {
            let count = self.task.include.len();
            let details = if self.task.include.iter().any(|path| path.ends_with('/'))
                || count != info.count
            {
                format!(
                    "已选 {count} 项 · 本机 {} 个文件 · {}",
                    info.count,
                    size(info.bytes)
                )
            } else {
                format!("已选 {count} 个文件 · {}", size(info.bytes))
            };
            summary = summary.child(muted(details));
        } else if self.result.is_some() {
            summary = summary.child(Spinner::new().small());
        }
        v_flex()
            .w_full()
            .flex_1()
            .min_h(px(200.))
            .rounded_lg()
            .overflow_hidden()
            .border_1()
            .border_color(rgb(colors().line))
            .bg(rgb(colors().panel))
            .child(bar.flex_shrink_0())
            .child(
                div()
                    .id("tree-scroll")
                    .w_full()
                    .flex_1()
                    .min_h(px(84.))
                    .overflow_scroll()
                    .child(lines),
            )
            .child(summary.flex_shrink_0())
            .into_any_element()
    }
}

fn tree_rows(tree: &Tree, parent: &str, depth: usize, cx: &mut Context<GuiApp>) -> Vec<AnyElement> {
    let mut rows = Vec::new();
    let Some(children) = tree.children.get(parent) else {
        return rows;
    };
    for path in children {
        let dir = path.ends_with('/');
        let open = tree.expanded.contains(path);
        let selected = tree.contains(path);
        let partial = !selected && tree.partial(path);
        if tree.only_selected && !selected && !partial {
            continue;
        }
        if depth == 0
            && !tree.filter.is_empty()
            && !path.to_lowercase().contains(&tree.filter.to_lowercase())
        {
            continue;
        }
        let mut row = h_flex()
            .id(elem_id(format!("tree-row:{path}")))
            .w_full()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .rounded_md()
            .pl(px(6. + depth as f32 * 20.))
            .pr_3()
            .h(px(34.))
            .when(selected, |r| r.bg(rgb(colors().tint)))
            .when(!selected, |r| r.hover(|s| s.bg(rgb(colors().hover))));
        if dir {
            let toggle_path = path.clone();
            row = row.child(
                Button::new(elem_id(format!("tree-toggle:{path}")))
                    .ghost()
                    .xsmall()
                    .icon(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .tooltip(if open { "折叠目录" } else { "展开目录" })
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(editor) = app.files.editor.as_mut()
                            && !editor.tree.expanded.remove(&toggle_path)
                            && (editor.tree.children.contains_key(&toggle_path)
                                || editor.load(&toggle_path))
                        {
                            editor.tree.expanded.insert(toggle_path.clone());
                        }
                        cx.notify();
                    })),
            );
        } else {
            row = row.child(div().size(px(20.)).flex_shrink_0());
        }
        let mark = if selected {
            "✓"
        } else if partial {
            "–"
        } else {
            ""
        };
        let mark_color = if selected {
            colors().on_accent
        } else {
            colors().accent
        };
        let check_path = path.clone();
        let next_on = !selected;
        row = row.child(
            div()
                .id(elem_id(format!("tree-check:{path}")))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .size(px(16.))
                .rounded(px(4.))
                .border_1()
                .border_color(rgb(if selected || partial {
                    colors().accent
                } else {
                    colors().input
                }))
                .bg(rgb(if selected {
                    colors().accent
                } else if partial {
                    colors().tint
                } else {
                    colors().canvas
                }))
                .text_color(rgb(mark_color))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .cursor_pointer()
                .hover(|s| s.border_color(rgb(colors().accent)))
                .child(mark)
                .on_click(cx.listener(move |app, _, _, cx| {
                    if let Some(editor) = app.files.editor.as_mut() {
                        editor.tree.toggle(&check_path, next_on);
                        editor.preview();
                    }
                    cx.notify();
                })),
        );
        let label = path[parent.len()..].trim_end_matches('/').to_owned();
        let label_path = path.clone();
        let tooltip = path.clone();
        let icon = if !dir {
            IconName::File
        } else if open {
            IconName::FolderOpen
        } else {
            IconName::Folder
        };
        row = row.child(
            h_flex()
                .id(elem_id(format!("tree-label:{path}")))
                .flex_1()
                .min_w_0()
                .gap_2()
                .cursor_pointer()
                .text_sm()
                .child(Icon::new(icon).small().text_color(rgb(if dir {
                    colors().accent
                } else {
                    colors().muted
                })))
                .child(div().truncate().child(label))
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                })
                .on_click(cx.listener(move |app, _, _, cx| {
                    if let Some(editor) = app.files.editor.as_mut() {
                        editor.tree.toggle(&label_path, next_on);
                        editor.preview();
                    }
                    cx.notify();
                })),
        );
        if sensitive(path) {
            row = row.child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgb(colors().warning))
                    .child("可能敏感"),
            );
        } else if dir && selected {
            row = row.child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgb(colors().muted))
                    .child("含新增文件"),
            );
        }
        rows.push(row.into_any_element());
        if open {
            rows.extend(tree_rows(tree, path, depth + 1, cx));
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_join_uses_remote_scope_even_in_an_empty_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let offer = Offer {
            name: "配置".into(),
            device: "办公".into(),
            count: 2,
            suggested: Some(root.clone()),
            include: vec!["rules.md".into(), "skills/".into()],
        };
        let mut status = Status {
            available: vec![offer.clone()],
            ..Default::default()
        };
        let drive = |offer: &Offer, status: &Status| {
            let mut editor = Editor::join(offer, root.clone(), true);
            let result = editor.result.take().unwrap().recv().unwrap().unwrap();
            editor.info = Some(result);
            match editor.tick(status) {
                Tick::Action(action) => Some(action),
                _ => None,
            }
        };
        let Some(Action::Join(task)) = drive(&offer, &status) else {
            panic!("本机为空不应要求重复选择")
        };
        assert_eq!(task.include, offer.include);
        assert_eq!(task.root, root);
        status.available[0].include = vec!["auth.json".into()];
        assert!(drive(&offer, &status).is_none());
        assert!(drive(&status.available[0], &status).is_none());
    }

    #[test]
    fn removing_one_leaf_preserves_sibling_subtrees() {
        let mut tree = Tree::default();
        tree.children.insert(
            "skills/".into(),
            vec!["skills/a/".into(), "skills/b/".into()],
        );
        tree.children.insert(
            "skills/a/".into(),
            vec!["skills/a/key".into(), "skills/a/note".into()],
        );
        tree.toggle("skills/", true);
        tree.toggle("skills/a/key", false);
        assert!(tree.partial("skills/"));
        assert!(tree.contains("skills/b/new"));
        assert!(tree.contains("skills/a/note"));
        assert!(!tree.contains("skills/a/key"));
    }
}
