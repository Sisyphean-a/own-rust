//! Basic 认证中间件，行为对齐官方 `BasicAuthenticationHandler`。

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use subtle::ConstantTimeEq;

use crate::server::state::ServerState;

pub async fn require_basic_auth(
    State(state): State<Arc<ServerState>>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if authenticate(&state, request.headers().get(header::AUTHORIZATION)) {
        return next.run(request).await;
    }

    let mut response = StatusCode::UNAUTHORIZED.into_response();
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"SyncClipboard\""),
    );
    response
}

fn authenticate(state: &ServerState, header: Option<&HeaderValue>) -> bool {
    let Some(header) = header else {
        return false;
    };
    let Ok(text) = header.to_str() else {
        return false;
    };
    let Some((scheme, token)) = text.split_once(' ') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("Basic") {
        return false;
    }
    let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(token.trim()) else {
        return false;
    };
    let Ok(credentials) = String::from_utf8(decoded) else {
        return false;
    };
    let Some((username, password)) = credentials.split_once(':') else {
        return false;
    };
    let username_ok = username.as_bytes().ct_eq(state.config.username.as_bytes());
    let password_ok = password.as_bytes().ct_eq(state.config.password.as_bytes());
    bool::from(username_ok & password_ok)
}
