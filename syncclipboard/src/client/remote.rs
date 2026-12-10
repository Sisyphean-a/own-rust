//! 远程存储适配器：官方 SyncClipboard、WebDAV、S3。
//!
//! 官方适配器支持历史同步与 SignalR；WebDAV/S3 只同步当前 profile，
//! 与官方客户端的 StorageBasedServer 行为一致。

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use hmac::{Hmac, Mac};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use reqwest::{Method, StatusCode, Url};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::client::api::{ApiResult, ClientApiError, OfficialClient};
use crate::client::config::{ServerAccount, ServerType};
use crate::core::model::{ProfileDto, ServerCapabilitiesDto};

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

#[derive(Clone)]
pub enum RemoteClient {
    Official(OfficialClient),
    WebDav(OfficialClient),
    S3(S3Client),
}

impl RemoteClient {
    pub async fn new(
        account: &ServerAccount,
        no_proxy: bool,
        timeout_seconds: u64,
        ignore_certificate_errors: bool,
    ) -> Result<Self> {
        match account.server_type {
            ServerType::Official => Ok(Self::Official(
                OfficialClient::new(
                    &account.server_address,
                    &account.user_name,
                    &account.password,
                    ignore_certificate_errors,
                    timeout_seconds,
                    no_proxy,
                )
                .await?,
            )),
            ServerType::Webdav => Ok(Self::WebDav(
                OfficialClient::new(
                    &account.server_address,
                    &account.user_name,
                    &account.password,
                    ignore_certificate_errors,
                    timeout_seconds,
                    no_proxy,
                )
                .await?,
            )),
            ServerType::S3 => Ok(Self::S3(
                S3Client::new(
                    account,
                    no_proxy,
                    timeout_seconds,
                    ignore_certificate_errors,
                )
                .await?,
            )),
        }
    }

    pub fn server_type(&self) -> ServerType {
        match self {
            Self::Official(_) => ServerType::Official,
            Self::WebDav(_) => ServerType::Webdav,
            Self::S3(_) => ServerType::S3,
        }
    }

    pub fn is_official(&self) -> bool {
        matches!(self, Self::Official(_))
    }

    pub fn official(&self) -> Option<&OfficialClient> {
        match self {
            Self::Official(client) => Some(client),
            _ => None,
        }
    }

    pub async fn test_connection(&self) -> ApiResult<()> {
        match self {
            Self::Official(client) | Self::WebDav(client) => client.test_connection().await,
            Self::S3(client) => client.test_connection().await,
        }
    }

    pub async fn initialize(&self) -> ApiResult<()> {
        match self {
            Self::Official(client) | Self::WebDav(client) => client.initialize().await,
            Self::S3(client) => client.initialize().await,
        }
    }

    pub async fn capabilities(&self) -> ApiResult<ServerCapabilitiesDto> {
        match self {
            Self::Official(client) => client.get_capabilities().await,
            _ => Ok(ServerCapabilitiesDto {
                history_sync: false,
                history_tags: false,
                history_title: false,
            }),
        }
    }

    pub async fn get_current_profile(&self) -> ApiResult<Option<ProfileDto>> {
        match self {
            Self::Official(client) | Self::WebDav(client) => client.get_current_profile().await,
            Self::S3(client) => client.get_current_profile().await,
        }
    }

    pub async fn set_current_profile(&self, dto: ProfileDto) -> ApiResult<()> {
        match self {
            Self::Official(client) | Self::WebDav(client) => client.set_current_profile(dto).await,
            Self::S3(client) => client.set_current_profile(dto).await,
        }
    }

    pub async fn upload_file(&self, file_name: &str, local_path: &Path) -> ApiResult<()> {
        match self {
            Self::Official(client) | Self::WebDav(client) => {
                client.upload_file(file_name, local_path).await
            }
            Self::S3(client) => client.upload_file(file_name, local_path).await,
        }
    }

    pub async fn download_file(&self, file_name: &str, local_path: &Path) -> ApiResult<()> {
        match self {
            Self::Official(client) | Self::WebDav(client) => {
                client.download_file(file_name, local_path).await
            }
            Self::S3(client) => client.download_file(file_name, local_path).await,
        }
    }

    pub async fn cleanup_remote_temp_files(&self) -> ApiResult<()> {
        match self {
            Self::Official(client) | Self::WebDav(client) => {
                client.cleanup_remote_temp_files().await
            }
            Self::S3(client) => client.cleanup_remote_temp_files().await,
        }
    }

    pub async fn push_current_with_data(
        &self,
        profile: &mut crate::core::profile::Profile,
        data: &crate::core::model::FileHashInfo,
        cleanup_temp: bool,
    ) -> ApiResult<()> {
        match self {
            Self::Official(client) | Self::WebDav(client) => {
                client
                    .push_current_with_data(profile, data, cleanup_temp)
                    .await
            }
            Self::S3(client) => {
                client
                    .push_current_with_data(profile, data, cleanup_temp)
                    .await
            }
        }
    }

