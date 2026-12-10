//! 官方 SyncClipboard 服务端 API 客户端（HTTP + WebDAV + 历史协议）。

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderValue};
use reqwest::multipart::{Form, Part};
use reqwest::{Method, StatusCode, Url};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

use crate::core::model::{
    FileHashInfo, HistoryQueryDto, HistoryRecordDto, HistoryRecordUpdateDto, ProfileDto,
    ServerCapabilitiesDto, TRANSFER_DATA_HASH_HEADER, Timestamp, normalize_sha256,
};
const USER_AGENT: &str = "SyncClipboard";
const HISTORY_PAGE_SIZE: i64 = 50;

const PATH_SEGMENT: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}')
    .add(b'/')
    .add(b'%')
    .add(b'\\')
    .add(b':');

#[derive(Debug, thiserror::Error)]
pub enum ClientApiError {
    #[error("网络错误: {0}")]
    Network(#[from] reqwest::Error),
    #[error("服务端返回 HTTP {status}: {body}")]
    Http { status: u16, body: String },
    #[error("协议数据错误: {0}")]
    Data(String),
    #[error("历史记录冲突")]
    HistoryConflict {
        server: Option<HistoryRecordUpdateDto>,
    },
    #[error("历史记录不存在")]
    HistoryNotFound,
    #[error("历史传输数据被拒绝: {0}")]
    HistoryDataRejected(String),
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

pub type ApiResult<T> = std::result::Result<T, ClientApiError>;

#[derive(Debug)]
pub enum UploadHistoryResult {
    Uploaded(HistoryRecordDto),
    Conflict(Option<HistoryRecordUpdateDto>),
}

#[derive(Debug)]
pub enum UpdateHistoryResult {
    Updated(Option<HistoryRecordUpdateDto>),
    Conflict(Option<HistoryRecordUpdateDto>),
    NotFound,
}

#[derive(Clone)]
pub struct OfficialClient {
    base: Url,
    http: reqwest::Client,
    username: String,
    password: String,
    authorization: HeaderValue,
    ignore_certificate_errors: bool,
}

impl OfficialClient {
    pub async fn new(
        server_address: &str,
        username: &str,
        password: &str,
        ignore_certificate_errors: bool,
        timeout_seconds: u64,
        no_proxy: bool,
    ) -> Result<Self> {
        let normalized = crate::client::config::normalize_server_url(server_address)?;
        let mut base = Url::parse(&normalized)?;
        if !base.path().ends_with('/') {
            let path = format!("{}/", base.path());
            base.set_path(&path);
        }
        let loopback = base
            .host_str()
            .map(|host| {
                host.eq_ignore_ascii_case("localhost")
                    || host == "127.0.0.1"
                    || host == "::1"
                    || host == "[::1]"
            })
            .unwrap_or(false);
        let mut builder = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(if timeout_seconds == 0 {
                100
            } else {
                timeout_seconds
            }))
            .danger_accept_invalid_certs(ignore_certificate_errors);
        if no_proxy || loopback {
            builder = builder.no_proxy();
        }
        let http = builder.build().context("无法创建 HTTP 客户端")?;
        let token = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            format!("{username}:{password}"),
        );
        let authorization = HeaderValue::from_str(&format!("Basic {token}"))
            .map_err(|_| anyhow!("用户名或密码包含无效字符"))?;
        Ok(Self {
            base,
            http,
            username: username.to_string(),
            password: password.to_string(),
            authorization,
            ignore_certificate_errors,
        })
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    pub fn password(&self) -> &str {
        &self.password
    }

    pub fn base_url(&self) -> &Url {
        &self.base
    }

    pub fn authorization_header(&self) -> HeaderValue {
        self.authorization.clone()
    }

    pub fn ignore_certificate_errors(&self) -> bool {
        self.ignore_certificate_errors
    }

    fn endpoint(&self, relative: &str) -> ApiResult<Url> {
        self.base
            .join(relative)
            .map_err(|error| ClientApiError::Data(format!("无效的服务端路径: {error}")))
    }

    async fn check_status(response: reqwest::Response) -> ApiResult<reqwest::Response> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let body = response.text().await.unwrap_or_default();
        Err(ClientApiError::Http {
            status: status.as_u16(),
            body,
        })
    }

