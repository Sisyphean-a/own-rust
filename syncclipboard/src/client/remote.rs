//! 远程存储适配器：官方 SyncClipboard、WebDAV、S3。
//!
//! 官方适配器支持历史同步与 SignalR；WebDAV/S3 只同步当前 profile，
//! 与官方客户端的 StorageBasedServer 行为一致。

mod s3;

pub use s3::S3Client;

use std::path::Path;

use anyhow::Result;

use crate::client::api::{ApiResult, ClientApiError, OfficialClient};
use crate::client::config::{ServerAccount, ServerType};
use crate::core::model::{ProfileDto, ServerCapabilitiesDto};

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
