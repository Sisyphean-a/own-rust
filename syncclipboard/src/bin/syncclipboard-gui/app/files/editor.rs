use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::mpsc,
};
use syncclipboard::client::file_sync::{Offer, SelectionInfo, Status, browse, sensitive};

#[derive(PartialEq)]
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
            ui.horizontal(|ui| {
                ui.add_space(depth as f32 * 20.);
                if dir {
                    if ui
                        .add_sized(
                            [22., 22.],
                            egui::Button::new(if open { "−" } else { "+" }).frame(false),
                        )
                        .clicked()
                    {
                        change = Some((path.clone(), None));
                    }
                } else {
                    ui.add_space(22.);
                }
                let name = path[parent.len()..].trim_end_matches('/');
                let partial = !selected && self.partial(path);
                if ui
                    .add(egui::Checkbox::new(&mut selected, name).indeterminate(partial))
                    .changed()
                {
                    change = Some((path.clone(), Some(selected)));
                }
                if sensitive(path) {
                    ui.colored_label(WARNING, "可能敏感");
                } else if dir && selected {
                    ui.weak("含以后新增的文件");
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
    pub(super) fn join(o: &Offer) -> Self {
        Self::new(
            Mode::Join,
            Task {
                name: o.name.clone(),
                root: o.suggested.clone().unwrap_or_default(),
                include: o.include.clone(),
            },
        )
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
        if !self.task.root.as_os_str().is_empty() && self.load("") {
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
        let mut close = false;
        ui.horizontal(|ui| {
            if ui.button("返回").clicked() {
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
            if self.mode == Mode::Join {
                ui.label("首次同步遇到不同内容时，会显示差异供你选择。");
                ui.label(format!("即将同步：{}", self.task.include.join("  ·  ")));
            }
        });
        ui.add_space(8.);
        let all = self
            .tree
            .children
            .get("")
            .is_some_and(|v| !v.is_empty() && v.iter().all(|p| self.tree.contains(p)));
        ui.horizontal(|ui| {
            ui.strong("同步内容");
            if !self.task.root.as_os_str().is_empty()
                && ui
                    .small_button(if all {
                        "取消全选"
                    } else {
                        "全选当前项"
                    })
                    .clicked()
            {
                self.tree.selected.clear();
                if !all && let Some(items) = self.tree.children.get("") {
                    self.tree.selected.extend(items.iter().cloned());
                }
                self.preview();
            }
            if let Some(info) = &self.info {
                ui.weak(format!(
                    "本机已选 {} 个文件 · {}",
                    info.count,
                    size(info.bytes)
                ));
            } else if self.result.is_some() {
                ui.spinner();
            }
        });
        let height = (ui.clip_rect().bottom() - ui.cursor().top() - 155.).max(130.);
        section().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            egui::ScrollArea::both()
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
                    if self.tree.children.get("").is_some_and(Vec::is_empty) {
                        ui.weak("这里还没有可选文件");
                    }
                });
        });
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
        ui.weak("所选文件的修改和删除会双向同步。取消勾选只停止同步，不删除文件。");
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
                self.task.name = self.task.name.trim().into();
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
