use std::sync::Arc;

use axum::extract::{Path as AxumPath, Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;

use crate::APP_VERSION;
use crate::core::model::{ProfileDto, ServerCapabilitiesDto, Timestamp};
use crate::server::history::HistoryService;
use crate::server::state::{ServerState, validate_existing_file_name};

use super::history::progress_error;
use super::response::{file_response, json_response, text_response};

pub(super) async fn root(method: Method) -> Response {
    match method {
        // 官方 MVC 对字符串使用 text/plain 输出。
        Method::GET => text_response(StatusCode::OK, "Server is running."),
        m if m.as_str() == "PROPFIND" => StatusCode::OK.into_response(),
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

pub(super) async fn file_folder(State(state): State<Arc<ServerState>>, method: Method) -> Response {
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

pub(super) async fn file_item(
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

pub(super) async fn current_profile(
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

pub(super) async fn server_time(method: Method) -> Response {
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    json_response(StatusCode::OK, &Timestamp::local_now())
}

pub(super) async fn server_version(method: Method) -> Response {
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    text_response(StatusCode::OK, APP_VERSION)
}

pub(super) async fn capabilities(method: Method) -> Response {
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
