use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::hash;

use super::Timestamp;

/// 剪贴板内容类型。数值顺序与官方 `ProfileType` 一致。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProfileType {
    #[default]
    Text,
    File,
    Image,
    Group,
    Unknown,
    None,
}

impl ProfileType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::File => "File",
            Self::Image => "Image",
            Self::Group => "Group",
            Self::Unknown => "Unknown",
            Self::None => "None",
        }
    }

    pub fn bit(&self) -> u8 {
        1 << (*self as u8)
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "text" => Some(Self::Text),
            "file" => Some(Self::File),
            "image" => Some(Self::Image),
            "group" => Some(Self::Group),
            "unknown" => Some(Self::Unknown),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

impl fmt::Display for ProfileType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 官方 `ProfileTypeFilter` 的位标志。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileTypeFilter(pub u8);

impl ProfileTypeFilter {
    pub const NONE: Self = Self(0);
    pub const TEXT: Self = Self(1 << ProfileType::Text as u8);
    pub const FILE: Self = Self(1 << ProfileType::File as u8);
    pub const IMAGE: Self = Self(1 << ProfileType::Image as u8);
    pub const GROUP: Self = Self(1 << ProfileType::Group as u8);
    pub const FILE_AND_GROUP: Self = Self(Self::FILE.0 | Self::GROUP.0);
    pub const ALL: Self = Self(Self::TEXT.0 | Self::FILE.0 | Self::IMAGE.0 | Self::GROUP.0);

    pub fn contains(&self, profile_type: ProfileType) -> bool {
        self.0 & profile_type.bit() != 0
    }

    pub fn included_types(&self) -> Vec<ProfileType> {
        [
            ProfileType::Text,
            ProfileType::File,
            ProfileType::Image,
            ProfileType::Group,
        ]
        .into_iter()
        .filter(|profile_type| self.contains(*profile_type))
        .collect()
    }

    /// 解析 ASP.NET 标志枚举文本：`All`、`FileAndGroup`、逗号分隔或数字。
    pub fn parse(text: &str) -> Result<Self, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(Self::ALL);
        }
        if let Ok(value) = trimmed.parse::<i32>() {
            return Ok(Self((value as u32 & 0xFF) as u8));
        }

        let mut bits = 0u8;
        for part in trimmed.split(',') {
            let name = part.trim();
            if name.is_empty() {
                continue;
            }
            let value = match name.to_ascii_lowercase().as_str() {
                "none" => 0,
                "text" => Self::TEXT.0,
                "file" => Self::FILE.0,
                "image" => Self::IMAGE.0,
                "group" => Self::GROUP.0,
                "fileandgroup" => Self::FILE_AND_GROUP.0,
                "all" => Self::ALL.0,
                _ => return Err(format!("无法解析类型过滤器: {text}")),
            };
            bits |= value;
        }
        Ok(Self(bits))
    }
}

impl Default for ProfileTypeFilter {
    fn default() -> Self {
        Self::ALL
    }
}

impl fmt::Display for ProfileTypeFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if *self == Self::ALL {
            return f.write_str("All");
        }
        if *self == Self::FILE_AND_GROUP {
            return f.write_str("FileAndGroup");
        }
        if self.0 == 0 {
            return f.write_str("None");
        }
        let names: Vec<&str> = self
            .included_types()
            .into_iter()
            .map(|value| value.as_str())
            .collect();
        f.write_str(&names.join(", "))
    }
}

/// 当前同步内容。`type` 的 JSON 键名由 `rename` 固定。
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProfileDto {
    #[serde(rename = "type", default)]
    pub profile_type: ProfileType,
    #[serde(default)]
    pub hash: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub has_data: bool,
    #[serde(default)]
    pub data_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer_data_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_at: Option<Timestamp>,
}

impl ProfileDto {
    pub fn new_text(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            profile_type: ProfileType::Text,
            text,
            ..Default::default()
        }
    }

    /// 服务端 `SyncClipboard.json` 使用 System.Text.Json 默认选项（PascalCase）。
    /// HTTP 响应仍使用 camelCase；两者不能混用。
    pub fn to_storage_json(&self) -> Result<String, serde_json::Error> {
        #[derive(Serialize)]
        struct StorageProfile<'a> {
            #[serde(rename = "Type")]
            profile_type: ProfileType,
            #[serde(rename = "Hash")]
            hash: &'a str,
            #[serde(rename = "Text")]
            text: &'a str,
            #[serde(rename = "HasData")]
            has_data: bool,
            #[serde(rename = "DataName")]
            data_name: Option<&'a str>,
            #[serde(rename = "TransferDataHash", skip_serializing_if = "Option::is_none")]
            transfer_data_hash: Option<&'a str>,
            #[serde(rename = "Size", skip_serializing_if = "Option::is_none")]
            size: Option<i64>,
            #[serde(rename = "SyncedAt", skip_serializing_if = "Option::is_none")]
            synced_at: Option<Timestamp>,
        }
        serde_json::to_string(&StorageProfile {
            profile_type: self.profile_type,
            hash: &self.hash,
            text: &self.text,
            has_data: self.has_data,
            data_name: self.data_name.as_deref(),
            transfer_data_hash: self.transfer_data_hash.as_deref(),
            size: self.size,
            synced_at: self.synced_at,
        })
    }

    /// 读取官方 PascalCase 存储格式，同时兼容本包早期写出的 camelCase 文件。
    pub fn from_storage_json(text: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
        let object = value
            .as_object()
            .ok_or_else(|| "profile JSON 必须是对象".to_string())?;
        let field = |name: &str| -> Option<&Value> {
            let mut chars = name.chars();
            let camel = match chars.next() {
                Some(first) => first.to_ascii_lowercase().to_string() + chars.as_str(),
                None => String::new(),
            };
            object.get(name).or_else(|| object.get(&camel))
        };
        let profile_type = field("Type")
            .and_then(Value::as_str)
            .and_then(ProfileType::parse)
            .unwrap_or(ProfileType::Text);
        let hash = field("Hash")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let text = field("Text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let has_data = field("HasData").and_then(Value::as_bool).unwrap_or(false);
        let data_name = field("DataName")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let transfer_data_hash = field("TransferDataHash")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let size = field("Size").and_then(Value::as_i64);
        let synced_at = field("SyncedAt")
            .and_then(|value| serde_json::from_value::<Timestamp>(value.clone()).ok());
        Ok(Self {
            profile_type,
            hash,
            text,
            has_data,
            data_name,
            transfer_data_hash,
            size,
            synced_at,
        })
    }
}

/// 官方 `FileHashInfo`：路径 + 内容 SHA-256（大写）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileHashInfo {
    pub path: std::path::PathBuf,
    pub hash: String,
}

impl FileHashInfo {
    pub fn new(path: impl Into<std::path::PathBuf>, hash: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            hash: hash.into(),
        }
    }
}

/// 规范化后的 profile 持久化信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfilePersistentInfo {
    pub profile_type: ProfileType,
    pub text: String,
    pub size: i64,
    pub hash: String,
    pub transfer_data_file: Option<String>,
    pub transfer_data_hash: Option<String>,
    pub file_paths: Vec<String>,
}

pub fn normalize_sha256(value: Option<&str>) -> Result<Option<String>, String> {
    value.map(hash::normalize_required_sha256).transpose()
}
