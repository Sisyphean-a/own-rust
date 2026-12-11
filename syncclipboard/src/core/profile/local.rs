use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use crate::core::hash;

use super::group::{
    collect_top_level, compute_group_hash, extract_group_archive_next_to,
    verify_group_transfer_archive,
};
use super::{Profile, combine_file_hash, file_name_string};

#[derive(Clone, Debug, Default)]
pub struct LocalizedData {
    pub text: String,
    pub file_paths: Vec<PathBuf>,
}

impl Profile {
    /// 已由当前 profile 计算且依赖字段完整的哈希；可跳过重复读取内容。
    ///
    /// 哈希在构造或 `ensure_hash` 时按内容计算，后续 `to_dto`、`persist`
    /// 与上传准备属于同一份快照，不需要重新读取文件。内容完整性仍由
    /// `is_local_data_valid` 与 `prepare_transfer_data` 校验。
    fn settled_hash(&self) -> Option<&str> {
        match self {
            Self::Text(profile) => {
                let hash = profile.hash.as_deref()?;
                profile.size?;
                if profile.has_data
                    && profile.full_text.is_none()
                    && profile.transfer_data_hash.is_none()
                {
                    return None;
                }
                Some(hash)
            }
            Self::File(profile) | Self::Image(profile) => {
                let hash = profile.hash.as_deref()?;
                profile.content_hash.as_ref()?;
                profile.size?;
                Some(hash)
            }
            Self::Group(profile) => {
                let hash = profile.hash.as_deref()?;
                profile.size?;
                Some(hash)
            }
        }
    }

    pub async fn ensure_hash(&mut self) -> Result<String> {
        if let Some(hash) = self.settled_hash() {
            return Ok(hash.to_string());
        }
        match self {
            Self::Text(profile) => {
                if let Some(full_text) = &profile.full_text {
                    let value = hash::sha256_text_upper(full_text);
                    profile.hash = Some(value.clone());
                    return Ok(value);
                }
                if !profile.has_data {
                    let value = hash::sha256_text_upper(&profile.text);
                    profile.hash = Some(value.clone());
                    return Ok(value);
                }
                if let Some(path) = &profile.transfer_path
                    && path.is_file()
                {
                    let value = hash::sha256_file_upper(path).await?;
                    profile.hash = Some(value.clone());
                    profile.transfer_data_hash = Some(value.clone());
                    return Ok(value);
                }
                profile
                    .hash
                    .clone()
                    .ok_or_else(|| anyhow!("文本 profile 缺少可校验的数据"))
            }
            Self::File(profile) | Self::Image(profile) => {
                if let Some(path) = &profile.path
                    && path.is_file()
                {
                    let content = hash::sha256_file_upper(path).await?;
                    let value = combine_file_hash(&profile.name, &content)?;
                    profile.content_hash = Some(content);
                    profile.hash = Some(value.clone());
                    profile.size = Some(tokio::fs::metadata(path).await?.len() as i64);
                    return Ok(value);
                }
                profile
                    .hash
                    .clone()
                    .ok_or_else(|| anyhow!("文件 profile 缺少可校验的数据"))
            }
            Self::Group(profile) => {
                if let Some(files) = &profile.files
                    && files.iter().all(|path| path.exists())
                {
                    let files = files.clone();
                    let filter = profile.filter.clone();
                    let (value, size) =
                        tokio::task::spawn_blocking(move || compute_group_hash(&files, &filter))
                            .await
                            .context("多文件哈希任务失败")??;
                    profile.size = Some(size);
                    profile.hash = Some(value.clone());
                    return Ok(value);
                }
                profile
                    .hash
                    .clone()
                    .ok_or_else(|| anyhow!("多文件 profile 缺少可校验的数据"))
            }
        }
    }

