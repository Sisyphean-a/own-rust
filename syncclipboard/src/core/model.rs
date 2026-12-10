//! SyncClipboard 协议模型。
//!
//! 字段名、大小写、可空性和日期格式对齐官方 ASP.NET 服务端与
//! `JsonSerializerOptions.Web` 的输出。

use std::fmt;

use chrono::{DateTime, FixedOffset, Local, NaiveDateTime, Offset, TimeZone, Utc};
use serde::de::{self, Deserializer};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::hash;

/// 官方 `DateTimeOffset` 的 JSON 表示。
///
/// .NET 使用 `yyyy-MM-ddTHH:mm:ss.FFFFFFFzzz`：最多 7 位小数并去掉尾部零。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(pub DateTime<FixedOffset>);

impl Timestamp {
    pub fn utc_now() -> Self {
        Self(Utc::now().fixed_offset())
    }

    pub fn local_now() -> Self {
        Self(Local::now().fixed_offset())
    }

    pub fn from_utc(value: DateTime<Utc>) -> Self {
        Self(value.fixed_offset())
    }

    pub fn from_unix_seconds(seconds: i64) -> Self {
        Self(
            Utc.timestamp_opt(seconds, 0)
                .single()
                .expect("有效的时间戳")
                .fixed_offset(),
        )
    }

    pub fn utc(&self) -> DateTime<Utc> {
        self.0.with_timezone(&Utc)
    }

    pub fn format_dotnet(&self) -> String {
        let nanos = self.0.timestamp_subsec_nanos();
        let ticks = nanos / 100;
        let mut fraction = format!("{ticks:07}");
        while fraction.ends_with('0') {
            fraction.pop();
        }

        let mut text = self.0.format("%Y-%m-%dT%H:%M:%S").to_string();
        if !fraction.is_empty() {
            text.push('.');
            text.push_str(&fraction);
        }
        text.push_str(&self.0.format("%:z").to_string());
        text
    }

    /// 解析协议中出现的时间字符串。
    ///
    /// 官方客户端在历史查询表单里直接发送 `DateTimeOffset.ToString()`，
    /// 因此除 RFC 3339 外还接受 .NET 常见文化格式。
    pub fn parse(text: &str) -> Option<Self> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }

        if let Ok(value) = DateTime::parse_from_rfc3339(trimmed) {
            return Some(Self(value));
        }

        let offset_formats = [
            "%Y-%m-%dT%H:%M:%S%.f%:z",
            "%Y-%m-%dT%H:%M:%S%.f%z",
            "%Y-%m-%d %H:%M:%S%.f %:z",
            "%Y-%m-%d %H:%M:%S%.f %z",
            "%m/%d/%Y %I:%M:%S%.f %p %:z",
            "%m/%d/%Y %I:%M:%S %p %:z",
            "%m/%d/%Y %H:%M:%S%.f %:z",
            "%m/%d/%Y %H:%M:%S %:z",
            "%Y/%m/%d %H:%M:%S%.f %:z",
            "%Y/%m/%d %H:%M:%S %:z",
        ];
        for format in offset_formats {
            if let Ok(value) = DateTime::parse_from_str(trimmed, format) {
                return Some(Self(value));
            }
        }

        let naive_formats = [
            "%Y-%m-%dT%H:%M:%S%.f",
            "%Y-%m-%d %H:%M:%S%.f",
            "%m/%d/%Y %I:%M:%S%.f %p",
            "%m/%d/%Y %I:%M:%S %p",
            "%m/%d/%Y %H:%M:%S%.f",
            "%m/%d/%Y %H:%M:%S",
            "%Y/%m/%d %H:%M:%S%.f",
            "%Y/%m/%d %H:%M:%S",
        ];
        for format in naive_formats {
            if let Ok(value) = NaiveDateTime::parse_from_str(trimmed, format) {
                let offset = Local::now().offset().fix();
                if let Some(local) = offset.from_local_datetime(&value).single() {
                    return Some(Self(local));
                }
            }
        }

        None
    }
}

impl Default for Timestamp {
    fn default() -> Self {
        Self::utc_now()
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.format_dotnet())
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| de::Error::custom(format!("无效的时间格式: {text}")))
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_dotnet())
    }
}

impl From<DateTime<FixedOffset>> for Timestamp {
    fn from(value: DateTime<FixedOffset>) -> Self {
        Self(value)
    }
}

impl From<DateTime<Utc>> for Timestamp {
    fn from(value: DateTime<Utc>) -> Self {
        Self(value.fixed_offset())
    }
}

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

/// 历史记录。字段顺序与官方 DTO 一致，便于阅读与快照测试。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryRecordDto {
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub hash: String,
    #[serde(default)]
    pub text: String,
    #[serde(rename = "type", default)]
    pub profile_type: ProfileType,
    #[serde(default = "Timestamp::utc_now")]
    pub create_time: Timestamp,
    #[serde(default = "Timestamp::utc_now")]
    pub last_modified: Timestamp,
    #[serde(default = "Timestamp::utc_now")]
    pub last_accessed: Timestamp,
    #[serde(default)]
    pub starred: bool,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub has_data: bool,
    #[serde(default)]
    pub version: i32,
    #[serde(default)]
    pub is_deleted: bool,
}

impl Default for HistoryRecordDto {
    fn default() -> Self {
        let now = Timestamp::utc_now();
        Self {
            tags: None,
            title: None,
            hash: String::new(),
            text: String::new(),
            profile_type: ProfileType::None,
            create_time: now,
            last_modified: now,
            last_accessed: now,
            starred: false,
            pinned: false,
            size: 0,
            has_data: false,
            version: 0,
            is_deleted: false,
        }
    }
}

