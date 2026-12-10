use std::fmt;

use chrono::{DateTime, FixedOffset, Local, NaiveDateTime, Offset, TimeZone, Utc};
use serde::de::{self, Deserializer};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};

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
