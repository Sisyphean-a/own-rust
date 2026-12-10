//! 剪贴板内容的本地模型与传输数据语义。
//!
//! 实现对齐官方 `SyncClipboard.Shared.Profiles`：文本阈值、文件组合哈希、
//! 多文件目录归档与校验规则都按官方行为实现。

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::core::filter::FileFilterConfig;
use crate::core::hash;
use crate::core::model::{
    FileHashInfo, ProfileDto, ProfilePersistentInfo, ProfileType, normalize_sha256,
};

/// 官方文本附加文件阈值：10240 个 UTF-16 码元。
pub const TEXT_TRANSFER_THRESHOLD: usize = 10240;

#[derive(Clone, Debug)]
pub struct TextProfile {
    pub text: String,
    pub full_text: Option<String>,
    pub transfer_path: Option<PathBuf>,
    pub transfer_name: Option<String>,
    pub hash: Option<String>,
    pub transfer_data_hash: Option<String>,
    pub size: Option<i64>,
    pub has_data: bool,
}

#[derive(Clone, Debug)]
pub struct FileProfile {
    pub profile_type: ProfileType,
    pub name: String,
    pub path: Option<PathBuf>,
    pub hash: Option<String>,
    pub content_hash: Option<String>,
    pub size: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct GroupProfile {
    pub files: Option<Vec<PathBuf>>,
    pub names: Vec<String>,
    pub transfer_path: Option<PathBuf>,
    pub transfer_name: Option<String>,
    pub hash: Option<String>,
    pub transfer_data_hash: Option<String>,
    pub size: Option<i64>,
    /// 本地创建时应用的过滤规则；从远端/持久化恢复的归档已按规则过滤。
    pub filter: FileFilterConfig,
}

#[derive(Clone, Debug)]
pub enum Profile {
    Text(TextProfile),
    File(FileProfile),
    Image(FileProfile),
    Group(GroupProfile),
}

#[derive(Clone, Debug, Default)]
pub struct LocalizedData {
    pub text: String,
    pub file_paths: Vec<PathBuf>,
}

impl Profile {
    pub fn from_text(text: impl Into<String>) -> Self {
        let text = text.into();
        let size = text.encode_utf16().count();
        let has_data = size > TEXT_TRANSFER_THRESHOLD;
        let (prefix, full_text) = if has_data {
            (utf16_prefix(&text, TEXT_TRANSFER_THRESHOLD), Some(text))
        } else {
            (text, None)
        };
        let profile_hash = full_text
            .as_deref()
            .map(hash::sha256_text_upper)
            .unwrap_or_else(|| hash::sha256_text_upper(&prefix));
        Self::Text(TextProfile {
            text: prefix,
            full_text,
            transfer_path: None,
            transfer_name: None,
            hash: Some(profile_hash),
            transfer_data_hash: None,
            size: Some(size as i64),
            has_data,
        })
    }

    pub async fn from_local_file(
        path: impl Into<PathBuf>,
        profile_type: ProfileType,
    ) -> Result<Self> {
        let path = path.into();
        let metadata = tokio::fs::metadata(&path)
            .await
            .with_context(|| format!("无法读取文件 {}", path.display()))?;
        if !metadata.is_file() {
            bail!("不是普通文件: {}", path.display());
        }
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| anyhow!("文件名无效: {}", path.display()))?
            .to_string();
        let content_hash = hash::sha256_file_upper(&path).await?;
        let profile_hash = combine_file_hash(&name, &content_hash)?;
        let profile_type = if profile_type == ProfileType::File && hash::is_image_extension(&name) {
            ProfileType::Image
        } else {
            profile_type
        };
        let profile = FileProfile {
            profile_type,
            name,
            path: Some(path),
            hash: Some(profile_hash),
            content_hash: Some(content_hash),
            size: Some(metadata.len() as i64),
        };
        Ok(match profile_type {
            ProfileType::Image => Self::Image(profile),
            _ => Self::File(profile),
        })
    }

