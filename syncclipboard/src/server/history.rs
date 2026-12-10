//! 历史服务的入口、错误和 profile ID 解析。

mod current;
mod data;
mod query;
mod retention;
mod write;

use std::sync::Arc;

use crate::core::model::{HistoryRecordDto, HistoryRecordUpdateDto, ProfileType};
use crate::server::state::ServerState;

pub use retention::directory_size;

#[derive(Debug)]
pub enum HistoryError {
    BadRequest(String),
    NotFound,
    Conflict(HistoryRecordUpdateDto),
    Unprocessable(String),
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for HistoryError {
    fn from(value: anyhow::Error) -> Self {
        Self::Internal(value)
    }
}

impl From<std::io::Error> for HistoryError {
    fn from(value: std::io::Error) -> Self {
        Self::Internal(value.into())
    }
}

impl HistoryError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self::BadRequest(message.into())
    }
}

pub struct UpdateOutcome {
    pub updated: bool,
    pub server: HistoryRecordDto,
}

pub struct HistoryService {
    state: Arc<ServerState>,
}

impl HistoryService {
    pub fn new(state: Arc<ServerState>) -> Self {
        Self { state }
    }
}

pub fn parse_profile_id(profile_id: &str) -> Option<(ProfileType, String)> {
    let (type_text, hash) = profile_id.split_once('-')?;
    let profile_type = match type_text {
        "Text" => ProfileType::Text,
        "File" => ProfileType::File,
        "Image" => ProfileType::Image,
        "Group" => ProfileType::Group,
        "Unknown" => ProfileType::Unknown,
        "None" => ProfileType::None,
        "0" => ProfileType::Text,
        "1" => ProfileType::File,
        "2" => ProfileType::Image,
        "3" => ProfileType::Group,
        "4" => ProfileType::Unknown,
        "5" => ProfileType::None,
        _ => return None,
    };
    Some((profile_type, hash.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_id_parsing_is_exact() {
        let (kind, hash) = parse_profile_id("Text-ABC-DEF").unwrap();
        assert_eq!(kind, ProfileType::Text);
        assert_eq!(hash, "ABC-DEF");
        assert!(parse_profile_id("text-ABC").is_none());
        assert!(parse_profile_id("Text").is_none());
    }
}
