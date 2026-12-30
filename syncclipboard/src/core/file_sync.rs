//! 配置文件双向同步的共享协议模型。
//!
//! `Head.hash` 为大写 SHA-256，`None` 表示删除；`Change.data` 为选项字节的标准
//! Base64，`None` 表示删除。时间字段为 Unix 秒。

use serde::{Deserialize, Serialize};

/// 单个配置文件内容允许的最大字节数（4 MiB）。
pub const MAX_FILE_SIZE: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Head {
    pub task: String,
    pub path: String,
    pub version: i64,
    pub hash: Option<String>,
    pub device: String,
    pub time: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub task: String,
    pub path: String,
    pub base: i64,
    /// 仅普通编辑携带，缺省时独立保留该版本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit_source: Option<String>,
    pub device: String,
    pub data: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_serialization_matches_contract() {
        let hash = "A".repeat(64);
        let head = Head {
            task: "default".into(),
            path: "profiles/config.json".into(),
            version: 2,
            hash: Some(hash.clone()),
            device: "device-a".into(),
            time: 1_700_000_000,
        };
        let value = serde_json::to_value(&head).unwrap();
        assert_eq!(value["task"].as_str(), Some("default"));
        assert_eq!(value["path"].as_str(), Some("profiles/config.json"));
        assert_eq!(value["version"].as_i64(), Some(2));
        assert_eq!(value["hash"].as_str(), Some(hash.as_str()));
        assert_eq!(value["device"].as_str(), Some("device-a"));
        assert_eq!(value["time"].as_i64(), Some(1_700_000_000));
        assert_eq!(serde_json::from_value::<Head>(value).unwrap(), head);

        let deleted = Head { hash: None, ..head };
        let value = serde_json::to_value(&deleted).unwrap();
        assert!(value.get("hash").is_some_and(serde_json::Value::is_null));
        assert_eq!(serde_json::from_value::<Head>(value).unwrap(), deleted);
    }

    #[test]
    fn change_serialization_uses_base64_string_or_null() {
        let change = Change {
            task: "default".into(),
            path: "config.json".into(),
            base: 0,
            edit_source: None,
            device: "device-a".into(),
            data: Some("aGVsbG8=".into()),
        };
        let value = serde_json::to_value(&change).unwrap();
        assert_eq!(value["base"].as_i64(), Some(0));
        assert_eq!(value["data"].as_str(), Some("aGVsbG8="));
        assert_eq!(serde_json::from_value::<Change>(value).unwrap(), change);

        let deleted = Change {
            data: None,
            ..change
        };
        let value = serde_json::to_value(&deleted).unwrap();
        assert!(value.get("data").is_some_and(serde_json::Value::is_null));
        assert_eq!(serde_json::from_value::<Change>(value).unwrap(), deleted);
    }
}