    pub async fn from_local_group(files: Vec<PathBuf>, filter: FileFilterConfig) -> Result<Self> {
        if files.is_empty() {
            bail!("多文件组不能为空");
        }
        let files: Vec<PathBuf> = files
            .into_iter()
            .map(|path| {
                std::path::absolute(&path)
                    .map(|value| trim_trailing_separators(&value))
                    .unwrap_or(path)
            })
            .filter(|path| path.is_dir() || filter.is_file_available(&file_name_of(path)))
            .collect();
        if files.is_empty() {
            bail!("多文件组过滤后为空");
        }
        let names = files
            .iter()
            .map(|path| {
                if is_root_directory(path) {
                    path.to_string_lossy().to_string()
                } else {
                    file_name_of(path)
                }
            })
            .collect();
        let mut profile = GroupProfile {
            files: Some(files.clone()),
            names,
            transfer_path: None,
            transfer_name: None,
            hash: None,
            transfer_data_hash: None,
            size: None,
            filter: filter.clone(),
        };
        let files_for_hash = files.clone();
        let (profile_hash, size) =
            tokio::task::spawn_blocking(move || compute_group_hash(&files_for_hash, &filter))
                .await
                .context("多文件哈希任务失败")??;
        profile.hash = Some(profile_hash);
        profile.size = Some(size);
        Ok(Self::Group(profile))
    }

    pub fn from_dto(dto: &ProfileDto) -> Result<Self> {
        let profile_hash = if dto.hash.trim().is_empty() {
            None
        } else {
            Some(dto.hash.clone())
        };
        match dto.profile_type {
            ProfileType::Text => Ok(Self::Text(TextProfile {
                text: dto.text.clone(),
                full_text: None,
                transfer_path: None,
                transfer_name: dto.data_name.as_deref().and_then(safe_transfer_name),
                hash: profile_hash,
                transfer_data_hash: dto.transfer_data_hash.clone(),
                size: dto.size,
                has_data: dto.has_data,
            })),
            ProfileType::File | ProfileType::Image => {
                let name = dto
                    .data_name
                    .as_deref()
                    .and_then(safe_transfer_name)
                    .ok_or_else(|| anyhow!("文件 profile 的 DataName 无效"))?;
                let actual_type =
                    if dto.profile_type == ProfileType::File && hash::is_image_extension(&name) {
                        ProfileType::Image
                    } else {
                        dto.profile_type
                    };
                let profile = FileProfile {
                    profile_type: actual_type,
                    name,
                    path: None,
                    hash: profile_hash,
                    content_hash: dto.transfer_data_hash.clone(),
                    size: dto.size,
                };
                Ok(if actual_type == ProfileType::Image {
                    Self::Image(profile)
                } else {
                    Self::File(profile)
                })
            }
            ProfileType::Group => {
                let names = split_group_names(&dto.text);
                Ok(Self::Group(GroupProfile {
                    files: None,
                    names,
                    transfer_path: None,
                    transfer_name: dto.data_name.as_deref().and_then(safe_transfer_name),
                    hash: profile_hash,
                    transfer_data_hash: dto.transfer_data_hash.clone(),
                    size: dto.size,
                    filter: FileFilterConfig::default(),
                }))
            }
            other => Err(anyhow!("不支持的 profile 类型: {other}")),
        }
    }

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

    pub fn profile_type(&self) -> ProfileType {
        match self {
            Self::Text(_) => ProfileType::Text,
            Self::File(_) => ProfileType::File,
            Self::Image(_) => ProfileType::Image,
            Self::Group(_) => ProfileType::Group,
        }
    }

    pub fn hash(&self) -> Option<&str> {
        match self {
            Self::Text(profile) => profile.hash.as_deref(),
            Self::File(profile) | Self::Image(profile) => profile.hash.as_deref(),
            Self::Group(profile) => profile.hash.as_deref(),
        }
    }

    pub fn set_hash(&mut self, value: String) {
        match self {
            Self::Text(profile) => profile.hash = Some(value),
            Self::File(profile) | Self::Image(profile) => profile.hash = Some(value),
            Self::Group(profile) => profile.hash = Some(value),
        }
    }

    pub fn size(&self) -> Option<i64> {
        match self {
            Self::Text(profile) => profile.size,
            Self::File(profile) | Self::Image(profile) => profile.size,
            Self::Group(profile) => profile.size,
        }
    }

    pub fn has_transfer_data(&self) -> bool {
        match self {
            Self::Text(profile) => profile.has_data,
            Self::File(_) | Self::Image(_) | Self::Group(_) => true,
        }
    }

