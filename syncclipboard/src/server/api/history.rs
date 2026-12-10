use std::collections::HashMap;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{FromRequest, Multipart, Path as AxumPath, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use tokio_util::io::ReaderStream;

use crate::core::model::{
    HistoryQueryDto, HistoryRecordDto, ProfileType, ProfileTypeFilter, TRANSFER_DATA_HASH_HEADER,
    Timestamp,
};
use crate::core::profile::file_name_string;
use crate::server::history::{HistoryError, HistoryService};
use crate::server::state::ServerState;

use super::response::{content_disposition, json_response, text_response};

pub(super) async fn query_history(
    State(state): State<Arc<ServerState>>,
    request: Request,
) -> Response {
    let history = HistoryService::new(state.clone());
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let request_for_form = request;
    let fields = if content_type
        .to_ascii_lowercase()
        .starts_with("multipart/form-data")
    {
        match read_multipart_fields(request_for_form).await {
            Ok(fields) => fields,
            Err(response) => return response,
        }
    } else {
        let body = match axum::body::to_bytes(request_for_form.into_body(), 4 * 1024 * 1024).await {
            Ok(body) => body,
            Err(error) => return text_response(StatusCode::BAD_REQUEST, error.to_string()),
        };
        serde_urlencoded::from_bytes::<HashMap<String, String>>(&body).unwrap_or_default()
    };

    let query = match parse_history_query(&fields) {
        Ok(query) => query,
        Err(message) => return text_response(StatusCode::BAD_REQUEST, message),
    };
    match history.query(query).await {
        Ok(records) => json_response(StatusCode::OK, &records),
        Err(error) => progress_error(error),
    }
}

fn parse_history_query(fields: &HashMap<String, String>) -> Result<HistoryQueryDto, String> {
    let get = |name: &str| -> Option<&str> {
        fields
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    let page = match get("page") {
        Some(value) if !value.trim().is_empty() => value
            .trim()
            .parse::<i32>()
            .map_err(|_| "The value is not a valid number.".to_string())?,
        _ => 1,
    };
    let parse_time = |name: &str| -> Result<Option<Timestamp>, String> {
        match get(name) {
            Some(value) if !value.trim().is_empty() => Timestamp::parse(value)
                .map(Some)
                .ok_or_else(|| "The value is not a valid date and time.".to_string()),
            _ => Ok(None),
        }
    };
    let parse_bool = |name: &str| -> Result<Option<bool>, String> {
        match get(name) {
            Some(value) if !value.trim().is_empty() => parse_dotnet_bool(value)
                .map(Some)
                .ok_or_else(|| "The value is not a valid boolean.".to_string()),
            _ => Ok(None),
        }
    };
    let tags = match get("tags") {
        Some(value) if !value.trim().is_empty() => Some(
            serde_json::from_str::<Vec<String>>(value)
                .map_err(|_| "Tags must be a JSON array of strings.".to_string())?,
        ),
        _ => None,
    };
    let types = match get("types") {
        Some(value) if !value.trim().is_empty() => ProfileTypeFilter::parse(value)
            .map_err(|_| "The value is not a valid profile type filter.".to_string())?,
        _ => ProfileTypeFilter::ALL,
    };
    Ok(HistoryQueryDto {
        tags,
        only_untagged: parse_bool("onlyUntagged")?.unwrap_or(false),
        page,
        before: parse_time("before")?,
        after: parse_time("after")?,
        modified_after: parse_time("modifiedAfter")?,
        types,
        search_text: get("searchText").map(ToString::to_string),
        search_titles: parse_bool("searchTitles")?.unwrap_or(false),
        starred: parse_bool("starred")?,
        sort_by_last_accessed: parse_bool("sortByLastAccessed")?.unwrap_or(false),
    })
}

pub(super) async fn update_history(
    State(state): State<Arc<ServerState>>,
    AxumPath((type_text, hash)): AxumPath<(String, String)>,
    body: Bytes,
) -> Response {
    let profile_type = match ProfileType::parse(&type_text) {
        Some(value) => value,
        None => {
            return text_response(
                StatusCode::BAD_REQUEST,
                "The value is not a valid profile type.",
            );
        }
    };
    let dto: crate::core::model::HistoryRecordUpdateDto = match serde_json::from_slice(&body) {
        Ok(dto) => dto,
        Err(_) => {
            return text_response(
                StatusCode::BAD_REQUEST,
                "The JSON value could not be converted.",
            );
        }
    };
    let history = HistoryService::new(state);
    match history.update_record(profile_type, &hash, dto).await {
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Ok(Some(outcome)) if outcome.updated => {
            response_with_update_dto(StatusCode::OK, &outcome.server)
        }
        Ok(Some(outcome)) => response_with_update_dto(StatusCode::CONFLICT, &outcome.server),
        Err(error) => progress_error(error),
    }
}

pub(super) async fn get_history(
    State(state): State<Arc<ServerState>>,
    AxumPath(profile_id): AxumPath<String>,
) -> Response {
    if profile_id.trim().is_empty() {
        return text_response(StatusCode::BAD_REQUEST, "profileId is required");
    }
    let history = HistoryService::new(state);
    match history.get_record_by_profile_id(&profile_id).await {
        Ok(Some(record)) => json_response(StatusCode::OK, &record),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => progress_error(error),
    }
}

pub(super) async fn get_history_data(
    State(state): State<Arc<ServerState>>,
    AxumPath(profile_id): AxumPath<String>,
) -> Response {
    if profile_id.trim().is_empty() {
        return text_response(StatusCode::BAD_REQUEST, "profileId is required");
    }
    let history = HistoryService::new(state);
    let transfer = match history.get_transfer_data(&profile_id).await {
        Ok(Some(transfer)) => transfer,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => return progress_error(error),
    };
    let metadata = match tokio::fs::metadata(&transfer.path).await {
        Ok(metadata) => metadata,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let file = match tokio::fs::File::open(&transfer.path).await {
        Ok(file) => file,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let content_type = mime_guess::from_path(&transfer.path)
        .first_or_octet_stream()
        .to_string();
    let file_name = file_name_string(&transfer.path);
    let mut response = Response::new(Body::from_stream(ReaderStream::new(file)));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_str(&content_type)
            .unwrap_or_else(|_| header::HeaderValue::from_static("application/octet-stream")),
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        header::HeaderValue::from_str(&metadata.len().to_string())
            .unwrap_or_else(|_| header::HeaderValue::from_static("0")),
    );
    let disposition = content_disposition(&file_name);
    if let Ok(value) = header::HeaderValue::from_str(&disposition) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, value);
    }
    if let Ok(value) = header::HeaderValue::from_str(&transfer.hash) {
        response
            .headers_mut()
            .insert(TRANSFER_DATA_HASH_HEADER, value);
    }
    response
}

pub(super) async fn statistics(State(state): State<Arc<ServerState>>) -> Response {
    let history = HistoryService::new(state);
    match history.statistics().await {
        Ok(value) => json_response(StatusCode::OK, &value),
        Err(error) => progress_error(error),
    }
}

pub(super) async fn clear_history(State(state): State<Arc<ServerState>>) -> Response {
    let history = HistoryService::new(state);
    match history.clear_all().await {
        Ok(deleted) => json_response(StatusCode::OK, &json!({ "deleted": deleted })),
        Err(error) => progress_error(error),
    }
}

pub(super) fn progress_error(error: HistoryError) -> Response {
    match error {
        HistoryError::BadRequest(message) => text_response(StatusCode::BAD_REQUEST, message),
        HistoryError::NotFound => StatusCode::NOT_FOUND.into_response(),
        HistoryError::Conflict(dto) => json_response(StatusCode::CONFLICT, &dto),
        HistoryError::Unprocessable(detail) => {
            let mut response = json_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                &json!({
                    "title": "History transfer data is invalid",
                    "status": 422,
                    "detail": detail,
                    "code": "history_data_invalid",
                }),
            );
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("application/problem+json; charset=utf-8"),
            );
            response
        }
        HistoryError::Internal(error) => {
            tracing::error!("history operation failed: {error:#}");
            text_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Internal server error: {error}"),
            )
        }
    }
}