    pub async fn get_history_by_profile_id(
        &self,
        profile_id: &str,
    ) -> ApiResult<Option<crate::core::model::HistoryRecordDto>> {
        match self {
            Self::Official(client) => client.get_history_by_profile_id(profile_id).await,
            _ => Err(unsupported_history()),
        }
    }

    pub async fn get_all_history(&self) -> ApiResult<Vec<crate::core::model::HistoryRecordDto>> {
        match self {
            Self::Official(client) => client.get_all_history().await,
            _ => Err(unsupported_history()),
        }
    }

    pub async fn upload_history(
        &self,
        dto: &crate::core::model::HistoryRecordDto,
        data: Option<&crate::core::model::FileHashInfo>,
    ) -> ApiResult<crate::client::api::UploadHistoryResult> {
        match self {
            Self::Official(client) => client.upload_history(dto, data).await,
            _ => Err(unsupported_history()),
        }
    }

    pub async fn update_history(
        &self,
        profile_type: crate::core::model::ProfileType,
        hash: &str,
        update: &crate::core::model::HistoryRecordUpdateDto,
    ) -> ApiResult<crate::client::api::UpdateHistoryResult> {
        match self {
            Self::Official(client) => client.update_history(profile_type, hash, update).await,
            _ => Err(unsupported_history()),
        }
    }

    pub async fn download_history_data(
        &self,
        profile_id: &str,
        local_path: &Path,
    ) -> ApiResult<Option<String>> {
        match self {
            Self::Official(client) => client.download_history_data(profile_id, local_path).await,
            _ => Err(unsupported_history()),
        }
    }

    pub async fn query_history(
        &self,
        query: &crate::core::model::HistoryQueryDto,
    ) -> ApiResult<Vec<crate::core::model::HistoryRecordDto>> {
        match self {
            Self::Official(client) => client.query_history(query).await,
            _ => Err(unsupported_history()),
        }
    }
}

fn unsupported_history() -> ClientApiError {
    ClientApiError::Other("当前存储适配器不支持历史同步".into())
}

#[derive(Clone)]
pub struct S3Client {
    http: reqwest::Client,
    endpoint: Url,
    bucket: String,
    region: String,
    prefix: String,
    access_key: String,
    secret_key: String,
    force_path_style: bool,
}