    pub async fn ensure_size(&mut self) -> Result<i64> {
        if let Some(size) = self.size() {
            return Ok(size);
        }
        match self {
            Self::Text(profile) => {
                let size = if let Some(full_text) = &profile.full_text {
                    full_text.encode_utf16().count() as i64
                } else if profile.has_data {
                    if let Some(path) = &profile.transfer_path {
                        let text = tokio::fs::read_to_string(path).await?;
                        text.encode_utf16().count() as i64
                    } else {
                        profile.text.encode_utf16().count() as i64
                    }
                } else {
                    profile.text.encode_utf16().count() as i64
                };
                profile.size = Some(size);
                Ok(size)
            }
            Self::File(profile) | Self::Image(profile) => {
                let size = if let Some(path) = &profile.path {
                    tokio::fs::metadata(path).await?.len() as i64
                } else {
                    0
                };
                profile.size = Some(size);
                Ok(size)
            }
            Self::Group(profile) => {
                let size = if let Some(files) = &profile.files {
                    let files = files.clone();
                    let filter = profile.filter.clone();
                    tokio::task::spawn_blocking(move || {
                        compute_group_hash(&files, &filter).map(|(_, size)| size)
                    })
                    .await
                    .context("多文件大小任务失败")??
                } else {
                    0
                };
                profile.size = Some(size);
                Ok(size)
            }
        }
    }

    pub async fn is_local_data_valid(&mut self, quick: bool) -> Result<bool> {
        match self {
            Self::Text(profile) => {
                if quick {
                    return Ok(profile.full_text.is_some()
                        || !profile.has_data
                        || profile
                            .transfer_path
                            .as_deref()
                            .map(Path::is_file)
                            .unwrap_or(false));
                }
                if let Some(full_text) = &profile.full_text {
                    let actual = hash::sha256_text_upper(full_text);
                    if let Some(expected) = &profile.hash
                        && !expected.eq_ignore_ascii_case(&actual)
                    {
                        return Ok(false);
                    }
                    profile.hash = Some(actual.clone());
                    if profile.has_data {
                        profile.transfer_data_hash = Some(actual);
                    }
                    return Ok(true);
                }
                if let Some(path) = &profile.transfer_path
                    && path.is_file()
                {
                    let actual = hash::sha256_file_upper(path).await?;
                    if let Some(expected) = &profile.hash
                        && !expected.eq_ignore_ascii_case(&actual)
                    {
                        return Ok(false);
                    }
                    profile.hash = Some(actual.clone());
                    profile.transfer_data_hash = Some(actual);
                    return Ok(true);
                }
                if !profile.has_data {
                    let actual = hash::sha256_text_upper(&profile.text);
                    if let Some(expected) = &profile.hash
                        && !expected.eq_ignore_ascii_case(&actual)
                    {
                        return Ok(false);
                    }
                    profile.hash = Some(actual);
                    return Ok(true);
                }
                Ok(false)
            }
            Self::File(profile) | Self::Image(profile) => {
                let Some(path) = &profile.path else {
                    return Ok(false);
                };
                if !path.is_file() {
                    return Ok(false);
                }
                if quick {
                    return Ok(true);
                }
                let content = hash::sha256_file_upper(path).await?;
                let actual = combine_file_hash(&profile.name, &content)?;
                if let Some(expected) = &profile.hash
                    && !expected.eq_ignore_ascii_case(&actual)
                {
                    return Ok(false);
                }
                profile.hash = Some(actual);
                profile.content_hash = Some(content);
                profile.size = Some(tokio::fs::metadata(path).await?.len() as i64);
                Ok(true)
            }
            Self::Group(profile) => {
                let Some(files) = &profile.files else {
                    return Ok(false);
                };
                if files.is_empty() || !files.iter().all(|path| path.exists()) {
                    return Ok(false);
                }
                if quick {
                    return Ok(true);
                }
                let Some(expected) = profile.hash.clone() else {
                    return Ok(true);
                };
                let files = files.clone();
                let filter = profile.filter.clone();
                let (actual, size) =
                    tokio::task::spawn_blocking(move || compute_group_hash(&files, &filter))
                        .await
                        .context("多文件校验任务失败")??;
                profile.size = Some(size);
                Ok(actual.eq_ignore_ascii_case(&expected))
            }
        }
    }

