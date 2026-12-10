use eframe::egui;
use syncclipboard::client::config::AppPaths;
use syncclipboard::client::desktop::profile_label;
use syncclipboard::client::history::{ClientHistoryStore, LocalRecord};
use syncclipboard::client::sync::EngineCommand;
use syncclipboard::core::model::{
    HistoryQueryDto, HistoryRecordUpdateDto, ProfileType, ProfileTypeFilter,
};

use super::super::theme::{
    DANGER, MUTED, PANEL, confirmation, form_text, primary, quiet_button, table_cell, table_header,
};
use super::desktop::DesktopSession;

pub(super) struct HistoryPage {
    history: Option<ClientHistoryStore>,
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
            sort_by_last_accessed: true,
            ..Default::default()
        };
        match store.list(&query) {
            Ok(mut records) => {
                if !self.filter_show_deleted {
                    records.retain(|record| !record.is_deleted);
                }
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
        if self.needs_history_refresh {
            self.refresh_history(paths, desktop);
        }
        table_header().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                let search = ui.label("搜索");
                let mut changed = ui
                    .add(egui::TextEdit::singleline(&mut self.filter_search).desired_width(160.0))
                    .labelled_by(search.id)
                    .changed();
                ui.menu_button("内容类型", |ui| {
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
                })
                .response
                .on_hover_text(
                    self.filter_types
                        .included_types()
                        .into_iter()
                        .map(profile_label)
                        .collect::<Vec<_>>()
                        .join("、"),
                );
                changed |= ui.checkbox(&mut self.filter_starred, "仅星标").changed();
                changed |= ui.checkbox(&mut self.filter_untagged, "仅无标签").changed();
                changed |= ui
                    .checkbox(&mut self.filter_show_deleted, "显示已删除")
                    .changed();
                if changed {
                    self.filter_page = 1;
                    self.needs_history_refresh = true;
                }
                if ui.add(quiet_button("刷新列表")).clicked() {
                    self.needs_history_refresh = true;
                }
            });
        });
        ui.add_space(8.0);
        if let Some(error) = &self.history_error {
            ui.colored_label(DANGER, error);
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
        table_header().show(ui, |ui| {
            ui.horizontal(|ui| {
                for (width, label) in history_widths(ui).into_iter().zip(["类型", "内容", "状态"])
                {
                    table_cell(ui, width, egui::RichText::new(label).color(MUTED).strong());
                }
            });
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
                    ui.push_id((&record.hash, record.profile_type), |ui| {
                        let text = record
                            .title
                            .as_deref()
                            .filter(|title| !title.is_empty())
                            .unwrap_or(&record.text);
                        let title = if text.is_empty() {
                            profile_label(record.profile_type).into()
                        } else {
                            text.replace(['\r', '\n'], " ")
                        };
                        let content = if let Some(tags) = &record.tags
                            && !tags.is_empty()
                        {
                            format!("{title} · {}", tags.join("、"))
                        } else {
                            title
                        };
                        let mut states = Vec::new();
                        if record.starred {
                            states.push("星标");
                        }
                        if record.pinned {
                            states.push("置顶");
                        }
                        if record.is_deleted {
                            states.push("已删除");
                        }
                        let status = states.join(" · ");
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(12, 0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let [kind, body, flags] = history_widths(ui);
                                    table_cell(
                                        ui,
                                        kind,
                                        egui::RichText::new(profile_label(record.profile_type))
                                            .color(MUTED),
                                    );
                                    if ui
                                        .add_sized(
                                            [body, 32.0],
                                            quiet_button(&content)
                                                .truncate()
                                                .right_text(egui::Atom::grow()),
                                        )
                                        .on_hover_text(
                                            content.chars().take(320).collect::<String>(),
                                        )
                                        .clicked()
                                    {
                                        selection = Some((
                                            record.profile_type,
                                            record.hash.clone(),
                                            record.title.clone(),
                                            record.tags.clone(),
                                        ));
                                    }
                                    table_cell(ui, flags, egui::RichText::new(status).color(MUTED));
                                });
                            });
                    });
                    ui.separator();
                }
            });
        if let Some((profile_type, hash, title, tags)) = selection {
            self.selected = Some((profile_type, hash));
            self.edit_title = title.unwrap_or_default();
            self.edit_tags = tags.map(|tags| tags.join("，")).unwrap_or_default();
            self.history_error = None;
        }
    }

    pub(super) fn show_detail(&mut self, ctx: &egui::Context, desktop: &mut DesktopSession) {
        let Some(record) = self.selected_record() else {
            return;
        };
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("history_detail")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.heading("编辑历史记录");
            ui.colored_label(
                MUTED,
                format!(
                    "{} · 版本 {}",
                    profile_label(record.profile_type),
                    record.version
                ),
            );
            if !record.text.is_empty() {
                table_header().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(
                        egui::Label::new(record.text.as_str())
                            .truncate()
                            .selectable(false),
                    )
                    .on_hover_text(record.text.chars().take(320).collect::<String>());
                });
            }
            ui.add_space(8.0);
            form_text(ui, "标题", &mut self.edit_title, false);
            form_text(ui, "标签（用逗号分隔）", &mut self.edit_tags, false);
            ui.add_space(8.0);
            if let Some(error) = &self.history_error {
                ui.colored_label(DANGER, error);
            }
            ui.horizontal_wrapped(|ui| {
                let mut update = None;
                if ui.add(primary("保存更改")).clicked() {
                    let tags = self
                        .edit_tags
                        .split([',', '，'])
                        .map(str::trim)
                        .filter(|tag| !tag.is_empty())
                        .map(ToString::to_string)
                        .collect();
                    update = Some(HistoryRecordUpdateDto {
                        title: Some(self.edit_title.clone()),
                        tags: Some(tags),
                        ..Default::default()
                    });
                }
                if ui
                    .button(if record.starred {
                        "取消星标"
                    } else {
                        "添加星标"
                    })
                    .clicked()
                {
                    update = Some(HistoryRecordUpdateDto {
                        starred: Some(!record.starred),
                        ..Default::default()
                    });
                }
                if ui
                    .button(if record.pinned {
                        "取消置顶"
                    } else {
                        "置顶记录"
                    })
                    .clicked()
                {
                    update = Some(HistoryRecordUpdateDto {
                        pinned: Some(!record.pinned),
                        ..Default::default()
                    });
                }
                if let Some(update) = update {
                    self.apply_history_update(desktop, record.profile_type, &record.hash, update);
                    close = self.history_error.is_none();
                }
            });
            ui.horizontal_wrapped(|ui| {
                if record.is_deleted {
                    if ui.button("恢复记录").clicked() {
                        self.apply_history_update(
                            desktop,
                            record.profile_type,
                            &record.hash,
                            HistoryRecordUpdateDto {
                                is_delete: Some(false),
                                ..Default::default()
                            },
                        );
                        close = self.history_error.is_none();
                    }
                } else if ui
                    .button(egui::RichText::new("删除记录").color(DANGER))
                    .clicked()
                {
                    self.confirm_delete = Some((record.profile_type, record.hash.clone()));
                    close = true;
                }
                if ui.button("关闭详情").clicked() {
                    close = true;
                }
            });
        });
        if close || modal.should_close() {
            self.selected = None;
        }
    }
}

fn history_widths(ui: &egui::Ui) -> [f32; 3] {
    let (kind, status) = (64.0, 144.0);
    let content = ui.available_width() - kind - status - 2.0 * ui.spacing().item_spacing.x;
    [kind, content.max(28.0), status]
}