    pub async fn ensure_hash(&mut self) -> Result<String> {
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

    pub async fn to_dto(&mut self) -> Result<ProfileDto> {
        let profile_hash = self.ensure_hash().await?;
        let size = self.ensure_size().await?;
        let dto = match self {
            Self::Text(profile) => ProfileDto {
                profile_type: ProfileType::Text,
                hash: profile_hash,
                text: profile.text.clone(),
                has_data: profile.has_data,
                data_name: if profile.has_data {
                    profile
                        .transfer_name
                        .clone()
                        .or_else(|| profile.transfer_path.as_deref().map(file_name_string))
                } else {
                    None
                },
                transfer_data_hash: if profile.has_data {
                    profile.transfer_data_hash.clone()
                } else {
                    None
                },
                size: Some(size),
                synced_at: None,
            },
            Self::File(profile) | Self::Image(profile) => ProfileDto {
                profile_type: profile.profile_type,
                hash: profile_hash,
                text: profile.name.clone(),
                has_data: true,
                data_name: Some(profile.name.clone()),
                transfer_data_hash: profile.content_hash.clone(),
                size: Some(size),
                synced_at: None,
            },
            Self::Group(profile) => ProfileDto {
                profile_type: ProfileType::Group,
                hash: profile_hash,
                text: profile.names.join("\n"),
                has_data: true,
                data_name: profile
                    .transfer_name
                    .clone()
                    .or_else(|| profile.transfer_path.as_deref().map(file_name_string)),
                transfer_data_hash: profile.transfer_data_hash.clone(),
                size: Some(size),
                synced_at: None,
            },
        };
        Ok(dto)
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
                                file_name_of(path)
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

pub fn working_dir(
    persistent_dir: &Path,
    profile_type: ProfileType,
    profile_hash: &str,
) -> PathBuf {
    persistent_dir.join(format!("{}_{}", profile_type, profile_hash))
}

pub fn split_group_names(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToString::to_string)
        .collect()
}

pub fn combine_file_hash(name: &str, content_hash: &str) -> Result<String> {
    let normalized = hash::normalize_required_sha256(content_hash).map_err(anyhow::Error::msg)?;
    Ok(hash::sha256_text_upper(&format!("{name}|{normalized}")))
}

pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn utf16_prefix(text: &str, max_units: usize) -> String {
    let mut result = String::new();
    let mut units = 0usize;
    for character in text.chars() {
        let length = character.len_utf16();
        if units + length > max_units {
            break;
        }
        result.push(character);
        units += length;
    }
    result
}

fn non_empty(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// 只接受单段文件名，避免远端 `dataName` 造成目录穿越。
pub fn safe_transfer_name(name: &str) -> Option<String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return None;
    }
    Some(name.to_string())
}

pub fn file_name_string(path: impl AsRef<Path>) -> String {
    path.as_ref()
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn file_name_of(path: &Path) -> String {
    file_name_string(path)
}

pub fn trim_trailing_separators(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    let root = path.components().next();
    let trimmed = text.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        match root {
            Some(Component::RootDir) => PathBuf::from("/"),
            Some(Component::Prefix(prefix)) => PathBuf::from(prefix.as_os_str()),
            _ => path.to_path_buf(),
        }
    } else {
        PathBuf::from(trimmed)
    }
}

pub fn is_root_directory(path: &Path) -> bool {
    path.parent().is_none()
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

fn root_for_first_path(first: &Path) -> PathBuf {
    if first.is_dir() {
        let trimmed = trim_trailing_separators(first);
        trimmed
            .parent()
            .map(Path::to_path_buf)
            .or(Some(trimmed))
            .unwrap_or_else(|| PathBuf::from("."))
    } else {
        first
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    }
}

fn relative_entry_name(root: &Path, path: &Path, is_directory: bool) -> String {
    let relative = relative_path(root, path);
    let mut normalized = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("/");
    normalized = normalized.trim_matches('/').to_string();
    if normalized.is_empty() || normalized == "." {
        return String::new();
    }
    if is_directory {
        normalized.push('/');
    }
    normalized
}

fn relative_path(root: &Path, path: &Path) -> PathBuf {
    if let Ok(relative) = path.strip_prefix(root) {
        return relative.to_path_buf();
    }
    let root_components: Vec<_> = root.components().collect();
    let path_components: Vec<_> = path.components().collect();
    let mut common = 0usize;
    while common < root_components.len()
        && common < path_components.len()
        && root_components[common] == path_components[common]
    {
        common += 1;
    }
    let mut result = PathBuf::new();
    for _ in common..root_components.len() {
        result.push("..");
    }
    for component in &path_components[common..] {
        result.push(component.as_os_str());
    }
    result
}

#[derive(Clone, Debug)]
struct GroupEntryData {
    name: String,
    is_directory: bool,
    length: i64,
    content_hash: Option<String>,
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
                let name = file_name_of(&trim_trailing_separators(&path));
                if name.is_empty() {
                    continue;
                }
                let target = target_root.join(&name);
                copy_directory_filtered(&path, &target, &filter)?;
                result.push(target);
            } else if path.is_file() {
                let name = file_name_of(&path);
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

fn collect_group_entries(
    files: &[PathBuf],
    filter: &FileFilterConfig,
) -> Result<(Vec<GroupEntryData>, i64)> {
    if files.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let root = root_for_first_path(&files[0]);
    let mut entries = Vec::new();
    let mut total_size = 0i64;

    for path in files {
        if path.is_dir() {
            let name = relative_entry_name(&root, path, true);
            if !name.is_empty() {
                entries.push(GroupEntryData {
                    name,
                    is_directory: true,
                    length: 0,
                    content_hash: None,
                });
            }
            collect_directory_entries(path, &root, filter, &mut entries, &mut total_size)?;
        } else if path.is_file() {
            let name = relative_entry_name(&root, path, false);
            if name.is_empty() || !filter.is_file_available(&name) {
                continue;
            }
            let metadata = fs::metadata(path)?;
            entries.push(GroupEntryData {
                name,
                is_directory: false,
                length: metadata.len() as i64,
                content_hash: Some(blocking_file_sha256(path)?),
            });
            total_size += metadata.len() as i64;
        }
    }
    Ok((entries, total_size))
}

fn collect_directory_entries(
    directory: &Path,
    root: &Path,
    filter: &FileFilterConfig,
    entries: &mut Vec<GroupEntryData>,
    total_size: &mut i64,
) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            let name = relative_entry_name(root, &path, true);
            if !name.is_empty() {
                entries.push(GroupEntryData {
                    name,
                    is_directory: true,
                    length: 0,
                    content_hash: None,
                });
            }
            collect_directory_entries(&path, root, filter, entries, total_size)?;
        } else if file_type.is_file() {
            let name = relative_entry_name(root, &path, false);
            if name.is_empty() || !filter.is_file_available(&name) {
                continue;
            }
            let metadata = entry.metadata()?;
            entries.push(GroupEntryData {
                name,
                is_directory: false,
                length: metadata.len() as i64,
                content_hash: Some(blocking_file_sha256(&path)?),
            });
            *total_size += metadata.len() as i64;
        }
    }
    Ok(())
}