    pub async fn negotiate_signalr(&self) -> ApiResult<String> {
        let url = self.endpoint("SyncClipboardHub/negotiate?negotiateVersion=1")?;
        let response = self
            .http
            .post(url)
            .header(AUTHORIZATION, self.authorization.clone())
            .send()
            .await?;
        let response = Self::check_status(response).await?;
        let payload: serde_json::Value = response.json().await.map_err(|error| {
            ClientApiError::Data(format!("无效的 SignalR negotiate 响应: {error}"))
        })?;
        Ok(payload
            .get("connectionToken")
            .or_else(|| payload.get("connectionId"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string())
    }

    pub fn signalr_websocket_url(&self, token: &str) -> ApiResult<Url> {
        let mut url = self.base.clone();
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme)
            .map_err(|_| ClientApiError::Data("无法建立 WebSocket 地址".into()))?;
        let path = format!(
            "{}SyncClipboardHub",
            url.path().trim_end_matches('/').to_string() + "/"
        );
        url.set_path(&path);
        url.set_query(Some(&format!(
            "id={}",
            utf8_percent_encode(token, PATH_SEGMENT)
        )));
        Ok(url)
    }

    pub async fn test_connection(&self) -> ApiResult<()> {
        let response = self
            .http
            .request(
                Method::from_bytes(b"PROPFIND").expect("PROPFIND"),
                self.base.clone(),
            )
            .header("Depth", "1")
            .header(AUTHORIZATION, self.authorization.clone())
            .send()
            .await?;
        Self::check_status(response).await?;
        Ok(())
    }

    pub async fn initialize(&self) -> ApiResult<()> {
        let url = self.endpoint("file")?;
        let response = self
            .http
            .request(Method::from_bytes(b"MKCOL").expect("MKCOL"), url)
            .header(AUTHORIZATION, self.authorization.clone())
            .send()
            .await?;
        let status = response.status();
        if status.is_success()
            || status == StatusCode::METHOD_NOT_ALLOWED
            || status == StatusCode::CONFLICT
        {
            return Ok(());
        }
        let body = response.text().await.unwrap_or_default();
        Err(ClientApiError::Http {
            status: status.as_u16(),
            body,
        })
    }

    pub async fn get_capabilities(&self) -> ApiResult<ServerCapabilitiesDto> {
        let url = self.endpoint("api/capabilities")?;
        let response = self
            .http
            .get(url)
            .header(AUTHORIZATION, self.authorization.clone())
            .send()
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            let version = self.get_version().await?;
            if !server_version_at_least(&version, "3.1.1")? {
                return Err(ClientApiError::Other(format!(
                    "服务端版本 {version} 低于要求的 3.1.1，请升级服务端"
                )));
            }
            return Ok(ServerCapabilitiesDto {
                history_sync: true,
                history_tags: false,
                history_title: false,
            });
        }
        let response = Self::check_status(response).await?;
        let capabilities: ServerCapabilitiesDto = response
            .json()
            .await
            .map_err(|error| ClientApiError::Data(format!("无效的能力响应: {error}")))?;
        if !capabilities.history_sync {
            return Err(ClientApiError::Other("服务端不支持历史同步".into()));
        }
        Ok(capabilities)
    }

    pub async fn get_version(&self) -> ApiResult<String> {
        let url = self.endpoint("api/version")?;
        let response = self
            .http
            .get(url)
            .header(AUTHORIZATION, self.authorization.clone())
            .send()
            .await?;
        let response = Self::check_status(response).await?;
        response
            .text()
            .await
            .map(|text| text.trim().to_string())
            .map_err(|error| ClientApiError::Data(format!("无效的版本响应: {error}")))
    }

