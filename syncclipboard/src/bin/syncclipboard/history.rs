use anyhow::{Result, bail};
use clap::Subcommand;
use syncclipboard::client::config::{AppPaths, ClientConfig};
use syncclipboard::client::history::ClientHistoryStore;
use syncclipboard::core::model::{
    HistoryQueryDto, HistoryRecordUpdateDto, ProfileType, ProfileTypeFilter,
};

use super::connect_engine;

#[derive(Debug, Subcommand)]
pub(super) enum HistoryAction {
    /// 列出本地历史（默认第一页，每页 50 条）。
    List {
        #[arg(long, default_value_t = 1)]
        page: i32,
        #[arg(long)]
        search: Option<String>,
        #[arg(long)]
        types: Option<String>,
        #[arg(long)]
        starred: bool,
        #[arg(long)]
        untagged: bool,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long)]
        by_last_accessed: bool,
        #[arg(long)]
        json: bool,
    },
    /// 显示单条历史。
    Show { profile_id: String },
    /// 星标。
    Star { profile_id: String },
    /// 取消星标。
    Unstar { profile_id: String },
    /// 置顶。
    Pin { profile_id: String },
    /// 取消置顶。
    Unpin { profile_id: String },
    /// 添加标签。
    Tag {
        profile_id: String,
        tags: Vec<String>,
    },
    /// 移除标签。
    Untag {
        profile_id: String,
        tags: Vec<String>,
    },
    /// 设置标题。
    Title { profile_id: String, title: String },
    /// 清空标题。
    ClearTitle { profile_id: String },
    /// 软删除。
    Delete { profile_id: String },
    /// 恢复软删除。
    Restore { profile_id: String },
    /// 与服务端双向同步历史。
    Sync,
}

fn parse_profile_id(profile_id: &str) -> Result<(ProfileType, String)> {
    let (type_text, hash) = profile_id
        .split_once('-')
        .ok_or_else(|| anyhow::anyhow!("profileId 格式应为 Type-Hash"))?;
    let profile_type = ProfileType::parse(type_text)
        .ok_or_else(|| anyhow::anyhow!("未知的 profile 类型: {type_text}"))?;
    if hash.is_empty() {
        bail!("profileId 缺少 hash");
    }
    Ok((profile_type, hash.to_ascii_uppercase()))
}

pub(super) async fn handle_history(
    paths: &AppPaths,
    config: ClientConfig,
    no_proxy: bool,
    action: HistoryAction,
) -> Result<()> {
    let store = ClientHistoryStore::open(&paths.database_path, &paths.history_dir)?;
    match action {
        HistoryAction::List {
            page,
            search,
            types,
            starred,
            untagged,
            tags,
            by_last_accessed,
            json,
        } => {
            let types = match types {
                Some(types) => {
                    ProfileTypeFilter::parse(&types).map_err(|error| anyhow::anyhow!(error))?
                }
                None => ProfileTypeFilter::ALL,
            };
            let query = HistoryQueryDto {
                tags: if tags.is_empty() { None } else { Some(tags) },
                only_untagged: untagged,
                page,
                types,
                search_text: search,
                starred: if starred { Some(true) } else { None },
                sort_by_last_accessed: by_last_accessed,
                ..Default::default()
            };
            let records = store.list(&query)?;
            if records.is_empty() {
                println!("没有匹配的历史记录");
                return Ok(());
            }
            if json {
                let values: Vec<_> = records.iter().map(|record| record.to_dto()).collect();
                println!("{}", serde_json::to_string_pretty(&values)?);
                return Ok(());
            }
            for record in records {
                let short_hash: String = record.hash.chars().take(12).collect();
                let title = record.title.as_deref().unwrap_or("");
                let text = record.text.replace(['\r', '\n'], " ");
                let text: String = text.chars().take(60).collect();
                let tags = record
                    .tags
                    .as_ref()
                    .map(|tags| tags.join(","))
                    .unwrap_or_default();
                let flags = format!(
                    "{}{}{}",
                    if record.starred { "★" } else { " " },
                    if record.pinned { "📌" } else { " " },
                    if record.is_deleted { "🗑" } else { " " }
                );
                println!(
                    "{:<5} {:<12} v{:<3} {} {}{}{}",
                    record.profile_type.as_str(),
                    short_hash,
                    record.version,
                    flags,
                    if title.is_empty() {
                        String::new()
                    } else {
                        format!("[{title}] ")
                    },
                    text,
                    if tags.is_empty() {
                        String::new()
                    } else {
                        format!("  #{tags}")
                    },
                );
            }
        }
        HistoryAction::Show { profile_id } => {
            let (profile_type, hash) = parse_profile_id(&profile_id)?;
            let Some(record) = store.get(profile_type, &hash)? else {
                bail!("本地没有该历史记录");
            };
            println!("{}", serde_json::to_string_pretty(&record.to_dto())?);
            if let Some(path) = &record.transfer_data_file {
                println!("传输文件: {path}");
            }
            for path in &record.file_paths {
                println!("本地文件: {path}");
            }
        }
        HistoryAction::Sync => {
            let mut engine = connect_engine(paths.clone(), config, no_proxy).await?;
            let records = engine.sync_history().await?;
            let pushed = engine.flush_dirty_history().await?;
            println!("已拉取 {records} 条历史记录，推送 {pushed} 条本地修改");
        }
        action => {
            let (profile_id, update) = build_history_update(&store, action)?;
            let (profile_type, hash) = parse_profile_id(&profile_id)?;
            let Some(record) = store.mark_dirty(update, profile_type, &hash)? else {
                bail!("本地没有该历史记录");
            };
            println!(
                "已更新 {}-{}（本地版本 {}），运行 `syncclipboard history sync` 或 `syncclipboard run` 推送",
                record.profile_type, record.hash, record.version
            );
        }
    }
    Ok(())
}

