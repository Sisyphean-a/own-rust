use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{FromRequest, Multipart, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use tokio::io::AsyncWriteExt;

use crate::core::model::{
    HistoryRecordDto, ProfileType, TRANSFER_DATA_HASH_HEADER, Timestamp, normalize_sha256,
};
use crate::server::history::HistoryService;
use crate::server::state::ServerState;

use super::history::{parse_dotnet_bool, progress_error};
use super::response::{json_response, text_response};

pub(super) async fn upload_history(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    request: Request,
) -> Response {
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    if !content_type
        .to_ascii_lowercase()
        .starts_with("multipart/form-data")
    {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let declared = match read_declared_transfer_hash(&headers) {
        Ok(value) => value,
        Err(response) => return response,
    };

    let mut multipart = match Multipart::from_request(request, &state).await {
        Ok(multipart) => multipart,
        Err(error) => return text_response(StatusCode::BAD_REQUEST, error.to_string()),
    };

    let mut metadata: HashMap<String, String> = HashMap::new();
    let mut uploaded: Option<PathBuf> = None;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => {
                cleanup_upload(&uploaded).await;
                return text_response(StatusCode::BAD_REQUEST, error.to_string());
            }
        };
        let Some(name) = field.name().map(ToString::to_string) else {
            continue;
        };
        if name.eq_ignore_ascii_case("data") {
            let temp = state
                .config
                .temp_dir()
                .join(format!("upload-{}.bin", uuid::Uuid::new_v4().simple()));
            if let Some(parent) = temp.parent()
                && let Err(error) = tokio::fs::create_dir_all(parent).await
            {
                return text_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
            }
            let mut file = match tokio::fs::File::create(&temp).await {
                Ok(file) => file,
                Err(error) => {
                    return text_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
                }
            };
            let mut field = field;
            let mut failed: Option<String> = None;
            loop {
                match field.chunk().await {
                    Ok(Some(chunk)) => {
                        if let Err(error) = file.write_all(&chunk).await {
                            failed = Some(error.to_string());
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        failed = Some(error.to_string());
                        break;
                    }
                }
            }
            if failed.is_none()
                && let Err(error) = file.flush().await
            {
                failed = Some(error.to_string());
            }
            drop(file);
            if let Some(error) = failed {
                let _ = tokio::fs::remove_file(&temp).await;
                cleanup_upload(&uploaded).await;
                return text_response(StatusCode::INTERNAL_SERVER_ERROR, error);
            }
            uploaded = Some(temp);
            // 官方把 data 视为最后一个部分。
            break;
        }
        let text = match field.text().await {
            Ok(text) => text,
            Err(error) => {
                cleanup_upload(&uploaded).await;
                return text_response(StatusCode::BAD_REQUEST, error.to_string());
            }
        };
        metadata.insert(name, text);
    }

    let dto = match parse_uploaded_history(&metadata) {
        Ok(dto) => dto,
        Err(message) => {
            cleanup_upload(&uploaded).await;
            return text_response(StatusCode::BAD_REQUEST, message);
        }
    };

    let history = HistoryService::new(state.clone());
    let result = history
        .add_record_dto(dto, declared, uploaded.clone())
        .await;
    cleanup_upload(&uploaded).await;
    match result {
        Ok(record) => json_response(StatusCode::OK, &record),
        Err(error) => progress_error(error),
    }
}

fn parse_uploaded_history(metadata: &HashMap<String, String>) -> Result<HistoryRecordDto, String> {
    let get = |name: &str| -> Option<&str> {
        metadata
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    let type_text = get("type").ok_or_else(|| "Type is invalid or missing".to_string())?;
    let profile_type = ProfileType::parse(type_text)
        .filter(|value| !matches!(value, ProfileType::None | ProfileType::Unknown))
        .ok_or_else(|| "Type is invalid or missing".to_string())?;
    let hash = get("hash")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "hash is required".to_string())?
        .to_string();
    let parse_time = |name: &str| -> Timestamp {
        get(name)
            .and_then(Timestamp::parse)
            .unwrap_or_else(Timestamp::utc_now)
    };
    let tags = match get("tags") {
        Some(value) => serde_json::from_str::<Option<Vec<String>>>(value)
            .map_err(|_| "Tags must be a JSON array of strings.".to_string())?,
        None => None,
    };
    Ok(HistoryRecordDto {
        tags,
        title: get("title").map(ToString::to_string),
        hash,
        text: get("text").unwrap_or_default().to_string(),
        profile_type,
        create_time: parse_time("createTime"),
        last_modified: parse_time("lastModified"),
        last_accessed: parse_time("lastAccessed"),
        starred: get("starred").and_then(parse_dotnet_bool).unwrap_or(false),
        pinned: get("pinned").and_then(parse_dotnet_bool).unwrap_or(false),
        size: get("size")
            .and_then(|value| value.trim().parse::<i64>().ok())
            .unwrap_or(0),
        has_data: get("hasData").and_then(parse_dotnet_bool).unwrap_or(false),
        version: get("version")
            .and_then(|value| value.trim().parse::<i32>().ok())
            .unwrap_or(0),
        is_deleted: get("isDeleted")
            .and_then(parse_dotnet_bool)
            .unwrap_or(false),
    })
}

fn read_declared_transfer_hash(headers: &HeaderMap) -> Result<Option<String>, Response> {
    let values: Vec<_> = headers.get_all(TRANSFER_DATA_HASH_HEADER).iter().collect();
    if values.is_empty() {
        return Ok(None);
    }
    if values.len() != 1 {
        return Err(text_response(
            StatusCode::BAD_REQUEST,
            format!("{TRANSFER_DATA_HASH_HEADER} must contain exactly one value"),
        ));
    }
    let text = values[0].to_str().map_err(|_| {
        text_response(
            StatusCode::BAD_REQUEST,
            format!("{TRANSFER_DATA_HASH_HEADER} is not a valid SHA-256 hash"),
        )
    })?;
    let normalized = normalize_sha256(Some(text))
        .map_err(|message| text_response(StatusCode::BAD_REQUEST, message))?;
    Ok(normalized)
}

async fn cleanup_upload(uploaded: &Option<PathBuf>) {
    if let Some(path) = uploaded {
        let _ = tokio::fs::remove_file(path).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_uploaded_metadata() {
        let mut fields = HashMap::new();
        fields.insert("type".into(), "Text".into());
        fields.insert("hash".into(), "A".repeat(64));
        fields.insert("text".into(), "hello".into());
        fields.insert("hasData".into(), "false".into());
        fields.insert("starred".into(), "true".into());
        let dto = parse_uploaded_history(&fields).unwrap();
        assert_eq!(dto.profile_type, ProfileType::Text);
        assert!(dto.starred);
        assert!(!dto.has_data);
    }
}
