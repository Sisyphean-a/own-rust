use std::path::Path;

use futures_util::StreamExt;
use percent_encoding::utf8_percent_encode;
use reqwest::StatusCode;
use reqwest::header::AUTHORIZATION;
use reqwest::multipart::{Form, Part};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

use crate::core::model::{
    FileHashInfo, HistoryQueryDto, HistoryRecordDto, HistoryRecordUpdateDto,
    TRANSFER_DATA_HASH_HEADER, normalize_sha256,
};

use super::{ApiResult, ClientApiError, OfficialClient, PATH_SEGMENT};

const HISTORY_PAGE_SIZE: i64 = 50;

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

impl OfficialClient {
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
