mod content;

use eframe::egui;
use syncclipboard::client::config::AppPaths;
use syncclipboard::client::desktop::profile_label;
use syncclipboard::client::history::{ClientHistoryStore, LocalRecord};
use syncclipboard::client::sync::EngineCommand;
use syncclipboard::core::model::{
    HistoryQueryDto, HistoryRecordUpdateDto, ProfileType, ProfileTypeFilter,
};

use super::super::theme::{
    DANGER, MUTED, PANEL, confirmation, form_text, primary, quiet_button, table_header,
};
use super::desktop::DesktopSession;

pub(super) struct HistoryPage {
    history: Option<ClientHistoryStore>,
    content: content::Content,
    editing: bool,
    edit_starred: bool,
    edit_pinned: bool,
    records: Vec<LocalRecord>,
    filter_page: i32,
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
        }
    }

    pub(super) fn request_refresh(&mut self) {
        self.needs_history_refresh = true;
    }

    pub(super) fn show_delete_dialog(
        &mut self,
        ctx: &egui::Context,
        sync_history: bool,
        desktop: &mut DesktopSession,
    ) -> bool {
        let Some((profile_type, hash)) = &self.confirm_delete else {
            return false;
        };
        if let Some(confirmed) = confirmation(
            ctx,
            "删除这条历史记录",
            if sync_history {
                "开启历史同步时，删除会同步给其他设备。可从已删除列表恢复。"
            } else {
                "关闭历史同步时，仅删除本地记录。可从已删除列表恢复。"
            },
            "删除记录",
        ) {
            if confirmed {
                self.apply_history_update(
                    desktop,
                    *profile_type,
                    &hash.clone(),
                    HistoryRecordUpdateDto {
                        is_delete: Some(true),
                        ..Default::default()
                    },
                );
            }
            self.confirm_delete = None;
        }
        true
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

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        paths: &AppPaths,
        desktop: &mut DesktopSession,
    ) {
        self.content.poll();
        if self.needs_history_refresh {
            self.refresh_history(paths, desktop);
        }
        table_header().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                let search = ui.label("搜索");
                let mut changed = ui
                    .add(
                        egui::TextEdit::singleline(&mut self.filter_search)
                            .hint_text("内容、文件名或备注")
                            .desired_width(190.0),
                    )
                    .labelled_by(search.id)
                    .changed();
                let filtered = self.filter_types.0 != ProfileTypeFilter::ALL.0
                    || self.filter_untagged
                    || self.filter_show_deleted;
                ui.menu_button(if filtered { "筛选中" } else { "筛选" }, |ui| {
                    ui.label("内容类型");
                    if ui.button("选择全部").clicked() {
                        self.filter_types = ProfileTypeFilter::ALL;
                        changed = true;
                    }
                    for kind in [
                        ProfileType::Text,
                        ProfileType::Image,
                        ProfileType::File,
                        ProfileType::Group,
                    ] {
                        let mut shown = self.filter_types.contains(kind);
                        if ui.checkbox(&mut shown, profile_label(kind)).changed() {
                            self.filter_types.0 ^= kind.bit();
                            changed = true;
                        }
                    }
                    ui.separator();
                    changed |= ui.checkbox(&mut self.filter_untagged, "仅无标签").changed();
                    changed |= ui
                        .checkbox(&mut self.filter_show_deleted, "显示已删除")
                        .changed();
                });
                changed |= ui.checkbox(&mut self.filter_starred, "只看收藏").changed();
                if (filtered || self.filter_starred || !self.filter_search.is_empty())
                    && ui.add(quiet_button("重置")).clicked()
                {
                    self.filter_types = ProfileTypeFilter::ALL;
                    self.filter_untagged = false;
                    self.filter_show_deleted = false;
                    self.filter_starred = false;
                    self.filter_search.clear();
                    changed = true;
                }
                if changed {
                    self.filter_page = 1;
                    self.needs_history_refresh = true;
                }
                if ui.add(quiet_button("刷新")).clicked() {
                    self.needs_history_refresh = true;
                }
            });
        });
        ui.add_space(8.0);
        if let Some(error) = &self.history_error {
            ui.add(egui::Label::new(egui::RichText::new(error).color(DANGER)).selectable(true));
        }
        egui::Panel::bottom("history_pages")
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(egui::Margin::symmetric(12, 4)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(MUTED, format!("本页 {} 条", self.records.len()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("下一页").clicked() {
                            self.filter_page = self.filter_page.saturating_add(1);
                            self.needs_history_refresh = true;
                        }
                        ui.label(format!("第 {} 页", self.filter_page));
                        if ui
                            .add_enabled(self.filter_page > 1, egui::Button::new("上一页"))
                            .on_disabled_hover_text("已是第一页")
                            .clicked()
                        {
                            self.filter_page -= 1;
                            self.needs_history_refresh = true;
                        }
                    });
                });
            });
        ui.horizontal(|ui| {
            ui.strong("同步历史");
            ui.colored_label(MUTED, "按最近使用排序");
            if desktop
                .state
                .active_server
                .as_ref()
                .is_some_and(|server| server.auto_upload)
            {
                ui.colored_label(MUTED, "· 复制的内容可能自动上传");
            }
        });
        let mut selection = None;
        egui::ScrollArea::vertical()
            .id_salt("history_list")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.records.is_empty() && self.history_error.is_none() {
                    ui.add_space(12.0);
                    ui.label("本页没有匹配的记录");
                    ui.colored_label(MUTED, "可调整筛选条件，或复制内容后刷新。");
                }
                for record in &self.records {
                    let open = ui.push_id((&record.hash, record.profile_type), |ui| {
                        history_row(ui, record, &mut self.content, paths)
                    });
                    if open.inner {
                        selection = Some(record);
                    }
                }
            });
        if let Some(record) = selection {
            self.selected = Some((record.profile_type, record.hash.clone()));
            self.editing = false;
            self.history_error = None;
        }
    }

    pub(super) fn show_detail(
        &mut self,
        ctx: &egui::Context,
        desktop: &mut DesktopSession,
        paths: &AppPaths,
    ) {
        let Some(record) = self.selected_record() else {
            self.selected = None;
            return;
        };
        let mut close = false;
        let mut update = None;
        let modal = egui::Modal::new(egui::Id::unique("history_detail")).show(ctx, |ui| {
            ui.set_width(480.0);
            ui.horizontal(|ui| {
                ui.heading(if self.editing {
                    "整理记录"
                } else {
                    profile_label(record.profile_type)
                });
                ui.colored_label(MUTED, activity_time(&record));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(quiet_button("关闭")).clicked() {
                        close = true;
                    }
                });
            });
            ui.separator();
            egui::ScrollArea::vertical()
                .id_salt(("detail", record.id, self.editing))
                .max_height(ctx.content_rect().height() - 140.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    if self.editing {
                        form_text(
                            ui,
                            "备注名（方便搜索，不修改原内容）",
                            &mut self.edit_title,
                            false,
                        );
                        form_text(ui, "标签（可选，用逗号分隔）", &mut self.edit_tags, false);
                        ui.checkbox(&mut self.edit_starred, "收藏，方便在「只看收藏」里找到");
                        ui.checkbox(&mut self.edit_pinned, "标为置顶（本页仍按最近使用排序）");
                    } else {
                        if record.profile_type == ProfileType::Image && !record.is_deleted {
                            self.content.image(ui, &record, &paths.history_dir, true);
                        }
                        if !record.text.is_empty() {
                            ui.add(egui::Label::new(&record.text).wrap().selectable(true));
                        }
                        if record.profile_type == ProfileType::Text
                            && record.size > record.text.encode_utf16().count() as i64
                        {
                            ui.colored_label(MUTED, "这里只显示开头部分。");
                        }
                        if let Some(title) =
                            record.title.as_deref().filter(|title| !title.is_empty())
                        {
                            ui.colored_label(MUTED, format!("备注：{title}"));
                        }
                        if let Some(tags) = &record.tags
                            && !tags.is_empty()
                        {
                            ui.colored_label(MUTED, format!("标签：{}", tags.join("、")));
                        }
                    }
                    if let Some(error) = &self.history_error {
                        ui.add(
                            egui::Label::new(egui::RichText::new(error).color(DANGER))
                                .selectable(true),
                        );
                    }
                });
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                if self.editing {
                    if ui.add(primary("保存")).clicked() {
                        let tags: Vec<String> = self
                            .edit_tags
                            .split([',', '，'])
                            .map(str::trim)
                            .filter(|tag| !tag.is_empty())
                            .map(ToString::to_string)
                            .collect();
                        update = Some(HistoryRecordUpdateDto {
                            title: (record.title.as_deref().unwrap_or_default() != self.edit_title)
                                .then(|| self.edit_title.clone()),
                            tags: (record.tags.as_deref().unwrap_or_default() != tags.as_slice())
                                .then_some(tags),
                            starred: (self.edit_starred != record.starred)
                                .then_some(self.edit_starred),
                            pinned: (self.edit_pinned != record.pinned).then_some(self.edit_pinned),
                            ..Default::default()
                        });
                    }
                    if ui.add(quiet_button("取消")).clicked() {
                        self.editing = false;
                    }
                } else if record.is_deleted {
                    if ui.add(primary("恢复记录")).clicked() {
                        update = Some(HistoryRecordUpdateDto {
                            is_delete: Some(false),
                            ..Default::default()
                        });
                    }
                } else {
                    self.content
                        .copy_button(ui, &record, &paths.history_dir, true);
                    if ui
                        .button("整理")
                        .on_hover_text("添加备注、标签、收藏或置顶标记")
                        .clicked()
                    {
                        self.edit_title = record.title.clone().unwrap_or_default();
                        self.edit_tags = record
                            .tags
                            .as_ref()
                            .map(|tags| tags.join("，"))
                            .unwrap_or_default();
                        self.edit_starred = record.starred;
                        self.edit_pinned = record.pinned;
                        self.editing = true;
                    }
                    if ui.add(quiet_button("删除")).clicked() {
                        self.confirm_delete = Some((record.profile_type, record.hash.clone()));
                        close = true;
                    }
                }
            });
        });
        if let Some(update) = update {
            self.history_error = None;
            self.apply_history_update(desktop, record.profile_type, &record.hash, update);
            close = self.history_error.is_none();
        }
        if close || modal.should_close() {
            self.selected = None;
        }
    }
}