impl S3Client {
    pub async fn new(
        account: &ServerAccount,
        no_proxy: bool,
        timeout_seconds: u64,
        ignore_certificate_errors: bool,
    ) -> Result<Self> {
        if account.s3_bucket.trim().is_empty()
            || account.user_name.trim().is_empty()
            || account.password.is_empty()
        {
            bail!("S3 配置不完整");
        }
        let normalized = crate::client::config::normalize_server_url(&account.server_address)?;
        let endpoint = Url::parse(&normalized).context("S3 ServiceURL 无效")?;
        if endpoint.host_str().is_none() {
            bail!("S3 ServiceURL 缺少主机名");
        }
        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(if timeout_seconds == 0 {
                100
            } else {
                timeout_seconds
            }))
            .danger_accept_invalid_certs(ignore_certificate_errors);
        if no_proxy {
            builder = builder.no_proxy();
        }
        let http = builder.build().context("无法创建 S3 HTTP 客户端")?;
        Ok(Self {
            http,
            endpoint,
            bucket: account.s3_bucket.trim().to_string(),
            region: if account.s3_region.trim().is_empty() {
                "us-east-1".into()
            } else {
                account.s3_region.trim().to_string()
            },
            prefix: account
                .s3_object_prefix
                .replace('\\', "/")
                .trim_matches('/')
                .to_string(),
            access_key: account.user_name.clone(),
            secret_key: account.password.clone(),
            force_path_style: account.s3_force_path_style,
        })
    }

    fn key(&self, relative: &str) -> String {
        let relative = relative.replace('\\', "/").trim_matches('/').to_string();
        if self.prefix.is_empty() {
            relative
        } else if relative.is_empty() {
            self.prefix.clone()
        } else {
            format!("{}/{}", self.prefix, relative)
        }
    }

    fn path_style(&self) -> bool {
        self.force_path_style || !self.endpoint.path().trim_matches('/').is_empty()
    }

    fn bucket_base_path(&self) -> String {
        let prefix = self.endpoint.path().trim_end_matches('/');
        if self.path_style() {
            format!("{}/{}/", prefix, self.bucket)
        } else {
            format!("{prefix}/")
        }
    }

    fn request_parts(&self, key: Option<&str>, query: &[(&str, &str)]) -> (String, String, String) {
        let encoded_key = key
            .map(|key| aws_uri_encode(key, false))
            .unwrap_or_default();
        let base = if key.is_some() {
            self.bucket_base_path()
        } else {
            self.bucket_base_path().trim_end_matches('/').to_string() + "/"
        };
        let path = if encoded_key.is_empty() {
            base
        } else {
            format!("{base}{encoded_key}")
        };
        let host = if self.path_style() {
            endpoint_authority(&self.endpoint)
        } else {
            let port = self
                .endpoint
                .port()
                .map(|port| format!(":{port}"))
                .unwrap_or_default();
            format!(
                "{}.{}{}",
                self.bucket,
                self.endpoint.host_str().unwrap_or_default(),
                port
            )
        };
        let mut encoded_query: Vec<(String, String)> = query
            .iter()
            .map(|(key, value)| (aws_uri_encode(key, true), aws_uri_encode(value, true)))
            .collect();
        encoded_query.sort();
        let query_string = encoded_query
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("&");
        let url = format!(
            "{}://{}{}{}",
            self.endpoint.scheme(),
            host,
            path,
            if query_string.is_empty() {
                String::new()
            } else {
                format!("?{query_string}")
            }
        );
        (url, path, query_string)
    }

    async fn signed_request(
        &self,
        method: Method,
        key: Option<&str>,
        query: &[(&str, &str)],
        body: Option<Vec<u8>>,
        content_type: Option<&str>,
    ) -> ApiResult<reqwest::Response> {
        let (url, path, query_string) = self.request_parts(key, query);
        let host = if self.path_style() {
            endpoint_authority(&self.endpoint)
        } else {
            let port = self
                .endpoint
                .port()
                .map(|port| format!(":{port}"))
                .unwrap_or_default();
            format!(
                "{}.{}{}",
                self.bucket,
                self.endpoint.host_str().unwrap_or_default(),
                port
            )
        };
        let payload = body.clone().unwrap_or_default();
        let payload_hash = hex::encode(Sha256::digest(&payload));
        let now = chrono::Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date = now.format("%Y%m%d").to_string();
        let canonical_headers =
            format!("host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical_request = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            method.as_str(),
            path,
            query_string,
            canonical_headers,
            signed_headers,
            payload_hash
        );
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex::encode(Sha256::digest(canonical_request.as_bytes()))
        );
        let signature = sign_v4(&self.secret_key, &date, &self.region, &string_to_sign);
        let authorization = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
            self.access_key
        );
        let mut request = self
            .http
            .request(method, &url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .header(AUTHORIZATION, authorization);
        if let Some(content_type) = content_type {
            request = request.header(CONTENT_TYPE, content_type);
        }
        if let Some(body) = body {
            request = request.body(body);
        }
        Ok(request.send().await?)
    }

    async fn check(response: reqwest::Response) -> ApiResult<reqwest::Response> {
        let status = response.status();
        if status.is_success() {
            Ok(response)
        } else {
            let body = response.text().await.unwrap_or_default();
            Err(ClientApiError::Http {
                status: status.as_u16(),
                body,
            })
        }
    }

    pub async fn test_connection(&self) -> ApiResult<()> {
        let prefix = self.prefix.clone();
        let response = self
            .signed_request(
                Method::GET,
                None,
                &[("list-type", "2"), ("max-keys", "1"), ("prefix", &prefix)],
                None,
                None,
            )
            .await?;
        Self::check(response).await?;
        Ok(())
    }

    pub async fn initialize(&self) -> ApiResult<()> {
        let marker = self.key("file/");
        let response = self
            .signed_request(Method::HEAD, Some(&marker), &[], None, None)
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            let response = self
                .signed_request(
                    Method::PUT,
                    Some(&marker),
                    &[],
                    Some(Vec::new()),
                    Some("application/x-directory"),
                )
                .await?;
            Self::check(response).await?;
        }
        Ok(())
    }

    pub async fn get_current_profile(&self) -> ApiResult<Option<ProfileDto>> {
        let key = self.key("SyncClipboard.json");
        let response = self
            .signed_request(Method::GET, Some(&key), &[], None, None)
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let response = Self::check(response).await?;
        response
            .json()
            .await
            .map(Some)
            .map_err(|error| ClientApiError::Data(format!("无效的 S3 profile 响应: {error}")))
    }

    pub async fn set_current_profile(&self, mut dto: ProfileDto) -> ApiResult<()> {
        if dto.synced_at.is_none() {
            dto.synced_at = Some(crate::core::model::Timestamp::local_now());
        }
        let body = serde_json::to_vec(&dto)
            .map_err(|error| ClientApiError::Data(format!("序列化 profile 失败: {error}")))?;
        let key = self.key("SyncClipboard.json");
        let response = self
            .signed_request(
                Method::PUT,
                Some(&key),
                &[],
                Some(body),
                Some("application/json"),
            )
            .await?;
        Self::check(response).await?;
        Ok(())
    }

    pub async fn upload_file(&self, file_name: &str, local_path: &Path) -> ApiResult<()> {
        let body = tokio::fs::read(local_path).await?;
        let key = self.key(&format!("file/{file_name}"));
        let response = self
            .signed_request(
                Method::PUT,
                Some(&key),
                &[],
                Some(body),
                Some("application/octet-stream"),
            )
            .await?;
        Self::check(response).await?;
        Ok(())
    }

    pub async fn download_file(&self, file_name: &str, local_path: &Path) -> ApiResult<()> {
        let key = self.key(&format!("file/{file_name}"));
        let response = self
            .signed_request(Method::GET, Some(&key), &[], None, None)
            .await?;
        let response = Self::check(response).await?;
        save_response(response, local_path).await
    }

    pub async fn cleanup_remote_temp_files(&self) -> ApiResult<()> {
        let prefix = self.key("file/");
        loop {
            let response = self
                .signed_request(
                    Method::GET,
                    None,
                    &[("list-type", "2"), ("prefix", &prefix)],
                    None,
                    None,
                )
                .await?;
            let response = Self::check(response).await?;
            let body = response.text().await?;
            let keys = parse_s3_keys(&body);
            if keys.is_empty() {
                break;
            }
            for key in keys {
                let response = self
                    .signed_request(Method::DELETE, Some(&key), &[], None, None)
                    .await?;
                Self::check(response).await?;
            }
        }
        Ok(())
    }

    pub async fn push_current_with_data(
        &self,
        profile: &mut crate::core::profile::Profile,
        data: &crate::core::model::FileHashInfo,
        cleanup_temp: bool,
    ) -> ApiResult<()> {
        if cleanup_temp {
            self.cleanup_remote_temp_files().await?;
        }
        self.upload_file(
            &data
                .path
                .file_name()
                .map(|value| value.to_string_lossy().to_string())
                .unwrap_or_else(|| "data.bin".into()),
            &data.path,
        )
        .await?;
        let mut dto = profile
            .to_dto()
            .await
            .map_err(|error| ClientApiError::Data(format!("profile 序列化失败: {error}")))?;
        dto.has_data = true;
        dto.data_name = data
            .path
            .file_name()
            .map(|value| value.to_string_lossy().to_string());
        dto.transfer_data_hash = Some(data.hash.clone());
        self.set_current_profile(dto).await
    }
}

