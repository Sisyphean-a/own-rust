//! 客户端配置与运行目录。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::core::filter::FileFilterConfig;
use crate::core::owner_filter::ClipboardOwnerFilterConfig;
use crate::core::text_filter::TextFilterConfig;

#[derive(Clone, Debug)]
pub struct AppPaths {
    pub root: PathBuf,
    pub config_file: PathBuf,
    pub data_dir: PathBuf,
    pub history_dir: PathBuf,
    pub database_path: PathBuf,
    pub temp_dir: PathBuf,
}

impl AppPaths {
    pub fn resolve(explicit_root: Option<PathBuf>) -> Result<Self> {
        let root = explicit_root
            .or_else(|| std::env::var_os("SYNCCLIPBOARD_DATA_DIR").map(PathBuf::from))
            .or_else(|| dirs::config_dir().map(|value| value.join("SyncClipboard").join("rust")))
            .unwrap_or_else(|| PathBuf::from(".").join("appdata"));
        let root = std::path::absolute(&root).unwrap_or(root);
        let data_dir = root.join("data");
        let history_dir = data_dir.join("history");
        let temp_dir = root.join("temp");
        for directory in [&root, &data_dir, &history_dir, &temp_dir] {
            std::fs::create_dir_all(directory)
                .with_context(|| format!("无法创建目录 {}", directory.display()))?;
        }
        Ok(Self {
            config_file: root.join("config.json"),
            database_path: data_dir.join("history.db"),
            root,
            data_dir,
            history_dir,
            temp_dir,
        })
    }