fn blocking_file_sha256(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 128 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode_upper(hasher.finalize()))
}

fn calculate_entries_hash(entries: &[GroupEntryData]) -> String {
    let mut sorted: Vec<&GroupEntryData> = entries.iter().collect();
    sorted.sort_by(|left, right| left.name.as_bytes().cmp(right.name.as_bytes()));
    let mut hasher = Sha256::new();
    for entry in sorted {
        let line = if entry.is_directory {
            format!("D|{}\0", entry.name)
        } else {
            format!(
                "F|{}|{}|{}\0",
                entry.name,
                entry.length,
                entry
                    .content_hash
                    .as_deref()
                    .unwrap_or_default()
                    .to_ascii_uppercase()
            )
        };
        hasher.update(line.as_bytes());
    }
    hex::encode_upper(hasher.finalize())
}

fn compute_group_hash(files: &[PathBuf], filter: &FileFilterConfig) -> Result<(String, i64)> {
    let (entries, size) = collect_group_entries(files, filter)?;
    if entries.is_empty() {
        return Ok((hash::sha256_hex_upper(b""), 0));
    }
    Ok((calculate_entries_hash(&entries), size))
}

async fn compute_group_hash_from_paths(files: Vec<PathBuf>) -> Result<(String, i64)> {
    tokio::task::spawn_blocking(move || {
        let filter = FileFilterConfig::default();
        compute_group_hash(&files, &filter)
    })
    .await
    .context("多文件哈希任务失败")?
}

