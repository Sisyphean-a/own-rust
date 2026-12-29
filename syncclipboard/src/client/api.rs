//! 官方 SyncClipboard 服务端 API 客户端（HTTP + WebDAV + 历史协议）。

mod current;
mod history;

pub use history::{UpdateHistoryResult, UploadHistoryResult};

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Method, StatusCode, Url};

use crate::core::model::{HistoryRecordUpdateDto, ProfileDto, ServerCapabilitiesDto, Timestamp};

const USER_AGENT: &str = "SyncClipboard";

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

    #[cfg(feature = "gui")]
    pub(crate) fn snippets_request(
        &self,
        method: reqwest::Method,
    ) -> ApiResult<reqwest::RequestBuilder> {
        Ok(self
            .http
            .request(method, self.endpoint("api/snippets")?)
            .header(AUTHORIZATION, self.authorization.clone()))
    }

    pub(crate) fn file_request(
        &self,
        method: reqwest::Method,
        route: &str,
    ) -> ApiResult<reqwest::RequestBuilder> {
        Ok(self
            .http
            .request(method, self.endpoint(&format!("api/file-sync/{route}"))?)
            .header(AUTHORIZATION, self.authorization.clone()))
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