fn response_with_update_dto(status: StatusCode, record: &HistoryRecordDto) -> Response {
    let dto = crate::core::model::HistoryRecordUpdateDto {
        tags: record.tags.clone(),
        title: record.title.clone(),
        starred: Some(record.starred),
        pinned: Some(record.pinned),
        is_delete: Some(record.is_deleted),
        version: Some(record.version),
        last_modified: Some(Timestamp::from_utc(record.last_modified.utc())),
        last_accessed: Some(Timestamp::from_utc(record.last_accessed.utc())),
    };
    json_response(status, &dto)
}

async fn read_multipart_fields(request: Request) -> Result<HashMap<String, String>, Response> {
    let mut multipart = Multipart::from_request(request, &())
        .await
        .map_err(|error| text_response(StatusCode::BAD_REQUEST, error.to_string()))?;
    let mut fields = HashMap::new();
    loop {
        let field = multipart
            .next_field()
            .await
            .map_err(|error| text_response(StatusCode::BAD_REQUEST, error.to_string()))?;
        let Some(field) = field else {
            break;
        };
        let Some(name) = field.name().map(ToString::to_string) else {
            continue;
        };
        let text = field
            .text()
            .await
            .map_err(|error| text_response(StatusCode::BAD_REQUEST, error.to_string()))?;
        fields.insert(name, text);
    }
    Ok(fields)
}

pub(super) fn parse_dotnet_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_form_parses_official_multipart_names() {
        let mut fields = HashMap::new();
        fields.insert("Page".into(), "2".into());
        fields.insert("Types".into(), "All".into());
        fields.insert("SearchText".into(), "hello".into());
        fields.insert("Starred".into(), "True".into());
        let query = parse_history_query(&fields).unwrap();
        assert_eq!(query.page, 2);
        assert_eq!(query.search_text.as_deref(), Some("hello"));
        assert_eq!(query.starred, Some(true));
    }
}
