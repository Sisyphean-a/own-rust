//! Basic 认证中间件，行为对齐官方 `BasicAuthenticationHandler`。

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;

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
    if !text.to_ascii_lowercase().starts_with("basic") {
        return false;
    }
    let token = text.get("Basic ".len()..).unwrap_or_default().trim();
    let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(token) else {
        return false;
    };
    let Ok(credentials) = String::from_utf8(decoded) else {
        return false;
    };
    let mut parts = credentials.split(':');
    let Some(username) = parts.next() else {
        return false;
    };
    let Some(password) = parts.next() else {
        return false;
    };
    username == state.config.username && password == state.config.password
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_standard_basic_header() {
        let token = base64::engine::general_purpose::STANDARD.encode("user:pass");
        assert_eq!(
            String::from_utf8(
                base64::engine::general_purpose::STANDARD
                    .decode(token)
                    .unwrap()
            )
            .unwrap(),
            "user:pass"
        );
    }
}
