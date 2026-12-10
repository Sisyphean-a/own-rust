//! 官方 SyncClipboard HTTP / WebDAV API 路由。

mod history;
mod history_upload;
mod response;
mod webdav;

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{any, get, patch, post};

use crate::server::auth::require_basic_auth;
use crate::server::signalr;
use crate::server::state::ServerState;

use history::{
    clear_history, get_history, get_history_data, query_history, statistics, update_history,
};
use history_upload::upload_history;
use webdav::{
    capabilities, current_profile, file_folder, file_item, root, server_time, server_version,
};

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
