//! 官方 SyncClipboard HTTP / WebDAV API 路由。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Path as AxumPath, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, patch, post};
use futures_util::StreamExt;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

use crate::APP_VERSION;
use crate::core::model::{
    HistoryQueryDto, HistoryRecordDto, ProfileDto, ProfileType, ProfileTypeFilter,
    ServerCapabilitiesDto, TRANSFER_DATA_HASH_HEADER, Timestamp, normalize_sha256,
};
use crate::core::profile::file_name_string;
use crate::server::auth::require_basic_auth;
use crate::server::history::{HistoryError, HistoryService};
use crate::server::signalr;
use crate::server::state::{ServerState, validate_existing_file_name};

pub fn router(state: Arc<ServerState>) -> Router {
    Router::new()
        .route("/", any(root))
        .route("/file", any(file_folder))
        .route("/file/", any(file_folder))
        .route("/file/{file_name}", any(file_item))
        .route("/SyncClipboard.json", any(current_profile))
        .route("/api/time", any(server_time))
        .route("/api/version", any(server_version))
        .route("/api/capabilities", any(capabilities))
        .route("/api/history", post(upload_history))
        .route("/api/history/query", post(query_history))
        .route("/api/history/statistics", get(statistics))
        .route("/api/history/clear", axum::routing::delete(clear_history))
        .route("/api/history/{profile_id}", get(get_history))
        .route("/api/history/{profile_id}/data", get(get_history_data))
        .route("/api/history/{type}/{hash}", patch(update_history))
        .merge(signalr::router())
        .layer(DefaultBodyLimit::disable())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_basic_auth,
        ))
        .with_state(state)
}

