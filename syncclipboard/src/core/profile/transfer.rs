use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

use crate::core::hash;
use crate::core::model::{FileHashInfo, ProfileType, normalize_sha256};

use super::group::{
    collect_top_level, compute_group_hash_from_paths, create_group_archive,
    extract_group_archive_next_to, validate_group_archive_path, verify_group_transfer_archive,
};
use super::{Profile, combine_file_hash, file_name_string, is_root_directory, working_dir};

impl Profile {
    /// 计算接收传输文件时应保存的完整路径。
    pub async fn get_transfer_data_save_path(
        &self,
        persistent_dir: &Path,
    ) -> Result<Option<PathBuf>> {
        let Some(profile_hash) = self.hash() else {
            return Ok(None);
        };
        let working_dir = working_dir(persistent_dir, self.profile_type(), profile_hash);
        let path = match self {
            Self::Text(profile) => {
                if !profile.has_data {
                    return Ok(None);
                }
                let name = profile
                    .transfer_name
                    .clone()
                    .or_else(|| profile.transfer_path.as_deref().map(file_name_string))
                    .unwrap_or_else(|| format!("Text_{}.txt", hash::time_based_file_name()));
                Some(working_dir.join(name))
            }
            Self::File(profile) | Self::Image(profile) => Some(working_dir.join(&profile.name)),
            Self::Group(profile) => {
                let name = profile
                    .transfer_name
                    .clone()
                    .unwrap_or_else(|| format!("File_{}.zip", hash::time_based_file_name()));
                Some(working_dir.join(name))
            }
        };
        Ok(path)
    }

    /// 准备上传/当前内容所需的传输数据。无传输数据时返回 `None`。
    pub async fn prepare_transfer_data(
        &mut self,
        persistent_dir: &Path,
    ) -> Result<Option<FileHashInfo>> {
        let profile_hash = self.ensure_hash().await?;
        match self {
            Self::Text(profile) => {
                if !profile.has_data {
                    let actual = hash::sha256_text_upper(&profile.text);
                    if !actual.eq_ignore_ascii_case(&profile_hash) {
                        bail!("文本 profile 哈希不匹配");
                    }
                    profile.transfer_data_hash = None;
                    return Ok(None);
                }

                if profile
                    .transfer_path
                    .as_deref()
                    .map(Path::is_file)
                    .unwrap_or(false)
                {
                    let path = profile.transfer_path.clone().unwrap();
                    let actual = hash::sha256_file_upper(&path).await?;
                    if !actual.eq_ignore_ascii_case(&profile_hash) {
                        bail!("文本传输数据哈希不匹配");
                    }
                    profile.transfer_data_hash = Some(actual.clone());
                    return Ok(Some(FileHashInfo::new(path, actual)));
                }

                let Some(full_text) = &profile.full_text else {
                    bail!("文本 profile 缺少传输数据");
                };
                let working_dir = working_dir(persistent_dir, ProfileType::Text, &profile_hash);
                tokio::fs::create_dir_all(&working_dir).await?;
                let name = profile
                    .transfer_name
                    .clone()
                    .unwrap_or_else(|| format!("Text_{}.txt", hash::time_based_file_name()));
                let path = working_dir.join(name);
                tokio::fs::write(&path, full_text.as_bytes()).await?;
                profile.transfer_path = Some(path.clone());
                profile.transfer_name = path
                    .file_name()
                    .map(|value| value.to_string_lossy().to_string());
                profile.transfer_data_hash = Some(profile_hash.clone());
                Ok(Some(FileHashInfo::new(path, profile_hash)))
            }
            Self::File(profile) | Self::Image(profile) => {
                let path = profile
                    .path
                    .clone()
                    .ok_or_else(|| anyhow!("文件 profile 缺少传输数据"))?;
                let content = hash::sha256_file_upper(&path).await?;
                let actual = combine_file_hash(&profile.name, &content)?;
                if !actual.eq_ignore_ascii_case(&profile_hash) {
                    bail!("文件传输数据哈希不匹配");
                }
                profile.content_hash = Some(content.clone());
                profile.size = Some(tokio::fs::metadata(&path).await?.len() as i64);
                Ok(Some(FileHashInfo::new(path, content)))
            }
            Self::Group(profile) => {
                if let Some(path) = profile.transfer_path.clone()
                    && path.is_file()
                    && let Ok(true) = verify_group_transfer_archive(&path, &profile_hash).await
                {
                    if let Some(hash) = &profile.transfer_data_hash {
                        return Ok(Some(FileHashInfo::new(path, hash.clone())));
                    }
                    let content = hash::sha256_file_upper(&path).await?;
                    profile.transfer_data_hash = Some(content.clone());
                    return Ok(Some(FileHashInfo::new(path, content)));
                }

                let files = profile
                    .files
                    .clone()
                    .ok_or_else(|| anyhow!("多文件 profile 缺少本地数据"))?;
                let working_dir = working_dir(persistent_dir, ProfileType::Group, &profile_hash);
                tokio::fs::create_dir_all(&working_dir).await?;
                let name = profile
                    .transfer_name
                    .clone()
                    .unwrap_or_else(|| format!("File_{}.zip", hash::time_based_file_name()));
                let path = working_dir.join(&name);
                let temp = path.with_extension(format!(
                    "{}.tmp",
                    path.extension()
                        .and_then(|value| value.to_str())
                        .unwrap_or_default()
                ));
                let expected = profile_hash.clone();
                let temp_for_task = temp.clone();
                let filter = profile.filter.clone();
                let result = tokio::task::spawn_blocking(move || {
                    create_group_archive(&files, &temp_for_task, &filter, Some(&expected))
                })
                .await
                .context("多文件归档任务失败")?;
                if let Err(error) = result {
                    let _ = tokio::fs::remove_file(&temp).await;
                    return Err(error);
                }
                tokio::fs::rename(&temp, &path).await?;
                let content = hash::sha256_file_upper(&path).await?;
                profile.transfer_path = Some(path.clone());
                profile.transfer_name = Some(name);
                profile.transfer_data_hash = Some(content.clone());
                Ok(Some(FileHashInfo::new(path, content)))
            }
        }
    }

