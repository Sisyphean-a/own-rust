//! 配置文件双向同步 HTTP 接口。

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::extract::{Query, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;

use crate::core::file_sync::{Change, MAX_FILE_SIZE};
use crate::core::hash;
use crate::server::file_sync::ApplyOutcome;
use crate::server::state::ServerState;

use super::response::{json_response, text_response};

/// 允许单个 4 MiB 文件的标准 Base64 编码及有限元数据开销。
const MAX_CHANGE_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_BASE64_ENCODED_LEN: usize = MAX_FILE_SIZE.div_ceil(3) * 4;

#[derive(Deserialize)]
pub(super) struct HistoryQuery {
    task: String,
    path: String,
}

#[derive(Deserialize)]
pub(super) struct DataQuery {
    hash: String,
}

pub(super) async fn list_file_sync_heads(State(state): State<Arc<ServerState>>) -> Response {
    let store = state.file_sync.clone();
    match tokio::task::spawn_blocking(move || store.list_heads()).await {
        Ok(Ok(heads)) => json_response(StatusCode::OK, &heads),
        Ok(Err(error)) => internal_error(error),
        Err(error) => internal_error(error),
    }
}

pub(super) async fn get_file_sync_history(
    State(state): State<Arc<ServerState>>,
    Query(query): Query<HistoryQuery>,
) -> Response {
    if query.task.trim().is_empty() || query.path.trim().is_empty() {
        return text_response(StatusCode::BAD_REQUEST, "task and path are required");
    }
    let store = state.file_sync.clone();
    let task = query.task;
    let path = query.path;
    match tokio::task::spawn_blocking(move || store.history(&task, &path)).await {
        Ok(Ok(history)) => json_response(StatusCode::OK, &history),
        Ok(Err(error)) => internal_error(error),
        Err(error) => internal_error(error),
    }
}

pub(super) async fn get_file_sync_data(
    State(state): State<Arc<ServerState>>,
    Query(query): Query<DataQuery>,
) -> Response {
    let normalized = match hash::normalize_required_sha256(&query.hash) {
        Ok(hash) => hash,
        Err(message) => return text_response(StatusCode::BAD_REQUEST, message),
    };
    let store = state.file_sync.clone();
    match tokio::task::spawn_blocking(move || store.read_data(&normalized)).await {
        Ok(Ok(Some(bytes))) => raw_data_response(bytes),
        Ok(Ok(None)) => StatusCode::NOT_FOUND.into_response(),
        Ok(Err(error)) => internal_error(error),
        Err(error) => internal_error(error),
    }
}

pub(super) async fn apply_file_sync_change(
    State(state): State<Arc<ServerState>>,
    request: Request,
) -> Response {
    let body = match to_bytes(request.into_body(), MAX_CHANGE_BODY_BYTES).await {
        Ok(body) => body,
        Err(_) => {
            return text_response(StatusCode::PAYLOAD_TOO_LARGE, "Request body is too large");
        }
    };
    let change = match serde_json::from_slice::<Change>(&body) {
        Ok(change) => change,
        Err(error) => {
            return text_response(
                StatusCode::BAD_REQUEST,
                format!("Invalid change payload: {error}"),
            );
        }
    };
    let Change {
        task,
        path,
        base,
        device,
        edit_source,
        data,
    } = change;
    if task.trim().is_empty() || path.trim().is_empty() {
        return text_response(StatusCode::BAD_REQUEST, "task and path are required");
    }
    if base < 0 {
        return text_response(StatusCode::BAD_REQUEST, "base must be non-negative");
    }
    let decoded = match decode_change_data(data.as_deref()) {
        Ok(decoded) => decoded,
        Err(response) => return response,
    };

    let store = state.file_sync.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        store.apply_edit(
            &task,
            &path,
            base,
            &device,
            decoded.as_deref(),
            edit_source.as_deref(),
        )
    })
    .await;
    match outcome {
        Ok(Ok(ApplyOutcome::Applied(head))) => json_response(StatusCode::OK, &head),
        Ok(Ok(ApplyOutcome::Conflict(Some(head)))) => json_response(StatusCode::CONFLICT, &head),
        Ok(Ok(ApplyOutcome::Conflict(None))) => StatusCode::CONFLICT.into_response(),
        Ok(Err(error)) => internal_error(error),
        Err(error) => internal_error(error),
    }
}

fn decode_change_data(data: Option<&str>) -> Result<Option<Vec<u8>>, Response> {
    let Some(encoded) = data else {
        return Ok(None);
    };
    if encoded.len() > MAX_BASE64_ENCODED_LEN {
        return Err(file_too_large());
    }
    let bytes = STANDARD.decode(encoded).map_err(|error| {
        text_response(
            StatusCode::BAD_REQUEST,
            format!("Invalid base64 data: {error}"),
        )
    })?;
    if bytes.len() > MAX_FILE_SIZE {
        return Err(file_too_large());
    }
    Ok(Some(bytes))
}

fn raw_data_response(bytes: Vec<u8>) -> Response {
    let length = bytes.len();
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(value) = header::HeaderValue::from_str(&length.to_string()) {
        response.headers_mut().insert(header::CONTENT_LENGTH, value);
    }
    response
}

fn file_too_large() -> Response {
    text_response(
        StatusCode::PAYLOAD_TOO_LARGE,
        "File exceeds the 4 MiB limit",
    )
}

fn internal_error(error: impl std::fmt::Display) -> Response {
    tracing::error!("file sync operation failed: {error}");
    text_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("Internal server error: {error}"),
    )
}
