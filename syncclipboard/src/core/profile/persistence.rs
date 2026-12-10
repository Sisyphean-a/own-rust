use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use crate::core::filter::FileFilterConfig;
use crate::core::hash;
use crate::core::model::{ProfilePersistentInfo, ProfileType};

use super::{
    FileProfile, GroupProfile, Profile, TextProfile, file_name_string, split_group_names,
    trim_trailing_separators,
};

impl Profile {
    /// 从持久化信息构造，路径按工作目录解析。
    pub fn from_persistent(info: &ProfilePersistentInfo, persistent_dir: &Path) -> Result<Self> {
        let working_dir = working_dir(persistent_dir, info.profile_type, &info.hash);
        let transfer_path = info
            .transfer_data_file
            .as_deref()
            .map(|value| resolve_stored_path(&working_dir, value));
        match info.profile_type {
            ProfileType::Text => {
                let file_paths: Vec<PathBuf> = info
                    .file_paths
                    .iter()
                    .map(|value| resolve_stored_path(&working_dir, value))
                    .collect();
                let transfer_path = transfer_path.or_else(|| file_paths.first().cloned());
                let has_data =
                    transfer_path.is_some() || info.size > info.text.encode_utf16().count() as i64;
                Ok(Self::Text(TextProfile {
                    text: info.text.clone(),
                    full_text: None,
                    transfer_path,
                    transfer_name: info.transfer_data_file.as_deref().map(file_name_string),
                    hash: non_empty(&info.hash),
                    transfer_data_hash: if info.transfer_data_file.is_some() {
                        info.transfer_data_hash.clone()
                    } else {
                        None
                    },
                    size: Some(info.size),
                    has_data,
                }))
            }
            ProfileType::File | ProfileType::Image => {
                let path = info
                    .file_paths
                    .first()
                    .map(|value| resolve_stored_path(&working_dir, value))
                    .or(transfer_path);
                let profile = FileProfile {
                    profile_type: info.profile_type,
                    name: info.text.clone(),
                    path,
                    hash: non_empty(&info.hash),
                    content_hash: info.transfer_data_hash.clone(),
                    size: Some(info.size),
                };
                Ok(if info.profile_type == ProfileType::Image {
                    Self::Image(profile)
                } else {
                    Self::File(profile)
                })
            }
            ProfileType::Group => {
                let files = if info.file_paths.is_empty() {
                    None
                } else {
                    Some(
                        info.file_paths
                            .iter()
                            .map(|value| resolve_stored_path(&working_dir, value))
                            .collect(),
                    )
                };
                let transfer_name = info.transfer_data_file.as_deref().map(file_name_string);
                let transfer_data_hash = if transfer_path.is_some() {
                    info.transfer_data_hash.clone()
                } else {
                    None
                };
                Ok(Self::Group(GroupProfile {
                    files,
                    names: split_group_names(&info.text),
                    transfer_path,
                    transfer_name,
                    hash: non_empty(&info.hash),
                    transfer_data_hash,
                    size: Some(info.size),
                    filter: FileFilterConfig::default(),
                }))
            }
            other => Err(anyhow!("不支持的持久化类型: {other}")),
        }
    }

    /// 生成本地持久化所需的相对路径与元数据，不创建多文件归档。
    pub async fn persist(&mut self, persistent_dir: &Path) -> Result<ProfilePersistentInfo> {
        let profile_hash = self.ensure_hash().await?;
        let size = self.ensure_size().await?;
        let working_dir = working_dir(persistent_dir, self.profile_type(), &profile_hash);
        tokio::fs::create_dir_all(&working_dir).await.ok();

        match self {
            Self::Text(profile) => {
                if profile.has_data {
                    let path = match &profile.transfer_path {
                        Some(path) if path.is_file() => Some(path.clone()),
                        _ => {
                            if let Some(full_text) = &profile.full_text {
                                let name = profile.transfer_name.clone().unwrap_or_else(|| {
                                    format!("Text_{}.txt", hash::time_based_file_name())
                                });
                                let path = working_dir.join(&name);
                                tokio::fs::write(&path, full_text.as_bytes()).await?;
                                profile.transfer_path = Some(path.clone());
                                profile.transfer_name = Some(name);
                                Some(path)
                            } else {
                                None
                            }
                        }
                    };
                    if path.is_some() {
                        profile.transfer_data_hash = Some(profile_hash.clone());
                    } else {
                        profile.transfer_data_hash = None;
                    }
                }
                let transfer_stored = profile
                    .transfer_path
                    .as_deref()
                    .map(|path| stored_path(&working_dir, path));
                let file_paths = transfer_stored.iter().cloned().collect();
                Ok(ProfilePersistentInfo {
                    profile_type: ProfileType::Text,
                    text: profile.text.clone(),
                    size,
                    hash: profile_hash,
                    transfer_data_file: transfer_stored,
                    transfer_data_hash: profile.transfer_data_hash.clone(),
                    file_paths,
                })
            }
            Self::File(profile) | Self::Image(profile) => {
                let path = profile
                    .path
                    .as_ref()
                    .ok_or_else(|| anyhow!("文件 profile 没有本地数据，无法持久化"))?;
                let content = match profile.content_hash.clone() {
                    Some(content) => content,
                    None => {
                        let content = hash::sha256_file_upper(path).await?;
                        profile.content_hash = Some(content.clone());
                        content
                    }
                };
                let stored = stored_path(&working_dir, path);
                Ok(ProfilePersistentInfo {
                    profile_type: profile.profile_type,
                    text: profile.name.clone(),
                    size,
                    hash: profile_hash,
                    transfer_data_file: Some(stored.clone()),
                    transfer_data_hash: Some(content),
                    file_paths: vec![stored],
                })
            }
            Self::Group(profile) => {
                if let Some(path) = &profile.transfer_path
                    && !path.is_file()
                {
                    profile.transfer_path = None;
                    profile.transfer_name = None;
                    profile.transfer_data_hash = None;
                }
                if let Some(files) = &profile.files
                    && files.iter().any(|path| !path.exists())
                {
                    profile.files = None;
                }
                backup_filtered_group_files(profile, &working_dir).await?;
                let file_paths = profile
                    .files
                    .as_ref()
                    .map(|files| {
                        files
                            .iter()
                            .map(|path| stored_path(&working_dir, path))
                            .collect()
                    })
                    .unwrap_or_default();
                let transfer_stored = profile
                    .transfer_path
                    .as_deref()
                    .map(|path| stored_path(&working_dir, path));
                Ok(ProfilePersistentInfo {
                    profile_type: ProfileType::Group,
                    text: profile.names.join("\n"),
                    size,
                    hash: profile_hash,
                    transfer_data_file: transfer_stored,
                    transfer_data_hash: if profile.transfer_path.is_some() {
                        profile.transfer_data_hash.clone()
                    } else {
                        None
                    },
                    file_paths,
                })
            }
        }
    }
}

