mod signing;

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::{Method, StatusCode, Url};
use tokio::io::AsyncWriteExt;

use crate::client::api::{ApiResult, ClientApiError};
use crate::client::config::ServerAccount;
use crate::core::model::ProfileDto;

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