fn build_history_update(
    store: &ClientHistoryStore,
    action: HistoryAction,
) -> Result<(String, HistoryRecordUpdateDto)> {
    match action {
        HistoryAction::Star { profile_id } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                starred: Some(true),
                ..Default::default()
            },
        )),
        HistoryAction::Unstar { profile_id } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                starred: Some(false),
                ..Default::default()
            },
        )),
        HistoryAction::Pin { profile_id } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                pinned: Some(true),
                ..Default::default()
            },
        )),
        HistoryAction::Unpin { profile_id } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                pinned: Some(false),
                ..Default::default()
            },
        )),
        HistoryAction::Title { profile_id, title } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                title: Some(title),
                ..Default::default()
            },
        )),
        HistoryAction::ClearTitle { profile_id } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                title: Some(String::new()),
                ..Default::default()
            },
        )),
        HistoryAction::Delete { profile_id } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                is_delete: Some(true),
                ..Default::default()
            },
        )),
        HistoryAction::Restore { profile_id } => Ok((
            profile_id,
            HistoryRecordUpdateDto {
                is_delete: Some(false),
                ..Default::default()
            },
        )),
        HistoryAction::Tag { profile_id, tags } => {
            let (profile_type, hash) = parse_profile_id(&profile_id)?;
            let Some(record) = store.get(profile_type, &hash)? else {
                bail!("本地没有该历史记录");
            };
            let mut all: Vec<String> = record.tags.unwrap_or_default();
            all.extend(tags);
            Ok((
                profile_id,
                HistoryRecordUpdateDto {
                    tags: Some(all),
                    ..Default::default()
                },
            ))
        }
        HistoryAction::Untag { profile_id, tags } => {
            let (profile_type, hash) = parse_profile_id(&profile_id)?;
            let Some(record) = store.get(profile_type, &hash)? else {
                bail!("本地没有该历史记录");
            };
            let remove: std::collections::HashSet<String> = tags.into_iter().collect();
            let remaining: Vec<String> = record
                .tags
                .unwrap_or_default()
                .into_iter()
                .filter(|tag| !remove.contains(tag))
                .collect();
            Ok((
                profile_id,
                HistoryRecordUpdateDto {
                    tags: Some(remaining),
                    ..Default::default()
                },
            ))
        }
        _ => bail!("该操作不属于历史更新"),
    }
}
