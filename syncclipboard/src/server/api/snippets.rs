//! 密文快照的 HTTP CAS 接口。

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::Response;

use crate::server::snippets::{MAX_SNIPPET_BYTES, SwapOutcome};
use crate::server::state::ServerState;

use super::response::text_response;

const REVISION_HEADER: &str = "x-revision";

pub(super) async fn get_snippets(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
) -> Response {
    let requested_revision = match parse_revision(&headers) {
        Ok(revision) => revision,
        Err(response) => return response,
    };
    let store = state.snippets.clone();
    let snapshot =
        match tokio::task::spawn_blocking(move || store.snapshot(requested_revision)).await {
            Ok(Ok(snapshot)) => snapshot,
            Ok(Err(error)) => return internal_error(error),
            Err(error) => return internal_error(error),
        };
    if requested_revision == Some(snapshot.revision) {
        return empty_response(StatusCode::NOT_MODIFIED, snapshot.revision);
    }

    let length = snapshot.data.len();
    let mut response = Response::new(Body::from(snapshot.data));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(value) = HeaderValue::from_str(&length.to_string()) {
        response.headers_mut().insert(header::CONTENT_LENGTH, value);
    }
    set_revision_header(&mut response, snapshot.revision);
    response
}

pub(super) async fn put_snippets(
    State(state): State<Arc<ServerState>>,
    request: Request,
) -> Response {
    let expected_revision = match parse_revision(request.headers()) {
        Ok(Some(revision)) => revision,
        Ok(None) => return bad_request("x-revision header is required"),
        Err(response) => return response,
    };
    let body = match to_bytes(request.into_body(), MAX_SNIPPET_BYTES).await {
        Ok(body) => body,
        Err(_) => return payload_too_large(),
    };
    if body.is_empty() {
        return bad_request("Snippet body must not be empty");
    }

    let store = state.snippets.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        store.compare_and_swap(expected_revision, body.as_ref())
    })
    .await;
    match outcome {
        Ok(Ok(SwapOutcome::Updated { revision })) => empty_response(StatusCode::OK, revision),
        Ok(Ok(SwapOutcome::Conflict { revision })) => {
            empty_response(StatusCode::CONFLICT, revision)
        }
        Ok(Err(error)) => internal_error(error),
        Err(error) => internal_error(error),
    }
}

fn parse_revision(headers: &HeaderMap) -> Result<Option<u64>, Response> {
    let Some(value) = headers.get(REVISION_HEADER) else {
        return Ok(None);
    };
    let Ok(text) = value.to_str() else {
        return Err(bad_request("x-revision must be a decimal u64"));
    };
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(bad_request("x-revision must be a decimal u64"));
    }
    text.parse::<u64>()
        .map(Some)
        .map_err(|_| bad_request("x-revision must be a decimal u64"))
}

fn empty_response(status: StatusCode, revision: u64) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    set_revision_header(&mut response, revision);
    response
}

fn set_revision_header(response: &mut Response, revision: u64) {
    let name = HeaderName::from_static(REVISION_HEADER);
    let value =
        HeaderValue::from_str(&revision.to_string()).expect("十进制快照版本号应可转换为响应头");
    response.headers_mut().insert(name, value);
}

fn bad_request(message: &'static str) -> Response {
    text_response(StatusCode::BAD_REQUEST, message)
}

fn payload_too_large() -> Response {
    let limit_mib = MAX_SNIPPET_BYTES / (1024 * 1024);
    text_response(
        StatusCode::PAYLOAD_TOO_LARGE,
        format!("Snippet exceeds the {limit_mib} MiB limit"),
    )
}

fn internal_error(error: impl std::fmt::Display) -> Response {
    tracing::error!("snippet operation failed: {error}");
    text_response(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
}
