//! 官方 SyncClipboard HTTP / WebDAV API 路由。

mod file_sync;
mod history;
mod history_upload;
mod response;
mod snippets;
mod webdav;

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{any, get, patch, post};

use crate::server::auth::require_basic_auth;
use crate::server::signalr;
use crate::server::state::ServerState;

use file_sync::{
    apply_file_sync_change, get_file_sync_data, get_file_sync_history, list_file_sync_heads,
};
use history::{
    clear_history, get_history, get_history_data, query_history, statistics, update_history,
};
use history_upload::upload_history;
use snippets::{get_snippets, put_snippets};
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
        .route("/api/file-sync/heads", get(list_file_sync_heads))
        .route("/api/file-sync/history", get(get_file_sync_history))
        .route("/api/file-sync/data", get(get_file_sync_data))
        .route("/api/file-sync/change", post(apply_file_sync_change))
        .route("/api/snippets", get(get_snippets).put(put_snippets))
        .merge(signalr::router())
        .layer(DefaultBodyLimit::disable())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_basic_auth,
        ))
        .with_state(state)
}
