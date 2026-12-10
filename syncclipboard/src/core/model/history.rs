use serde::ser::Serializer;
use serde::{Deserialize, Serialize};

use super::{ProfileType, ProfileTypeFilter, Timestamp};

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