    /// 尝试准备可供本地使用（不校验内容完整性）的数据。
    pub async fn try_localize(&mut self, clear_invalid: bool) -> Result<bool> {
        if self.is_local_data_valid(false).await? {
            return Ok(true);
        }
        match self {
            Self::Text(profile) => {
                if clear_invalid {
                    profile.transfer_name = profile
                        .transfer_name
                        .clone()
                        .or_else(|| profile.transfer_path.as_deref().map(file_name_string));
                    profile.transfer_path = None;
                }
                Ok(false)
            }
            Self::File(profile) | Self::Image(profile) => {
                if clear_invalid {
                    profile.path = None;
                }
                Ok(false)
            }
            Self::Group(profile) => {
                let Some(path) = profile.transfer_path.clone() else {
                    if clear_invalid {
                        profile.files = None;
                    }
                    return Ok(false);
                };
                if !path.is_file() {
                    if clear_invalid {
                        profile.files = None;
                    }
                    return Ok(false);
                }
                let expected = profile.hash.clone();
                if let Some(expected) = &expected
                    && !verify_group_transfer_archive(&path, expected).await?
                {
                    if clear_invalid {
                        profile.files = None;
                    }
                    return Ok(false);
                }
                let directory = extract_group_archive_next_to(&path).await?;
                let directory_for_task = directory.clone();
                let files = match tokio::task::spawn_blocking(move || {
                    collect_top_level(&directory_for_task)
                })
                .await
                .context("多文件解压任务失败")
                {
                    Ok(Ok(files)) => files,
                    Ok(Err(error)) => {
                        let _ = tokio::fs::remove_dir_all(&directory).await;
                        return Err(error);
                    }
                    Err(error) => {
                        let _ = tokio::fs::remove_dir_all(&directory).await;
                        return Err(error);
                    }
                };
                if files.is_empty() {
                    let _ = tokio::fs::remove_dir_all(&directory).await;
                    if clear_invalid {
                        profile.files = None;
                    }
                    return Ok(false);
                }
                profile.files = Some(files);
                Ok(true)
            }
        }
    }

    /// 把 profile 还原为可直接写入剪贴板的内容。
    pub async fn localize(&mut self) -> Result<LocalizedData> {
        match self {
            Self::Text(profile) => {
                let text = if let Some(full_text) = &profile.full_text {
                    full_text.clone()
                } else if profile.has_data {
                    let path = profile
                        .transfer_path
                        .as_ref()
                        .ok_or_else(|| anyhow!("文本 profile 缺少传输数据"))?;
                    tokio::fs::read_to_string(path).await?
                } else {
                    profile.text.clone()
                };
                Ok(LocalizedData {
                    text,
                    file_paths: Vec::new(),
                })
            }
            Self::File(profile) | Self::Image(profile) => {
                let path = profile
                    .path
                    .clone()
                    .ok_or_else(|| anyhow!("文件 profile 缺少本地数据"))?;
                Ok(LocalizedData {
                    text: path.to_string_lossy().to_string(),
                    file_paths: vec![path],
                })
            }
            Self::Group(profile) => {
                let files = profile
                    .files
                    .clone()
                    .ok_or_else(|| anyhow!("多文件 profile 缺少本地数据"))?;
                Ok(LocalizedData {
                    text: files
                        .iter()
                        .map(|path| path.to_string_lossy().to_string())
                        .collect::<Vec<_>>()
                        .join("\n"),
                    file_paths: files,
                })
            }
        }
    }

    /// 读取文本全文（用于通知或显示）。
    pub async fn read_full_text(&mut self) -> Result<String> {
        match self {
            Self::Text(profile) => {
                if let Some(full_text) = &profile.full_text {
                    return Ok(full_text.clone());
                }
                if !profile.has_data {
                    return Ok(profile.text.clone());
                }
                let path = profile
                    .transfer_path
                    .as_ref()
                    .ok_or_else(|| anyhow!("文本 profile 缺少传输数据"))?;
                Ok(tokio::fs::read_to_string(path).await?)
            }
            _ => Ok(self.localize().await?.text),
        }
    }
}
