//! 剪贴板内容的本地模型与传输数据语义。
//!
//! 实现对齐官方 `SyncClipboard.Shared.Profiles`：文本阈值、文件组合哈希、
//! 多文件目录归档与校验规则都按官方行为实现。

mod group;
mod local;
mod paths;
mod persistence;
mod transfer;

#[cfg(test)]
mod tests;

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};

use crate::core::filter::FileFilterConfig;
use crate::core::hash;
use crate::core::model::{ProfileDto, ProfileType};

use group::compute_group_hash;
pub use paths::{
    file_name_string, is_root_directory, safe_transfer_name, trim_trailing_separators,
};
pub use persistence::working_dir;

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

pub use local::LocalizedData;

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
            .filter(|path| path.is_dir() || filter.is_file_available(&file_name_string(path)))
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
                    file_name_string(path)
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