async fn root(method: Method) -> Response {
    match method {
        // 官方 MVC 对字符串使用 text/plain 输出。
        Method::GET => text_response(StatusCode::OK, "Server is running."),
        m if m.as_str() == "PROPFIND" => StatusCode::OK.into_response(),
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

async fn file_folder(State(state): State<Arc<ServerState>>, method: Method) -> Response {
    match method {
        Method::DELETE => {
            let path = state.config.file_dir();
            if path.exists()
                && let Err(error) = tokio::fs::remove_dir_all(&path).await
            {
                return text_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
            }
            state.invalidate_current_profile();
            StatusCode::OK.into_response()
        }
        m if m.as_str() == "PROPFIND" || m.as_str() == "MKCOL" => {
            if let Err(error) = tokio::fs::create_dir_all(state.config.file_dir()).await {
                return text_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
            }
            StatusCode::OK.into_response()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

async fn file_item(
    State(state): State<Arc<ServerState>>,
    AxumPath(file_name): AxumPath<String>,
    method: Method,
    request: Request,
) -> Response {
    if validate_existing_file_name(&file_name).is_err() {
        return text_response(StatusCode::BAD_REQUEST, "");
    }
    match method {
        Method::PUT => {
            let directory = state.config.file_dir();
            if let Err(error) = tokio::fs::create_dir_all(&directory).await {
                return text_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
            }
            let path = directory.join(&file_name);
            let mut file = match tokio::fs::File::create(&path).await {
                Ok(file) => file,
                Err(error) => {
                    return text_response(StatusCode::BAD_REQUEST, error.to_string());
                }
            };
            let mut stream = request.into_body().into_data_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        let _ = tokio::fs::remove_file(&path).await;
                        return text_response(StatusCode::BAD_REQUEST, error.to_string());
                    }
                };
                if let Err(error) = file.write_all(&chunk).await {
                    let _ = tokio::fs::remove_file(&path).await;
                    return text_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
                }
            }
            if let Err(error) = file.flush().await {
                return text_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
            }
            state.invalidate_current_profile();
            StatusCode::OK.into_response()
        }
        Method::GET | Method::HEAD => {
            let head = method == Method::HEAD;
            let history = HistoryService::new(state.clone());
            let path = match history.recent_transfer_file(&file_name).await {
                Ok(Some(path)) => path,
                Ok(None) => return StatusCode::NOT_FOUND.into_response(),
                Err(error) => {
                    return text_response(StatusCode::BAD_REQUEST, format!("{error:?}"));
                }
            };
            file_response(&path, head)
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

async fn current_profile(
    State(state): State<Arc<ServerState>>,
    method: Method,
    request: Request,
) -> Response {
    let history = HistoryService::new(state.clone());
    match method {
        Method::GET => match history.get_current_profile_dto().await {
            Ok(dto) => json_response(StatusCode::OK, &dto),
            Err(error) => progress_error(error),
        },
        Method::PUT => {
            let body = match axum::body::to_bytes(request.into_body(), 32 * 1024 * 1024).await {
                Ok(body) => body,
                Err(error) => return text_response(StatusCode::BAD_REQUEST, error.to_string()),
            };
            let dto: ProfileDto = match serde_json::from_slice(&body) {
                Ok(dto) => dto,
                Err(_) => {
                    return text_response(
                        StatusCode::BAD_REQUEST,
                        "The JSON value could not be converted.",
                    );
                }
            };
            match history.put_current_profile(dto).await {
                Ok(()) => StatusCode::OK.into_response(),
                Err(error) => progress_error(error),
            }
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

async fn server_time(method: Method) -> Response {
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    json_response(StatusCode::OK, &Timestamp::local_now())
}

async fn server_version(method: Method) -> Response {
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    text_response(StatusCode::OK, APP_VERSION)
}

async fn capabilities(method: Method) -> Response {
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    json_response(
        StatusCode::OK,
        &ServerCapabilitiesDto {
            history_sync: true,
            history_tags: true,
            history_title: true,
        },
    )
}

async fn query_history(State(state): State<Arc<ServerState>>, request: Request) -> Response {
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

async fn upload_history(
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

async fn update_history(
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

async fn get_history(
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

async fn get_history_data(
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

async fn statistics(State(state): State<Arc<ServerState>>) -> Response {
    let history = HistoryService::new(state);
    match history.statistics().await {
        Ok(value) => json_response(StatusCode::OK, &value),
        Err(error) => progress_error(error),
    }
}

async fn clear_history(State(state): State<Arc<ServerState>>) -> Response {
    let history = HistoryService::new(state);
    match history.clear_all().await {
        Ok(deleted) => json_response(StatusCode::OK, &json!({ "deleted": deleted })),
        Err(error) => progress_error(error),
    }
}

fn progress_error(error: HistoryError) -> Response {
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

fn parse_dotnet_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn json_response<T: serde::Serialize>(status: StatusCode, value: &T) -> Response {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"null".to_vec());
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json; charset=utf-8"),
    );
    response
}

fn text_response(status: StatusCode, body: impl Into<String>) -> Response {
    let body = body.into();
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

fn file_response(path: &Path, head: bool) -> Response {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let content_type = mime_guess::from_path(path)
        .first_or_octet_stream()
        .to_string();
    let body = if head {
        Body::empty()
    } else {
        match std::fs::File::open(path) {
            Ok(file) => Body::from_stream(ReaderStream::new(tokio::fs::File::from_std(file))),
            Err(_) => return StatusCode::NOT_FOUND.into_response(),
        }
    };
    let mut response = Response::new(body);
    if let Ok(value) = header::HeaderValue::from_str(&content_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        header::HeaderValue::from_str(&metadata.len().to_string())
            .unwrap_or_else(|_| header::HeaderValue::from_static("0")),
    );
    response
}

fn content_disposition(name: &str) -> String {
    let fallback = sanitize_header_filename(name);
    let encoded =
        percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC).to_string();
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

fn sanitize_header_filename(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii()
                && !character.is_ascii_control()
                && character != '"'
                && character != '\\'
            {
                character
            } else {
                '_'
            }
        })
        .collect()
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