    /// 绑定已下载/已上传的传输数据并验证 profile 语义。返回多文件解压目录。
    pub async fn set_transfer_data(
        &mut self,
        file: &FileHashInfo,
        verify: bool,
    ) -> Result<Option<PathBuf>> {
        if !file.path.is_file() {
            bail!("传输数据不存在: {}", file.path.display());
        }
        let provided_hash = normalize_sha256(Some(&file.hash)).map_err(anyhow::Error::msg)?;

        match self {
            Self::Text(profile) => {
                let content = match provided_hash {
                    Some(value) => value,
                    None if verify => hash::sha256_file_upper(&file.path).await?,
                    None => String::new(),
                };
                if verify
                    && let Some(expected) = &profile.hash
                    && !expected.eq_ignore_ascii_case(&content)
                {
                    bail!("文本传输数据与 profile 哈希不匹配");
                }
                if !content.is_empty() {
                    profile.hash.get_or_insert_with(|| content.clone());
                    profile.transfer_data_hash = Some(content);
                }
                profile.transfer_name = file
                    .path
                    .file_name()
                    .map(|value| value.to_string_lossy().to_string());
                profile.transfer_path = Some(file.path.clone());
                profile.has_data = true;
                Ok(None)
            }
            Self::File(profile) | Self::Image(profile) => {
                let content = match provided_hash {
                    Some(value) => value,
                    None if verify => hash::sha256_file_upper(&file.path).await?,
                    None => String::new(),
                };
                let name = file
                    .path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .ok_or_else(|| anyhow!("传输数据文件名无效"))?
                    .to_string();
                if !content.is_empty() {
                    let actual = combine_file_hash(&name, &content)?;
                    if verify
                        && let Some(expected) = &profile.hash
                        && !expected.eq_ignore_ascii_case(&actual)
                    {
                        bail!("文件传输数据与 profile 哈希不匹配");
                    }
                    profile.hash.get_or_insert(actual);
                    profile.content_hash = Some(content);
                }
                profile.name = name;
                profile.path = Some(file.path.clone());
                profile.size = Some(tokio::fs::metadata(&file.path).await?.len() as i64);
                Ok(None)
            }
            Self::Group(profile) => {
                let content = match provided_hash {
                    Some(value) => value,
                    None if verify => hash::sha256_file_upper(&file.path).await?,
                    None => String::new(),
                };
                let mut extract_dir = None;
                if verify {
                    if let Some(expected) = &profile.hash
                        && !verify_group_transfer_archive(&file.path, expected).await?
                    {
                        bail!("多文件传输数据与 profile 哈希不匹配");
                    }
                    let directory = extract_group_archive_next_to(&file.path).await?;
                    let top_level = directory.clone();
                    let files = tokio::task::spawn_blocking(move || collect_top_level(&top_level))
                        .await
                        .context("多文件解压任务失败")??;
                    if files.is_empty() {
                        let _ = tokio::fs::remove_dir_all(&directory).await;
                        bail!("多文件传输数据为空");
                    }
                    let names = files
                        .iter()
                        .map(|path| {
                            if is_root_directory(path) {
                                path.to_string_lossy().to_string()
                            } else {
                                file_name_string(path)
                            }
                        })
                        .collect::<Vec<_>>();
                    let (actual, size) = compute_group_hash_from_paths(files.clone()).await?;
                    if let Some(expected) = &profile.hash
                        && !actual.eq_ignore_ascii_case(expected)
                    {
                        let _ = tokio::fs::remove_dir_all(&directory).await;
                        bail!("多文件数据与 profile 哈希不匹配");
                    }
                    profile.hash = Some(actual);
                    profile.size = Some(size);
                    if profile.names.is_empty() {
                        profile.names = names;
                    }
                    profile.files = Some(files);
                    profile.transfer_data_hash = Some(content);
                    profile.transfer_name = file
                        .path
                        .file_name()
                        .map(|value| value.to_string_lossy().to_string());
                    profile.transfer_path = Some(file.path.clone());
                    extract_dir = Some(directory);
                } else {
                    validate_group_archive_path(&file.path)?;
                    profile.transfer_data_hash = if content.is_empty() {
                        None
                    } else {
                        Some(content)
                    };
                    profile.transfer_name = file
                        .path
                        .file_name()
                        .map(|value| value.to_string_lossy().to_string());
                    profile.transfer_path = Some(file.path.clone());
                }
                Ok(extract_dir)
            }
        }
    }