fn create_group_archive(
    files: &[PathBuf],
    archive_path: &Path,
    filter: &FileFilterConfig,
    expected_hash: Option<&str>,
) -> Result<()> {
    let output = File::create(archive_path)?;
    let mut archive = ZipWriter::new(output);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o755);
    let mut entries: Vec<GroupEntryData> = Vec::new();

    for path in files {
        if path.is_dir() {
            let dir_name = file_name_of(&trim_trailing_separators(path));
            if dir_name.is_empty() {
                bail!("无法为根目录建立多文件归档");
            }
            archive.add_directory(format!("{dir_name}/"), options)?;
            entries.push(GroupEntryData {
                name: format!("{dir_name}/"),
                is_directory: true,
                length: 0,
                content_hash: None,
            });
            add_directory_to_archive(
                path,
                path,
                &dir_name,
                &mut archive,
                options,
                filter,
                &mut entries,
            )?;
        } else if path.is_file() {
            let name = file_name_of(path);
            if name.is_empty() || !filter.is_file_available(&name) {
                continue;
            }
            if let Some(entry) = add_file_to_archive(&mut archive, &name, path, options)? {
                entries.push(entry);
            }
        }
    }

    archive.finish()?;

    if entries.is_empty() {
        let _ = fs::remove_file(archive_path);
        bail!("多文件组没有可归档的内容");
    }
    if let Some(expected) = expected_hash {
        let actual = calculate_entries_hash(&entries);
        if !actual.eq_ignore_ascii_case(expected) {
            let _ = fs::remove_file(archive_path);
            bail!("多文件归档哈希不匹配");
        }
    }
    Ok(())
}

fn add_directory_to_archive(
    directory: &Path,
    base: &Path,
    archive_dir_name: &str,
    archive: &mut ZipWriter<File>,
    options: SimpleFileOptions,
    filter: &FileFilterConfig,
    entries: &mut Vec<GroupEntryData>,
) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        let relative = relative_path(base, &path)
            .to_string_lossy()
            .replace('\\', "/");
        if file_type.is_dir() {
            let entry_name = format!("{archive_dir_name}/{relative}/");
            archive.add_directory(&entry_name, options)?;
            entries.push(GroupEntryData {
                name: entry_name,
                is_directory: true,
                length: 0,
                content_hash: None,
            });
            add_directory_to_archive(
                &path,
                base,
                archive_dir_name,
                archive,
                options,
                filter,
                entries,
            )?;
        } else if file_type.is_file() {
            let entry_name = format!("{archive_dir_name}/{relative}");
            if !filter.is_file_available(&entry_name) {
                continue;
            }
            if let Some(entry) = add_file_to_archive(archive, &entry_name, &path, options)? {
                entries.push(entry);
            }
        }
    }
    Ok(())
}

fn add_file_to_archive(
    archive: &mut ZipWriter<File>,
    entry_name: &str,
    source: &Path,
    options: SimpleFileOptions,
) -> Result<Option<GroupEntryData>> {
    let mut source_file = File::open(source)?;
    archive.start_file(entry_name, options)?;
    let mut hasher = Sha256::new();
    let mut length = 0i64;
    let mut buffer = vec![0u8; 128 * 1024];
    loop {
        let read = source_file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        archive.write_all(&buffer[..read])?;
        hasher.update(&buffer[..read]);
        length += read as i64;
    }
    Ok(Some(GroupEntryData {
        name: entry_name.to_string(),
        is_directory: false,
        length,
        content_hash: Some(hex::encode_upper(hasher.finalize())),
    }))
}

fn read_zip_entries(path: &Path) -> Result<Vec<GroupEntryData>> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let name = entry.name().replace('\\', "/");
        if name.ends_with('/') {
            entries.push(GroupEntryData {
                name,
                is_directory: true,
                length: 0,
                content_hash: None,
            });
            continue;
        }
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 128 * 1024];
        loop {
            let read = entry.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        entries.push(GroupEntryData {
            name,
            is_directory: false,
            length: entry.size() as i64,
            content_hash: Some(hex::encode_upper(hasher.finalize())),
        });
    }
    Ok(entries)
}