pub fn working_dir(
    persistent_dir: &Path,
    profile_type: ProfileType,
    profile_hash: &str,
) -> PathBuf {
    persistent_dir.join(format!("{}_{}", profile_type, profile_hash))
}

fn non_empty(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn resolve_stored_path(working_dir: &Path, stored: &str) -> PathBuf {
    let path = Path::new(stored);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        working_dir.join(path)
    }
}

fn stored_path(working_dir: &Path, path: &Path) -> String {
    match path.strip_prefix(working_dir) {
        Ok(relative) => relative.to_string_lossy().to_string(),
        Err(_) => path.to_string_lossy().to_string(),
    }
}

/// 当过滤规则丢弃目录内文件时，把保留的文件复制到工作目录，
/// 保证之后重建 profile 时哈希仍与原始归档一致。
async fn backup_filtered_group_files(profile: &mut GroupProfile, working_dir: &Path) -> Result<()> {
    if profile.filter.mode == crate::core::filter::FileFilterMode::Disabled {
        return Ok(());
    }
    let Some(files) = profile.files.clone() else {
        return Ok(());
    };
    let needs_backup = files.iter().all(|path| path.exists())
        && files.iter().any(|path| {
            path.is_dir()
                && path
                    .strip_prefix(working_dir)
                    .map(|_| false)
                    .unwrap_or_else(|_| directory_has_filtered_files(path, &profile.filter))
        });
    if !needs_backup {
        return Ok(());
    }

    let working = working_dir.to_path_buf();
    let filter = profile.filter.clone();
    let files_for_task = files.clone();
    let new_files = tokio::task::spawn_blocking(move || -> Result<Vec<PathBuf>> {
        let target_root = working.join("filtered_files");
        if target_root.exists() {
            fs::remove_dir_all(&target_root)?;
        }
        fs::create_dir_all(&target_root)?;
        let mut result = Vec::new();
        for path in files_for_task {
            if path.is_dir() {
                let name = file_name_string(trim_trailing_separators(&path));
                if name.is_empty() {
                    continue;
                }
                let target = target_root.join(&name);
                copy_directory_filtered(&path, &target, &filter)?;
                result.push(target);
            } else if path.is_file() {
                let name = file_name_string(&path);
                if name.is_empty() || !filter.is_file_available(&name) {
                    continue;
                }
                let target = target_root.join(&name);
                fs::copy(&path, &target)?;
                result.push(target);
            }
        }
        Ok(result)
    })
    .await
    .context("备份过滤后的多文件失败")??;
    if !new_files.is_empty() {
        profile.files = Some(new_files);
    }
    Ok(())
}

fn directory_has_filtered_files(directory: &Path, filter: &FileFilterConfig) -> bool {
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if directory_has_filtered_files(&path, filter) {
                return true;
            }
        } else if let Some(name) = path.file_name().and_then(|value| value.to_str())
            && !filter.is_file_available(name)
        {
            return true;
        }
    }
    false
}

fn copy_directory_filtered(source: &Path, target: &Path, filter: &FileFilterConfig) -> Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_directory_filtered(&path, &target.join(entry.file_name()), filter)?;
        } else if file_type.is_file() {
            let name = entry.file_name();
            let name_text = name.to_string_lossy();
            if filter.is_file_available(&name_text) {
                fs::copy(&path, target.join(&name))?;
            }
        }
    }
    Ok(())
}