    pub async fn get_server_time(&self) -> ApiResult<Timestamp> {
        let url = self.endpoint("api/time")?;
        let response = self
            .http
            .get(url)
            .header(AUTHORIZATION, self.authorization.clone())
            .send()
            .await?;
        let response = Self::check_status(response).await?;
        response
            .json()
            .await
            .map_err(|error| ClientApiError::Data(format!("无效的时间响应: {error}")))
    }

    pub async fn get_current_profile(&self) -> ApiResult<Option<ProfileDto>> {
        let url = self.endpoint("SyncClipboard.json")?;
        let response = self
            .http
            .get(url)
            .header(AUTHORIZATION, self.authorization.clone())
            .send()
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let response = Self::check_status(response).await?;
        response
            .json()
            .await
            .map(Some)
            .map_err(|error| ClientApiError::Data(format!("无效的 profile 响应: {error}")))
    }

    pub async fn set_current_profile(&self, mut profile: ProfileDto) -> ApiResult<()> {
        if profile.synced_at.is_none() {
            profile.synced_at = Some(Timestamp::local_now());
        }
        let url = self.endpoint("SyncClipboard.json")?;
        let response = self
            .http
            .put(url)
            .header(AUTHORIZATION, self.authorization.clone())
            .header(CONTENT_TYPE, "application/json")
            .json(&profile)
            .send()
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Err(ClientApiError::HistoryNotFound);
        }
        Self::check_status(response).await?;
        Ok(())
    }

    pub async fn upload_file(&self, file_name: &str, local_path: &Path) -> ApiResult<()> {
        let encoded = utf8_percent_encode(file_name, PATH_SEGMENT).to_string();
        let url = self.endpoint(&format!("file/{encoded}"))?;
        let metadata = tokio::fs::metadata(local_path).await?;
        let file = tokio::fs::File::open(local_path).await?;
        let body = reqwest::Body::wrap_stream(ReaderStream::new(file));
        let response = self
            .http
            .put(url)
            .header(AUTHORIZATION, self.authorization.clone())
            .header(CONTENT_TYPE, "application/octet-stream")
            .header(CONTENT_LENGTH, metadata.len().to_string())
            .body(body)
            .send()
            .await?;
        Self::check_status(response).await?;
        Ok(())
    }

    pub async fn download_file(&self, file_name: &str, local_path: &Path) -> ApiResult<()> {
        let encoded = utf8_percent_encode(file_name, PATH_SEGMENT).to_string();
        let url = self.endpoint(&format!("file/{encoded}"))?;
        let response = self
            .http
            .get(url)
            .header(AUTHORIZATION, self.authorization.clone())
            .send()
            .await?;
        let response = Self::check_status(response).await?;
        save_response_to_file(response, local_path).await?;
        Ok(())
    }

    pub async fn cleanup_remote_temp_files(&self) -> ApiResult<()> {
        let url = self.endpoint("file")?;
        let response = self
            .http
            .delete(url)
            .header(AUTHORIZATION, self.authorization.clone())
            .send()
            .await?;
        if !response.status().is_success() && response.status() != StatusCode::NOT_FOUND {
            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            return Err(ClientApiError::Http { status, body });
        }
        // 目录删除后重新创建，保证后续上传可用。
        let _ = self.initialize().await;
        Ok(())
    }

    pub async fn query_history(&self, query: &HistoryQueryDto) -> ApiResult<Vec<HistoryRecordDto>> {
        let url = self.endpoint("api/history/query")?;
        let mut form = Form::new()
            .text("Page", query.page.max(1).to_string())
            .text(
                "Before",
                query
                    .before
                    .map(|value| value.format_dotnet())
                    .unwrap_or_default(),
            )
            .text(
                "After",
                query
                    .after
                    .map(|value| value.format_dotnet())
                    .unwrap_or_default(),
            )
            .text(
                "ModifiedAfter",
                query
                    .modified_after
                    .map(|value| value.format_dotnet())
                    .unwrap_or_default(),
            )
            .text("Types", query.types.to_string())
            .text("SearchText", query.search_text.clone().unwrap_or_default())
            .text(
                "Starred",
                query
                    .starred
                    .map(|value| if value { "True" } else { "False" }.to_string())
                    .unwrap_or_default(),
            )
            .text(
                "SortByLastAccessed",
                if query.sort_by_last_accessed {
                    "True"
                } else {
                    "False"
                },
            );
        if query.only_untagged {
            form = form.text("OnlyUntagged", "True");
        }
        if query.search_titles {
            form = form.text("SearchTitles", "True");
        }
        if let Some(tags) = &query.tags {
            form = form.text("Tags", serde_json::to_string(tags).unwrap_or_default());
        }
        let response = self
            .http
            .post(url)
            .header(AUTHORIZATION, self.authorization.clone())
            .multipart(form)
            .send()
            .await?;
        let response = Self::check_status(response).await?;
        response
            .json()
            .await
            .map_err(|error| ClientApiError::Data(format!("无效的历史查询响应: {error}")))
    }

    pub async fn get_all_history(&self) -> ApiResult<Vec<HistoryRecordDto>> {
        let mut result = Vec::new();
        let mut page = 1i64;
        loop {
            let query = HistoryQueryDto {
                page: page as i32,
                ..Default::default()
            };
            let batch = self.query_history(&query).await?;
            if batch.is_empty() {
                break;
            }
            let length = batch.len();
            result.extend(batch);
            if length < HISTORY_PAGE_SIZE as usize {
                break;
            }
            page += 1;
            if page > 10_000 {
                break;
            }
        }
        Ok(result)
    }

    pub async fn get_history_by_profile_id(
        &self,
        profile_id: &str,
    ) -> ApiResult<Option<HistoryRecordDto>> {
        let encoded = utf8_percent_encode(profile_id, PATH_SEGMENT).to_string();
        let url = self.endpoint(&format!("api/history/{encoded}"))?;
        let response = self
            .http
            .get(url)
            .header(AUTHORIZATION, self.authorization.clone())
            .send()
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let response = Self::check_status(response).await?;
        let dto: HistoryRecordDto = response
            .json()
            .await
            .map_err(|error| ClientApiError::Data(format!("无效的历史记录响应: {error}")))?;
        if dto.is_deleted {
            return Ok(None);
        }
        Ok(Some(dto))
    }

    pub async fn update_history(
        &self,
        profile_type: crate::core::model::ProfileType,
        hash: &str,
        update: &HistoryRecordUpdateDto,
    ) -> ApiResult<UpdateHistoryResult> {
        let type_segment = utf8_percent_encode(profile_type.as_str(), PATH_SEGMENT).to_string();
        let hash_segment = utf8_percent_encode(hash, PATH_SEGMENT).to_string();
        let url = self.endpoint(&format!("api/history/{type_segment}/{hash_segment}"))?;
        let response = self
            .http
            .patch(url)
            .header(AUTHORIZATION, self.authorization.clone())
            .json(update)
            .send()
            .await?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(UpdateHistoryResult::NotFound);
        }
        if status == StatusCode::CONFLICT {
            let server = response.json::<HistoryRecordUpdateDto>().await.ok();
            return Ok(UpdateHistoryResult::Conflict(server));
        }
        let response = Self::check_status(response).await?;
        let text = response.text().await.unwrap_or_default();
        let updated = if text.trim().is_empty() {
            None
        } else {
            serde_json::from_str::<HistoryRecordUpdateDto>(&text).ok()
        };
        Ok(UpdateHistoryResult::Updated(updated))
    }

    pub async fn upload_history(
        &self,
        dto: &HistoryRecordDto,
        transfer_data: Option<&FileHashInfo>,
    ) -> ApiResult<UploadHistoryResult> {
        let url = self.endpoint("api/history")?;
        let mut form = Form::new()
            .text("hash", dto.hash.clone())
            .text("type", dto.profile_type.as_str().to_string())
            .text("createTime", dto.create_time.format_dotnet())
            .text("lastModified", dto.last_modified.format_dotnet())
            .text("lastAccessed", dto.last_accessed.format_dotnet())
            .text("starred", dotnet_bool(dto.starred))
            .text("pinned", dotnet_bool(dto.pinned))
            .text("version", dto.version.to_string())
            .text("isDeleted", dotnet_bool(dto.is_deleted))
            .text("text", dto.text.clone())
            .text("size", dto.size.to_string())
            .text("hasData", dotnet_bool(dto.has_data));
        if let Some(title) = &dto.title {
            form = form.text("title", title.clone());
        }
        if let Some(tags) = &dto.tags {
            form = form.text("tags", serde_json::to_string(tags).unwrap_or_default());
        }

        let mut declared_hash = None;
        if let Some(file) = transfer_data {
            let normalized = normalize_sha256(Some(&file.hash))
                .map_err(ClientApiError::Data)?
                .ok_or_else(|| ClientApiError::Data("传输数据哈希无效".into()))?;
            let metadata = tokio::fs::metadata(&file.path).await?;
            let stream = tokio::fs::File::open(&file.path).await?;
            let file_name = file
                .path
                .file_name()
                .map(|value| value.to_string_lossy().to_string())
                .unwrap_or_else(|| "data.bin".to_string());
            let body = reqwest::Body::wrap_stream(ReaderStream::new(stream));
            let part = Part::stream_with_length(body, metadata.len())
                .file_name(file_name)
                .mime_str("application/octet-stream")
                .map_err(|error| ClientApiError::Data(error.to_string()))?;
            form = form.part("data", part);
            declared_hash = Some(normalized);
        }

        let mut request = self
            .http
            .post(url)
            .header(AUTHORIZATION, self.authorization.clone())
            .multipart(form);
        if let Some(hash) = declared_hash {
            request = request.header(TRANSFER_DATA_HASH_HEADER, hash);
        }

        let response = request.send().await?;
        let status = response.status();
        if status == StatusCode::CONFLICT {
            let server = response.json::<HistoryRecordUpdateDto>().await.ok();
            return Ok(UploadHistoryResult::Conflict(server));
        }
        if status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY {
            let body = response.text().await.unwrap_or_default();
            return Err(ClientApiError::HistoryDataRejected(body));
        }
        let response = Self::check_status(response).await?;
        let record = response
            .json()
            .await
            .map_err(|error| ClientApiError::Data(format!("无效的历史上传响应: {error}")))?;
        Ok(UploadHistoryResult::Uploaded(record))
    }

    pub async fn download_history_data(
        &self,
        profile_id: &str,
        local_path: &Path,
    ) -> ApiResult<Option<String>> {
        let encoded = utf8_percent_encode(profile_id, PATH_SEGMENT).to_string();
        let url = self.endpoint(&format!("api/history/{encoded}/data"))?;
        let response = self
            .http
            .get(url)
            .header(AUTHORIZATION, self.authorization.clone())
            .send()
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Err(ClientApiError::HistoryNotFound);
        }
        if response.status() == StatusCode::UNPROCESSABLE_ENTITY {
            let body = response.text().await.unwrap_or_default();
            return Err(ClientApiError::HistoryDataRejected(body));
        }
        let response = Self::check_status(response).await?;
        let expected = read_transfer_hash(response.headers())?;
        let temporary =
            local_path.with_extension(format!("{}.download", uuid::Uuid::new_v4().simple()));
        if let Some(parent) = local_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let mut file = tokio::fs::File::create(&temporary).await?;
        let mut hasher = Sha256::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            file.write_all(&chunk).await?;
            hasher.update(&chunk);
        }
        file.flush().await?;
        drop(file);
        let actual = hex::encode_upper(hasher.finalize());
        if let Some(expected) = &expected
            && !actual.eq_ignore_ascii_case(expected)
        {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(ClientApiError::HistoryDataRejected(format!(
                "下载的历史数据哈希不匹配，期望 {expected}，实际 {actual}"
            )));
        }
        if local_path.exists() {
            let _ = tokio::fs::remove_file(local_path).await;
        }
        tokio::fs::rename(&temporary, local_path).await?;
        Ok(Some(actual))
    }

    /// 通过 `PUT file/{name}` + `PUT SyncClipboard.json` 直接推送一对内容/数据。
    pub async fn push_current_with_data(
        &self,
        profile: &mut crate::core::profile::Profile,
        data: &FileHashInfo,
        cleanup_temp: bool,
    ) -> ApiResult<()> {
        if cleanup_temp {
            self.cleanup_remote_temp_files().await?;
        }
        let data_name = data
            .path
            .file_name()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_else(|| "data.bin".to_string());
        self.upload_file(&data_name, &data.path).await?;
        let mut dto = profile
            .to_dto()
            .await
            .map_err(|error| ClientApiError::Other(error.to_string()))?;
        dto.data_name = Some(data_name);
        dto.transfer_data_hash = Some(data.hash.clone());
        dto.has_data = true;
        self.set_current_profile(dto).await
    }
}