fn history_row(
    ui: &mut egui::Ui,
    record: &LocalRecord,
    content: &mut content::Content,
    paths: &AppPaths,
) -> bool {
    let mut open = false;
    egui::Frame::new()
        .fill(PANEL)
        .corner_radius(8)
        .inner_margin(10)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.set_height(44.0);
                if record.profile_type == ProfileType::Image && !record.is_deleted {
                    let thumb = ui.scope(|ui| content.image(ui, record, &paths.history_dir, false));
                    open = thumb.response.interact(egui::Sense::click()).clicked();
                } else {
                    let kind = egui::RichText::new(profile_label(record.profile_type)).color(MUTED);
                    ui.add_sized([64.0, 44.0], egui::Label::new(kind));
                }
                let width = ui.available_width() - 168.0;
                let summary = ui.allocate_ui_with_layout(
                    egui::vec2(width, 44.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| record_summary(ui, record),
                );
                open |= summary
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_text("查看详情")
                    .clicked();
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let action = if record.is_deleted {
                        "查看并恢复"
                    } else {
                        "详情"
                    };
                    open |= ui.add(quiet_button(action)).clicked();
                    if record.is_deleted {
                        ui.colored_label(DANGER, "已删除");
                    } else {
                        content.copy_button(ui, record, &paths.history_dir, false);
                    }
                });
            });
        });
    open
}

fn record_summary(ui: &mut egui::Ui, record: &LocalRecord) {
    ui.spacing_mut().item_spacing.y = 4.0;
    let title = record.title.as_deref().filter(|title| !title.is_empty());
    let name = title.unwrap_or(&record.text).replace(['\n', '\r'], " ");
    let name = if name.trim().is_empty() {
        profile_label(record.profile_type)
    } else {
        &name
    };
    ui.add(egui::Label::new(egui::RichText::new(name).strong()).truncate());
    let mut meta = vec![activity_time(record)];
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
    if title.is_some() {
        meta.push(record.text.replace(['\n', '\r'], " "));
    }
    ui.add(egui::Label::new(egui::RichText::new(meta.join("  ·  ")).color(MUTED)).truncate());
}

fn activity_time(record: &LocalRecord) -> String {
    record
        .last_accessed
        .utc()
        .with_timezone(&chrono::Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}