async fn verify_group_transfer_archive(path: &Path, expected_hash: &str) -> Result<bool> {
    let path = path.to_path_buf();
    let expected = expected_hash.to_string();
    tokio::task::spawn_blocking(move || {
        let entries = read_zip_entries(&path)?;
        if entries.is_empty() {
            bail!("多文件归档为空");
        }
        Ok(calculate_entries_hash(&entries).eq_ignore_ascii_case(&expected))
    })
    .await
    .context("多文件归档校验任务失败")?
}

fn validate_group_archive_path(path: &Path) -> Result<()> {
    if !path.is_file() {
        bail!("多文件归档不存在");
    }
    if !path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.eq_ignore_ascii_case("zip"))
        .unwrap_or(false)
    {
        bail!("多文件传输数据不是 zip 归档");
    }
    Ok(())
}

async fn extract_group_archive_next_to(archive_path: &Path) -> Result<PathBuf> {
    validate_group_archive_path(archive_path)?;
    let parent = archive_path
        .parent()
        .ok_or_else(|| anyhow!("归档缺少父目录"))?;
    let stem = archive_path
        .file_stem()
        .and_then(|value| value.to_str())
        .ok_or_else(|| anyhow!("归档文件名无效"))?;
    if stem.is_empty() || stem == "." || stem == ".." {
        bail!("归档文件名无法作为解压目录");
    }
    let extract_dir = parent.join(format!("{stem}.{}", uuid::Uuid::new_v4().simple()));
    let archive_for_task = archive_path.to_path_buf();
    let extract_for_task = extract_dir.clone();
    let result = tokio::task::spawn_blocking(move || {
        extract_group_archive(&archive_for_task, &extract_for_task)
    })
    .await
    .context("多文件解压任务失败")?;
    if let Err(error) = result {
        let _ = tokio::fs::remove_dir_all(&extract_dir).await;
        return Err(error);
    }
    Ok(extract_dir)
}

fn extract_group_archive(archive_path: &Path, extract_dir: &Path) -> Result<()> {
    fs::create_dir_all(extract_dir)?;
    let file = File::open(archive_path)?;
    let mut archive = ZipArchive::new(file)?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let raw_name = entry.name().replace('\\', "/");
        let trimmed = raw_name.trim_end_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        let components: Vec<&str> = trimmed.split('/').collect();
        if components.iter().any(|part| *part == "." || *part == "..") {
            bail!("多文件归档包含非法路径: {raw_name}");
        }
        if raw_name.starts_with('/') || raw_name.starts_with("\\\\") || trimmed.contains(':') {
            bail!("多文件归档包含绝对路径: {raw_name}");
        }
        let destination = extract_dir.join(trimmed);
        if !destination.starts_with(extract_dir) {
            bail!("多文件归档路径越界: {raw_name}");
        }
        if raw_name.ends_with('/') {
            fs::create_dir_all(&destination)?;
            continue;
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&destination)
            .with_context(|| format!("解压文件失败: {}", destination.display()))?;
        std::io::copy(&mut entry, &mut output)?;
    }
    Ok(())
}