    /// 将接收到的传输数据移动到 profile 工作目录。
    pub async fn set_and_move_transfer_data(
        &mut self,
        persistent_dir: &Path,
        file: &FileHashInfo,
        verify: bool,
    ) -> Result<()> {
        let extract_dir = self.set_transfer_data(file, verify).await?;
        let Some(profile_hash) = self.hash().map(|value| value.to_string()) else {
            return Ok(());
        };
        let working = working_dir(persistent_dir, self.profile_type(), &profile_hash);
        tokio::fs::create_dir_all(&working).await?;

        let current_path = match self {
            Self::Text(profile) => profile.transfer_path.clone(),
            Self::File(profile) | Self::Image(profile) => profile.path.clone(),
            Self::Group(profile) => profile.transfer_path.clone(),
        };
        let Some(current_path) = current_path else {
            return Ok(());
        };
        let target_path = working.join(
            current_path
                .file_name()
                .ok_or_else(|| anyhow!("传输数据文件名无效"))?,
        );
        if current_path != target_path && current_path.is_file() {
            tokio::fs::rename(&current_path, &target_path).await?;
        }
        match self {
            Self::Text(profile) => profile.transfer_path = Some(target_path),
            Self::File(profile) | Self::Image(profile) => profile.path = Some(target_path),
            Self::Group(profile) => profile.transfer_path = Some(target_path),
        }

        if let Some(extract_dir) = extract_dir
            && let Self::Group(profile) = self
        {
            let target_dir_name = extract_dir
                .file_name()
                .ok_or_else(|| anyhow!("解压目录名无效"))?;
            let target_dir = working.join(target_dir_name);
            if extract_dir != target_dir {
                match tokio::fs::rename(&extract_dir, &target_dir).await {
                    Ok(()) => {
                        if let Some(files) = &mut profile.files {
                            let remapped: Vec<PathBuf> = files
                                .iter()
                                .map(|path| {
                                    path.strip_prefix(&extract_dir)
                                        .map(|relative| target_dir.join(relative))
                                        .unwrap_or_else(|_| path.clone())
                                })
                                .collect();
                            *files = remapped;
                        }
                    }
                    Err(error) => {
                        let _ = tokio::fs::remove_dir_all(&extract_dir).await;
                        return Err(error.into());
                    }
                }
            }
        }
        Ok(())
    }
}