fn dotnet_bool(value: bool) -> String {
    if value { "True" } else { "False" }.to_string()
}

fn read_transfer_hash(headers: &reqwest::header::HeaderMap) -> ApiResult<Option<String>> {
    let values: Vec<_> = headers.get_all(TRANSFER_DATA_HASH_HEADER).iter().collect();
    if values.is_empty() {
        return Ok(None);
    }
    if values.len() != 1 {
        return Err(ClientApiError::Data(format!(
            "{TRANSFER_DATA_HASH_HEADER} must contain exactly one value"
        )));
    }
    let text = values[0]
        .to_str()
        .map_err(|_| ClientApiError::Data("传输数据哈希不是 UTF-8".into()))?;
    normalize_sha256(Some(text)).map_err(ClientApiError::Data)
}

async fn save_response_to_file(response: reqwest::Response, local_path: &Path) -> ApiResult<()> {
    if let Some(parent) = local_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let temporary =
        local_path.with_extension(format!("{}.download", uuid::Uuid::new_v4().simple()));
    let mut file = tokio::fs::File::create(&temporary).await?;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    drop(file);
    if local_path.exists() {
        let _ = tokio::fs::remove_file(local_path).await;
    }
    tokio::fs::rename(&temporary, local_path).await?;
    Ok(())
}