async fn save_response(response: reqwest::Response, local_path: &Path) -> ApiResult<()> {
    if let Some(parent) = local_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let temporary =
        local_path.with_extension(format!("{}.download", uuid::Uuid::new_v4().simple()));
    let mut file = tokio::fs::File::create(&temporary).await?;
    let mut stream = response.bytes_stream();
    use futures_util::StreamExt;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    drop(file);
    if local_path.exists() {
        let _ = tokio::fs::remove_file(local_path).await;
    }
    tokio::fs::rename(temporary, local_path).await?;
    Ok(())
}

fn endpoint_authority(endpoint: &Url) -> String {
    let host = endpoint.host_str().unwrap_or_default();
    match endpoint.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    }
}

fn aws_uri_encode(value: &str, encode_slash: bool) -> String {
    let mut out = String::new();
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'.' | b'_' | b'~') {
            out.push(*byte as char);
        } else if *byte == b'/' && !encode_slash {
            out.push('/');
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

fn sign_v4(secret: &str, date: &str, region: &str, string_to_sign: &str) -> String {
    let key = format!("AWS4{secret}");
    let date_key = hmac_sha256(key.as_bytes(), date.as_bytes());
    let region_key = hmac_sha256(&date_key, region.as_bytes());
    let service_key = hmac_sha256(&region_key, b"s3");
    let signing_key = hmac_sha256(&service_key, b"aws4_request");
    hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes()))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC key");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn parse_s3_keys(xml: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<Key>") {
        rest = &rest[start + 5..];
        let Some(end) = rest.find("</Key>") else {
            break;
        };
        let key = &rest[..end];
        keys.push(
            key.replace("&amp;", "&")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&apos;", "'"),
        );
        rest = &rest[end + 6..];
    }
    keys
}

// 保留与官方 WebDAV 文件名一致的 URL 编码集合，供未来复用。
#[allow(dead_code)]
fn encode_webdav_path_segment(value: &str) -> String {
    utf8_percent_encode(value, PATH_SEGMENT).to_string()
}

#[allow(dead_code)]
fn _debug_authority(value: HeaderValue) -> String {
    value.to_str().unwrap_or_default().to_string()
}
