//! SyncClipboard 协议模型。
//!
//! 字段名、大小写、可空性和日期格式对齐官方 ASP.NET 服务端与
//! `JsonSerializerOptions.Web` 的输出。

mod history;
mod profile;
mod timestamp;

pub use history::{
    HistoryQueryDto, HistoryRecordDto, HistoryRecordUpdateDto, HistoryStatisticsDto,
};
pub use profile::{
    FileHashInfo, ProfileDto, ProfilePersistentInfo, ProfileType, ProfileTypeFilter,
    normalize_sha256,
};
pub use timestamp::Timestamp;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerCapabilitiesDto {
    pub history_sync: bool,
    pub history_tags: bool,
    pub history_title: bool,
}

pub const TRANSFER_DATA_HASH_HEADER: &str = "X-SyncClipboard-Transfer-Data-Hash";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::hash;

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