pub fn server_version_at_least(actual: &str, required: &str) -> ApiResult<bool> {
    let parse = |value: &str| -> Vec<u64> {
        value
            .split(['.', '-', '+'])
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect()
    };
    let actual = parse(actual);
    let required = parse(required);
    for (index, right) in required.iter().enumerate() {
        let left = actual.get(index).copied().unwrap_or(0);
        if left != *right {
            return Ok(left > *right);
        }
    }
    Ok(true)
}

pub fn history_record_id(dto: &ProfileDto) -> String {
    format!("{}-{}", dto.profile_type, dto.hash)
}

impl std::fmt::Debug for OfficialClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OfficialClient")
            .field("base", &self.base)
            .field("username", &self.username)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare_matches_official_fallback() {
        assert!(server_version_at_least("3.3.5", "3.1.1").unwrap());
        assert!(!server_version_at_least("3.1.0", "3.1.1").unwrap());
        assert!(server_version_at_least("3.2", "3.1.1").unwrap());
    }

    #[test]
    fn profile_ids_are_stable() {
        let dto = ProfileDto {
            profile_type: crate::core::model::ProfileType::Image,
            hash: "ABC".into(),
            ..Default::default()
        };
        assert_eq!(history_record_id(&dto), "Image-ABC");
    }
}
