use std::path::Path;

use futures_util::StreamExt;
use percent_encoding::utf8_percent_encode;
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE};
use reqwest::{Method, StatusCode};
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

use crate::core::model::{FileHashInfo, ProfileDto, Timestamp};

use super::{ApiResult, ClientApiError, OfficialClient, PATH_SEGMENT};

impl OfficialClient {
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
