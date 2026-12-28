use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::mpsc,
};
use syncclipboard::client::file_sync::{Offer, SelectionInfo, Status, browse, sensitive};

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
    fn rows(
        &self,
        ui: &mut egui::Ui,
        parent: &str,
        depth: usize,
    ) -> Option<(String, Option<bool>)> {
        let mut change = None;
        for path in self.children.get(parent)? {
            let dir = path.ends_with('/');
            let open = self.expanded.contains(path);
            let mut selected = self.contains(path);
            let partial = !selected && self.partial(path);
            if self.only_selected && !selected && !partial {
                continue;
            }
            if depth == 0
                && !self.filter.is_empty()
                && !path.to_lowercase().contains(&self.filter.to_lowercase())
            {
                continue;
            }
            ui.horizontal(|ui| {
                ui.add_space(depth as f32 * 20.);
                if dir {
                    if ui
                        .add_sized(
                            [22., 22.],
                            egui::Button::new(if open { "−" } else { "+" })
                                .frame_when_inactive(false),
                        )
                        .clicked()
                    {
                        change = Some((path.clone(), None));
                    }
                } else {
                    ui.add_space(22.);
                }
                let name = egui::RichText::new(&path[parent.len()..]);
                let name = if dir {
                    name.color(egui::Color32::from_rgb(138, 192, 250))
                } else {
                    name
                };
                if ui
                    .add(egui::Checkbox::new(&mut selected, name).indeterminate(partial))
                    .changed()
                {
                    change = Some((path.clone(), Some(selected)));
                }
                if sensitive(path) {
                    ui.colored_label(WARNING, "可能敏感");
                } else if dir && selected {
                    ui.weak("含新增文件");
                }
            });
            if open {
                change = self.rows(ui, path, depth + 1).or(change);
            }
        }
        change
    }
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
    fn selection(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            subheading(ui, "同步内容");
            ui.add(
                egui::TextEdit::singleline(&mut self.tree.filter)
                    .hint_text("筛选顶层文件或目录")
                    .desired_width(165.),
            );
            ui.toggle_value(&mut self.tree.only_selected, "仅看已选");
            if !self.tree.filter.is_empty() && ui.add(quiet_button("清除筛选")).clicked() {
                self.tree.filter.clear();
            }
            if self.tree.filter.is_empty()
                && !self.tree.only_selected
                && ui.add(quiet_button("全选当前项")).clicked()
                && let Some(items) = self.tree.children.get("")
            {
                self.tree.selected = items.iter().cloned().collect();
                self.preview();
            }
            if !self.tree.selected.is_empty() && ui.add(quiet_button("清空选择")).clicked() {
                self.tree.selected.clear();
                self.preview();
            }
            if let Some(source) = &self.source
                && ui.button("恢复对方选择").clicked()
            {
                self.task.include = source.include.clone();
                self.customize = false;
                self.reload();
            }
        });
        if !self.customize {
            return;
        }
        let height = (ui.clip_rect().bottom() - ui.cursor().top() - 158.).max(160.);
        section().inner_margin(9).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().interact_size.y = 23.;
            ui.spacing_mut().item_spacing = egui::vec2(5., 4.);
            egui::ScrollArea::both()
                .id_salt(("tree", &self.tree.filter, self.tree.only_selected))
                .max_height(height)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if let Some((path, on)) = self.tree.rows(ui, "", 0) {
                        if let Some(on) = on {
                            self.tree.toggle(&path, on);
                            self.preview();
                        } else if !self.tree.expanded.remove(&path)
                            && (self.tree.children.contains_key(&path) || self.load(&path))
                        {
                            self.tree.expanded.insert(path);
                        }
                    }
                    if self.tree.only_selected && self.tree.selected.is_empty() {
                        ui.weak("还没有选择内容。关闭「仅看已选」后勾选文件。");
                    } else if self.tree.children.get("").is_some_and(|v| {
                        v.iter()
                            .all(|n| !n.to_lowercase().contains(&self.tree.filter.to_lowercase()))
                    }) {
                        ui.weak("没有匹配项");
                    }
                });
        });
        ui.horizontal_wrapped(|ui| {
            if self.task.include.is_empty() {
                ui.weak("勾选文件或目录。选中目录后，新增文件也会同步。");
            } else if let Some(info) = &self.info {
                ui.colored_label(SUCCESS, format!("已选 {} 项", self.task.include.len()));
                ui.weak(format!("本机 {} 个文件 · {}", info.count, size(info.bytes)));
            } else if self.result.is_some() {
                ui.spinner();
            }
        });
    }
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        s: &Status,
        action: &mut Option<Action>,
    ) -> bool {
        if self.submitted {
            if s.tasks
                .iter()
                .any(|t| t.name == self.task.name && t.include == self.task.include)
            {
                return true;
            }
            if !s.action_error.is_empty() {
                self.submitted = false;
            } else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("正在保存并检查两端文件…");
                });
                return ui.button("返回任务列表").clicked();
            }
        }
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
                _ => {}
            }
        }
        if let Some(source) = &self.source
            && !s
                .available
                .iter()
                .any(|o| o.name == source.name && o.include == source.include)
        {
            ui.colored_label(WARNING, "其他设备的同步范围已变化，请返回查看最新内容。");
            return ui.button("返回任务列表").clicked();
        }
        if self.quick {
            if self.result.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("正在检查本机文件…");
                });
                return ui.button("取消").clicked();
            }
            self.quick = false;
            if self
                .info
                .as_ref()
                .is_some_and(|info| info.sensitive.is_empty())
                && self.error.is_empty()
                && !self.task.include.is_empty()
            {
                *action = Some(Action::Join(self.task.clone()));
                self.submitted = true;
                return false;
            }
        }
        let mut close = false;
        ui.horizontal(|ui| {
            if ui.add(quiet_button("‹  文件同步")).clicked() {
                close = true;
            }
            ui.heading(match self.mode {
                Mode::Create => "添加同步",
                Mode::Join => "加入同步",
                Mode::Edit => "管理文件",
            });
        });
        ui.add_space(10.);
        section().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label("任务名称");
                if self.mode == Mode::Create {
                    ui.text_edit_singleline(&mut self.task.name);
                } else {
                    ui.strong(&self.task.name);
                    if let Some(source) = &self.source {
                        ui.weak(format!(
                            "来自 {}   ·   远端 {} 个文件",
                            source.device, source.count
                        ));
                    }
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("本机目录");
                if self.task.root.as_os_str().is_empty() {
                    ui.weak("请选择本机文件夹");
                } else {
                    ui.label(display(&self.task.root));
                }
                if self.mode != Mode::Edit
                    && ui.button("浏览…").clicked()
                    && let Some(root) = pick()
                {
                    self.task.root = root;
                    self.reload();
                }
            });
            if self.mode == Mode::Join && !self.customize {
                ui.separator();
                subheading(ui, "沿用其他设备的同步范围");
                scope_summary(ui, &self.task.include);
                if ui.add(quiet_button("调整本机范围…")).clicked() {
                    self.customize = true;
                    self.load("");
                }
            }
        });
        ui.add_space(8.);
        if self.customize {
            self.selection(ui);
        } else if self.result.is_some() {
            ui.spinner();
        } else if let Some(info) = &self.info {
            ui.label(format!(
                "本机已有 {} 个文件 · {}，缺少的文件将自动下载。",
                info.count,
                size(info.bytes)
            ));
        }
        let sensitive = self.info.as_ref().is_some_and(|i| !i.sensitive.is_empty());
        if sensitive && let Some(info) = &self.info {
            ui.colored_label(
                WARNING,
                format!(
                    "可能包含敏感信息：{} 等 {} 项",
                    info.sensitive[0],
                    info.sensitive.len()
                ),
            );
            ui.checkbox(&mut self.warning_accepted, "已检查内容，仍要同步这些项目");
        }
        let duplicate = self.mode == Mode::Create
            && (s.tasks.iter().any(|t| t.name == self.task.name.trim())
                || s.available.iter().any(|t| t.name == self.task.name.trim()));
        if duplicate {
            ui.colored_label(WARNING, "已有同名任务，请更名或返回列表加入。");
        }
        if !self.error.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.error);
        }
        if !s.action_error.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &s.action_error);
        }
        if self.mode == Mode::Join {
            ui.weak("两端的修改和删除会同步。首次内容不同，会先显示差异。");
        } else {
            ui.weak("修改和删除会双向同步。取消勾选只停止同步，不删除文件。");
        }
        let ready = !self.submitted
            && !duplicate
            && self.info.is_some()
            && self.error.is_empty()
            && (!sensitive || self.warning_accepted)
            && !self.task.name.trim().is_empty()
            && !self.task.include.is_empty();
        ui.horizontal(|ui| {
            let label = match self.mode {
                Mode::Create => "开始同步",
                Mode::Join => "加入同步",
                Mode::Edit => "保存范围",
            };
            if ui.add_enabled(ready, primary(label)).clicked() {
                if self.mode == Mode::Create {
                    self.task.name = self.task.name.trim().into();
                }
                let t = self.task.clone();
                *action = Some(match self.mode {
                    Mode::Create => Action::Create(t),
                    Mode::Join => Action::Join(t),
                    Mode::Edit => Action::Edit(t),
                });
                self.submitted = true;
            }
            if ui.button("取消").clicked() {
                close = true;
            }
        });
        close
    }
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
            let mut action = None;
            egui::__run_test_ui(|ui| {
                editor.show(ui, status, &mut action);
            });
            action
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