fn collect_top_level(extract_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut result = Vec::new();
    for entry in fs::read_dir(extract_dir)? {
        let entry = entry?;
        result.push(entry.path());
    }
    result.sort();
    if result.is_empty() {
        bail!("多文件归档没有顶层条目");
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::Timestamp;

    #[test]
    fn text_threshold_uses_utf16_units() {
        let short = Profile::from_text("abc");
        let dto_text = match &short {
            Profile::Text(profile) => profile.text.clone(),
            _ => unreachable!(),
        };
        assert_eq!(dto_text, "abc");

        let long_text = "a".repeat(TEXT_TRANSFER_THRESHOLD + 1);
        let long = Profile::from_text(long_text.clone());
        match long {
            Profile::Text(profile) => {
                assert!(profile.has_data);
                assert_eq!(profile.text.encode_utf16().count(), TEXT_TRANSFER_THRESHOLD);
                assert_eq!(profile.full_text.as_deref(), Some(long_text.as_str()));
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn text_hash_is_utf8_content_hash() {
        let mut profile = Profile::from_text("你好");
        let dto = {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(profile.to_dto()).unwrap()
        };
        assert_eq!(dto.hash, hash::sha256_text_upper("你好"));
        assert_eq!(dto.size, Some(2));
    }

    #[test]
    fn file_hash_combines_name_and_content() {
        let hash = combine_file_hash("a.txt", &"A".repeat(64)).unwrap();
        let expected = hash::sha256_text_upper(&format!("a.txt|{}", "A".repeat(64)));
        assert_eq!(hash, expected);
    }

    #[test]
    fn group_hash_shape_matches_official() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("folder");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("a.txt"), b"hello").unwrap();
        fs::write(dir.join("sub/b.bin"), b"world").unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let profile = runtime
            .block_on(Profile::from_local_group(
                vec![dir.clone()],
                FileFilterConfig::default(),
            ))
            .unwrap();
        let hash = profile.hash().unwrap().to_string();

        let entries = vec![
            ("folder/".to_string(), true, 0i64, None),
            ("folder/sub/".to_string(), true, 0, None),
            (
                "folder/a.txt".to_string(),
                false,
                5,
                Some(hash::sha256_text_upper("hello")),
            ),
            (
                "folder/sub/b.bin".to_string(),
                false,
                5,
                Some(hash::sha256_text_upper("world")),
            ),
        ];
        let mut sorted = entries;
        sorted.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        let mut hasher = Sha256::new();
        for (name, is_dir, length, content) in sorted {
            let line = if is_dir {
                format!("D|{name}\0")
            } else {
                format!(
                    "F|{name}|{length}|{}\0",
                    content.unwrap().to_ascii_uppercase()
                )
            };
            hasher.update(line.as_bytes());
        }
        assert_eq!(hash, hex::encode_upper(hasher.finalize()));
    }

    #[test]
    fn group_archive_roundtrip() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("folder");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("a.txt"), b"hello").unwrap();
        fs::write(dir.join("sub/b.bin"), b"world").unwrap();

        let archive = temp.path().join("data.zip");
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (expected, _) = runtime
            .block_on(Profile::from_local_group(
                vec![dir],
                FileFilterConfig::default(),
            ))
            .map(|profile| {
                (
                    profile.hash().unwrap().to_string(),
                    profile.size().unwrap_or_default(),
                )
            })
            .unwrap();
        create_group_archive(
            &[temp.path().join("folder")],
            &archive,
            &FileFilterConfig::default(),
            Some(&expected),
        )
        .unwrap();
        let entries = read_zip_entries(&archive).unwrap();
        assert_eq!(calculate_entries_hash(&entries), expected);
        let extract_dir = temp.path().join("extract");
        extract_group_archive(&archive, &extract_dir).unwrap();
        let top = collect_top_level(&extract_dir).unwrap();
        assert_eq!(top.len(), 1);
        let (actual, _) = compute_group_hash(&top, &FileFilterConfig::default()).unwrap();
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn group_transfer_roundtrip_through_dto() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("folder");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), b"hello").unwrap();
        std::fs::write(dir.join("sub/b.bin"), b"world").unwrap();
        let mut profile = Profile::from_local_group(vec![dir], FileFilterConfig::default())
            .await
            .unwrap();
        let dto = profile.to_dto().await.unwrap();
        let file = profile
            .prepare_transfer_data(temp.path())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(file.hash.len(), 64);

        let mut remote = Profile::from_dto(&dto).unwrap();
        remote.set_transfer_data(&file, true).await.unwrap();
        let local = remote.localize().await.unwrap();
        assert_eq!(local.file_paths.len(), 1);
        assert!(local.file_paths[0].join("a.txt").is_file());
    }

    #[tokio::test]
    async fn text_transfer_roundtrip() {
        let temp = tempfile::tempdir().unwrap();
        let text = "x".repeat(TEXT_TRANSFER_THRESHOLD + 10);
        let mut profile = Profile::from_text(text.clone());
        let dto = profile.to_dto().await.unwrap();
        let file = profile
            .prepare_transfer_data(temp.path())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(file.hash, hash::sha256_text_upper(&text));
        let mut remote = Profile::from_dto(&dto).unwrap();
        remote.set_transfer_data(&file, true).await.unwrap();
        assert_eq!(remote.read_full_text().await.unwrap(), text);
    }

    #[test]
    fn timestamp_roundtrip_in_persistent_info() {
        let timestamp = Timestamp::parse("2026-01-02T03:04:05+08:00").unwrap();
        assert_eq!(timestamp.format_dotnet(), "2026-01-02T03:04:05+08:00");
    }
}