    pub fn built_in_server_content_root(&self) -> PathBuf {
        self.root.clone()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum ServerType {
    #[default]
    Official,
    Webdav,
    S3,
}

impl ServerType {
    pub fn parse(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "official" | "syncclipboard" => Ok(Self::Official),
            "webdav" | "web-dav" => Ok(Self::Webdav),
            "s3" => Ok(Self::S3),
            _ => bail!("不支持的服务器类型: {value}（可选 official/webdav/s3）"),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Official => "official",
            Self::Webdav => "webdav",
            Self::S3 => "s3",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ServerAccount {
    pub server_type: ServerType,
    pub server_address: String,
    pub user_name: String,
    pub password: String,
    pub delete_previous_files_on_push: bool,
    pub s3_bucket: String,
    pub s3_region: String,
    pub s3_object_prefix: String,
    pub s3_force_path_style: bool,
}

impl Default for ServerAccount {
    fn default() -> Self {
        Self {
            server_type: ServerType::Official,
            server_address: String::new(),
            user_name: String::new(),
            password: String::new(),
            delete_previous_files_on_push: true,
            s3_bucket: String::new(),
            s3_region: "us-east-1".into(),
            s3_object_prefix: "syncclipboard".into(),
            s3_force_path_style: false,
        }
    }
}

impl ServerAccount {
    pub fn normalized_address(&self) -> Result<String> {
        normalize_server_url(&self.server_address)
    }

    pub fn is_configured(&self) -> bool {
        if self.server_address.trim().is_empty() {
            return false;
        }
        if self.server_type == ServerType::S3 {
            return !self.s3_bucket.trim().is_empty()
                && !self.user_name.trim().is_empty()
                && !self.password.is_empty();
        }
        true
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SyncPrefs {
    pub sync_switch_on: bool,
    pub pull_switch_on: bool,
    pub push_switch_on: bool,
    pub history_sync_on: bool,
    pub enable_upload_text: bool,
    pub enable_upload_image: bool,
    pub enable_upload_single_file: bool,
    pub enable_upload_multi_file: bool,
    pub interval_seconds: u64,
    pub retry_times: u32,
    pub timeout_seconds: u64,
    pub ignore_certificate_errors: bool,
    pub use_system_proxy: bool,
    pub start_at_login: bool,
    pub notify_on_downloaded: bool,
    pub notification_duration_seconds: u64,
    pub do_not_upload_when_cut: bool,
    pub notify_on_manual_upload: bool,
    pub notify_file_sync_progress: bool,
    pub max_file_bytes: u64,
}

impl Default for SyncPrefs {
    fn default() -> Self {
        Self {
            sync_switch_on: true,
            pull_switch_on: true,
            push_switch_on: true,
            history_sync_on: true,
            enable_upload_text: true,
            enable_upload_image: true,
            enable_upload_single_file: true,
            enable_upload_multi_file: true,
            interval_seconds: 3,
            retry_times: 3,
            timeout_seconds: 100,
            ignore_certificate_errors: false,
            use_system_proxy: true,
            start_at_login: false,
            notify_on_downloaded: true,
            notification_duration_seconds: 10,
            do_not_upload_when_cut: false,
            notify_on_manual_upload: false,
            notify_file_sync_progress: true,
            max_file_bytes: 20 * 1024 * 1024,
        }
    }
}

impl SyncPrefs {
    pub fn allows(&self, profile_type: crate::core::model::ProfileType) -> bool {
        use crate::core::model::ProfileType;
        if !self.sync_switch_on || !self.push_switch_on {
            return false;
        }
        match profile_type {
            ProfileType::Text => self.enable_upload_text,
            ProfileType::Image => self.enable_upload_image,
            ProfileType::File => self.enable_upload_single_file,
            ProfileType::Group => self.enable_upload_multi_file,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BuiltInServerConfig {
    pub switch_on: bool,
    pub port: u16,
    pub user_name: String,
    pub password: String,
    pub max_history_count: u32,
    pub history_retention_minutes: u32,
    pub protect_tagged_records: bool,
    pub protect_titled_records: bool,
    pub enable_https: bool,
    pub certificate_pem_path: String,
    pub certificate_pem_key_path: String,
}

impl Default for BuiltInServerConfig {
    fn default() -> Self {
        Self {
            switch_on: false,
            port: 5033,
            user_name: "admin".to_string(),
            password: "admin".to_string(),
            max_history_count: 1000,
            history_retention_minutes: 0,
            protect_tagged_records: true,
            protect_titled_records: true,
            enable_https: false,
            certificate_pem_path: String::new(),
            certificate_pem_key_path: String::new(),
        }
    }
}

impl BuiltInServerConfig {
    pub fn to_server_config(
        &self,
        paths: &AppPaths,
    ) -> Result<crate::server::config::ServerConfig> {
        use crate::server::config::{ConfigOverrides, ServerConfig};
        let mut config = ServerConfig::load(ConfigOverrides {
            content_root: Some(paths.built_in_server_content_root()),
            port: Some(self.port),
            bind_address: Some("0.0.0.0".into()),
            username: Some(self.user_name.clone()),
            password: Some(self.password.clone()),
            enable_https: Some(self.enable_https),
            certificate_pem_path: if self.certificate_pem_path.trim().is_empty() {
                None
            } else {
                Some(PathBuf::from(&self.certificate_pem_path))
            },
            certificate_key_pem_path: if self.certificate_pem_key_path.trim().is_empty() {
                None
            } else {
                Some(PathBuf::from(&self.certificate_pem_key_path))
            },
        })?;
        config.max_saved_history_count = self.max_history_count;
        config.history_retention_minutes = self.history_retention_minutes;
        config.protect_tagged_records = self.protect_tagged_records;
        config.protect_titled_records = self.protect_titled_records;
        Ok(config)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ClientConfig {
    pub server: ServerAccount,
    pub sync: SyncPrefs,
    pub built_in_server: BuiltInServerConfig,
    pub file_filter: FileFilterConfig,
    pub text_filter: TextFilterConfig,
    pub clipboard_owner_filter: ClipboardOwnerFilterConfig,
}

impl ClientConfig {
    pub fn load(paths: &AppPaths) -> Result<Self> {
        match std::fs::read_to_string(&paths.config_file) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("无法解析配置 {}", paths.config_file.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => {
                Err(error).with_context(|| format!("无法读取配置 {}", paths.config_file.display()))
            }
        }
    }

    pub fn save(&self, paths: &AppPaths) -> Result<()> {
        let text = serde_json::to_string_pretty(self)?;
        let temporary = paths
            .config_file
            .with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4().simple()));
        std::fs::write(&temporary, text.as_bytes())
            .with_context(|| format!("无法写入配置 {}", temporary.display()))?;
        std::fs::rename(&temporary, &paths.config_file)
            .with_context(|| format!("无法替换配置 {}", paths.config_file.display()))?;
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if self.server.is_configured() {
            self.server.normalized_address()?;
        }
        if self.server.server_type == ServerType::S3 {
            if self.server.s3_bucket.trim().is_empty() {
                bail!("S3 必须配置 bucket");
            }
            if self.server.user_name.trim().is_empty() || self.server.password.is_empty() {
                bail!("S3 必须配置 AccessKeyId 与 SecretAccessKey");
            }
            if self.server.s3_region.trim().is_empty() {
                bail!("S3 必须配置 region");
            }
        }
        if self.sync.interval_seconds == 0 {
            bail!("同步间隔必须大于 0 秒");
        }
        if self.built_in_server.switch_on && self.built_in_server.port == 0 {
            bail!("内置服务端端口不能为 0");
        }
        if self.built_in_server.enable_https
            && (self.built_in_server.certificate_pem_path.trim().is_empty()
                || self
                    .built_in_server
                    .certificate_pem_key_path
                    .trim()
                    .is_empty())
        {
            bail!("内置服务端启用 HTTPS 时必须配置证书和私钥路径");
        }
        Ok(())
    }
}

pub fn normalize_server_url(value: &str) -> Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        bail!("服务端地址不能为空");
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let url = reqwest::Url::parse(&with_scheme).context("服务端地址格式无效")?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("服务端地址必须使用 http 或 https");
    }
    if url.host_str().is_none() {
        bail!("服务端地址缺少主机名");
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

pub fn ensure_within_directory(path: &Path, directory: &Path) -> Result<()> {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let directory = std::path::absolute(directory).unwrap_or_else(|_| directory.to_path_buf());
    if !path.starts_with(&directory) {
        bail!("路径超出允许目录: {}", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_server_urls() {
        assert_eq!(
            normalize_server_url("127.0.0.1:5033/").unwrap(),
            "http://127.0.0.1:5033"
        );
        assert_eq!(
            normalize_server_url("https://example.com/base/").unwrap(),
            "https://example.com/base"
        );
        assert!(normalize_server_url("ftp://example.com").is_err());
    }

    #[test]
    fn config_roundtrip_uses_camel_case() {
        let temp = tempfile::tempdir().unwrap();
        let paths = AppPaths::resolve(Some(temp.path().to_path_buf())).unwrap();
        let mut config = ClientConfig::default();
        config.server.server_address = "http://127.0.0.1:5033".into();
        config.save(&paths).unwrap();
        let text = std::fs::read_to_string(&paths.config_file).unwrap();
        assert!(text.contains("\"serverAddress\""));
        let loaded = ClientConfig::load(&paths).unwrap();
        assert_eq!(loaded.server.server_address, config.server.server_address);
    }
}