/// 历史元数据更新。标签与标题为 null 时不写出。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryRecordUpdateDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub starred: Option<bool>,
    #[serde(default)]
    pub pinned: Option<bool>,
    #[serde(default)]
    pub is_delete: Option<bool>,
    #[serde(default)]
    pub version: Option<i32>,
    #[serde(default)]
    pub last_modified: Option<Timestamp>,
    #[serde(default)]
    pub last_accessed: Option<Timestamp>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryStatisticsDto {
    pub active_count: i32,
    pub starred_count: i32,
    pub deleted_count: i32,
    pub total_count: i32,
    #[serde(rename = "totalFileSizeMB", serialize_with = "serialize_dotnet_double")]
    pub total_file_size_mb: f64,
}

/// System.Text.Json 省略双精度整数值的小数部分（0 而不是 0.0）。
fn serialize_dotnet_double<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e15 {
        serializer.serialize_i64(*value as i64)
    } else {
        serializer.serialize_f64(*value)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerCapabilitiesDto {
    pub history_sync: bool,
    pub history_tags: bool,
    pub history_title: bool,
}

pub const TRANSFER_DATA_HASH_HEADER: &str = "X-SyncClipboard-Transfer-Data-Hash";

/// 历史查询参数；服务端同时接受 urlencoded 与 multipart 表单。
#[derive(Clone, Debug, Default)]
pub struct HistoryQueryDto {
    pub tags: Option<Vec<String>>,
    pub only_untagged: bool,
    pub page: i32,
    pub before: Option<Timestamp>,
    pub after: Option<Timestamp>,
    pub modified_after: Option<Timestamp>,
    pub types: ProfileTypeFilter,
    pub search_text: Option<String>,
    pub search_titles: bool,
    pub starred: Option<bool>,
    pub sort_by_last_accessed: bool,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_formats_like_dotnet() {
        let value = Timestamp::parse("2026-12-09T23:28:21.1234567+08:00").unwrap();
        assert_eq!(value.format_dotnet(), "2026-12-09T23:28:21.1234567+08:00");

        let value = Timestamp::parse("2026-12-09T23:28:21.1200000+08:00").unwrap();
        assert_eq!(value.format_dotnet(), "2026-12-09T23:28:21.12+08:00");

        let value = Timestamp::parse("2026-12-09T23:28:21.0000000+08:00").unwrap();
        assert_eq!(value.format_dotnet(), "2026-12-09T23:28:21+08:00");

        let value = Timestamp::parse("12/9/2026 11:28:21 PM +08:00").unwrap();
        assert_eq!(value.utc().format("%Y-%m-%d").to_string(), "2026-12-09");
    }

    #[test]
    fn profile_dto_matches_official_shape() {
        let dto = ProfileDto {
            profile_type: ProfileType::Text,
            hash: hash::sha256_hex_upper(b""),
            text: String::new(),
            has_data: false,
            data_name: None,
            transfer_data_hash: None,
            size: Some(0),
            synced_at: None,
        };
        assert_eq!(
            serde_json::to_string(&dto).unwrap(),
            r#"{"type":"Text","hash":"E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855","text":"","hasData":false,"dataName":null,"size":0}"#
        );
    }

    #[test]
    fn history_update_serialization_keeps_null_fields() {
        let dto = HistoryRecordUpdateDto {
            starred: Some(true),
            version: Some(2),
            ..Default::default()
        };
        let text = serde_json::to_string(&dto).unwrap();
        assert_eq!(
            text,
            r#"{"starred":true,"pinned":null,"isDelete":null,"version":2,"lastModified":null,"lastAccessed":null}"#
        );
    }

    #[test]
    fn storage_json_uses_pascal_case_and_reads_both_formats() {
        let dto = ProfileDto {
            profile_type: ProfileType::Text,
            hash: "ABC".into(),
            text: "hello".into(),
            has_data: false,
            data_name: None,
            transfer_data_hash: None,
            size: Some(5),
            synced_at: Some(Timestamp::parse("2026-12-09T17:02:43.2477095+00:00").unwrap()),
        };
        let storage = dto.to_storage_json().unwrap();
        assert_eq!(
            storage,
            r#"{"Type":"Text","Hash":"ABC","Text":"hello","HasData":false,"DataName":null,"Size":5,"SyncedAt":"2026-12-09T17:02:43.2477095+00:00"}"#
        );
        let read = ProfileDto::from_storage_json(&storage).unwrap();
        assert_eq!(read.hash, "ABC");
        assert_eq!(read.size, Some(5));
        assert_eq!(read.data_name, None);

        // 兼容早期 camelCase 文件。
        let camel =
            r#"{"type":"Text","hash":"DEF","text":"x","hasData":false,"dataName":null,"size":1}"#;
        let read = ProfileDto::from_storage_json(camel).unwrap();
        assert_eq!(read.hash, "DEF");
        assert_eq!(read.size, Some(1));
    }

    #[test]
    fn type_filter_parses_official_names() {
        assert_eq!(
            ProfileTypeFilter::parse("All").unwrap(),
            ProfileTypeFilter::ALL
        );
        assert_eq!(
            ProfileTypeFilter::parse("FileAndGroup").unwrap(),
            ProfileTypeFilter::FILE_AND_GROUP
        );
        assert_eq!(
            ProfileTypeFilter::parse("Text, File").unwrap().0,
            ProfileTypeFilter::TEXT.0 | ProfileTypeFilter::FILE.0
        );
        assert_eq!(
            ProfileTypeFilter::parse("").unwrap(),
            ProfileTypeFilter::ALL
        );
    }
}
