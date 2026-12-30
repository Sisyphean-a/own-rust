//! 服务端配置来源：命令行 > 环境变量 > appsettings.json > 默认值。

mod appsettings;

use appsettings::{read_json_if_exists, read_kestrel_endpoint};

use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub content_root: PathBuf,
    pub port: u16,
    pub bind_address: String,
    pub username: String,
    pub password: String,
    pub enable_https: bool,
    pub certificate_pem_path: Option<PathBuf>,
    pub certificate_key_pem_path: Option<PathBuf>,
    pub max_saved_history_count: u32,
    pub history_retention_minutes: u32,
    pub protect_tagged_records: bool,
    pub protect_titled_records: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ConfigOverrides {
    pub content_root: Option<PathBuf>,
    pub port: Option<u16>,
    pub bind_address: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub enable_https: Option<bool>,
    pub certificate_pem_path: Option<PathBuf>,
    pub certificate_key_pem_path: Option<PathBuf>,
}

impl ServerConfig {
    pub fn load(overrides: ConfigOverrides) -> Result<Self> {
        let content_root = overrides
            .content_root
            .or_else(|| std::env::var_os("SYNCCLIPBOARD_CONTENT_ROOT").map(PathBuf::from))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let content_root = std::path::absolute(&content_root).unwrap_or(content_root);
        std::fs::create_dir_all(&content_root)
            .with_context(|| format!("无法创建内容目录 {}", content_root.display()))?;

        let app_settings_path = content_root.join("appsettings.json");
        let settings = read_json_if_exists(&app_settings_path)?;
        ensure!(
            settings.as_ref().is_none_or(Value::is_object),
            "appsettings.json 顶层必须是对象"
        );

        let app = settings.as_ref().and_then(|value| value.get("AppSettings"));
        ensure!(
            app.is_none_or(Value::is_object),
            "appsettings.json 的 AppSettings 必须是对象"
        );
        let setting = |key: &str| app.and_then(|value| value.get(key));
        let credential = |arg: Option<String>, env: &str, key: &str| -> Result<String> {
            let value = if let Some(value) = arg {
                value
            } else if let Some(value) = std::env::var_os(env) {
                value
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("{env} 必须是有效文本"))?
            } else if let Some(value) = setting(key) {
                value
                    .as_str()
                    .with_context(|| format!("AppSettings.{key} 必须是字符串"))?
                    .to_owned()
            } else {
                "admin".to_owned()
            };
            ensure!(
                !value.trim().is_empty(),
                "{key} 不能为空，请检查命令行、{env} 或 AppSettings.{key}"
            );
            Ok(value)
        };
        let username = credential(overrides.username, "SYNCCLIPBOARD_USERNAME", "UserName")?;
        ensure!(!username.contains(':'), "Basic 认证用户名不能包含冒号");
        let password = credential(overrides.password, "SYNCCLIPBOARD_PASSWORD", "Password")?;

        let kestrel = read_kestrel_endpoint(&settings)?;
        let port = overrides.port.or(kestrel.port).unwrap_or(5033);
        let bind_address = overrides
            .bind_address
            .unwrap_or(kestrel.host.unwrap_or_else(|| "0.0.0.0".to_string()));
        let enable_https = overrides.enable_https.unwrap_or(kestrel.https);
        let resolve_cert_path = |path: Option<PathBuf>| {
            path.map(|path| {
                if path.is_absolute() {
                    path
                } else {
                    content_root.join(path)
                }
            })
        };
        let certificate_pem_path = resolve_cert_path(
            overrides
                .certificate_pem_path
                .or(kestrel.certificate_pem_path),
        );
        let certificate_key_pem_path = resolve_cert_path(
            overrides
                .certificate_key_pem_path
                .or(kestrel.certificate_key_pem_path),
        );

        let number_setting = |key: &str, default: u32| -> Result<u32> {
            let Some(value) = setting(key) else {
                return Ok(default);
            };
            value
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .with_context(|| format!("AppSettings.{key} 必须是 0 到 {} 的整数", u32::MAX))
        };
        let bool_setting = |key: &str| -> Result<bool> {
            let Some(value) = setting(key) else {
                return Ok(true);
            };
            value
                .as_bool()
                .with_context(|| format!("AppSettings.{key} 必须是 true 或 false"))
        };
        let max_saved_history_count = number_setting("MaxSavedHistoryCount", 1000)?;
        let history_retention_minutes = number_setting("HistoryRetentionMinutes", 0)?;
        let protect_tagged_records = bool_setting("ProtectTaggedRecords")?;
        let protect_titled_records = bool_setting("ProtectTitledRecords")?;

        Ok(Self {
            content_root,
            port,
            bind_address,
            username,
            password,
            enable_https,
            certificate_pem_path,
            certificate_key_pem_path,
            max_saved_history_count,
            history_retention_minutes,
            protect_tagged_records,
            protect_titled_records,
        })
    }

    pub fn data_root(&self) -> PathBuf {
        self.content_root.join("server")
    }

    pub fn file_dir(&self) -> PathBuf {
        self.data_root().join("file")
    }

    pub fn history_dir(&self) -> PathBuf {
        self.data_root().join("history")
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_root().join("data").join("history.db")
    }

    pub fn current_profile_path(&self) -> PathBuf {
        self.data_root().join("SyncClipboard.json")
    }

    pub fn file_sync_dir(&self) -> PathBuf {
        self.data_root().join("file_sync")
    }

    pub fn file_sync_blob_dir(&self) -> PathBuf {
        self.file_sync_dir().join("blobs")
    }

    pub fn file_sync_db_path(&self) -> PathBuf {
        self.data_root().join("data").join("file_sync.db")
    }

    pub fn temp_dir(&self) -> PathBuf {
        self.data_root().join("tmp")
    }

    pub fn ensure_directories(&self) -> Result<()> {
        for directory in [
            self.data_root(),
            self.file_dir(),
            self.history_dir(),
            self.file_sync_dir(),
            self.file_sync_blob_dir(),
            self.data_root().join("data"),
            self.temp_dir(),
        ] {
            std::fs::create_dir_all(&directory)
                .with_context(|| format!("无法创建目录 {}", directory.display()))?;
        }
        Ok(())
    }

    pub fn listen_address(&self) -> String {
        if self.bind_address.contains(':') && !self.bind_address.starts_with('[') {
            // IPv6 字面量
            format!("[{}]:{}", self.bind_address, self.port)
        } else {
            format!("{}:{}", self.bind_address, self.port)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::appsettings::parse_json_with_comments;
    use super::*;

    #[test]
    fn parses_kestrel_endpoint() {
        let value = serde_json::json!({
            "Kestrel": { "Endpoints": { "http": { "Url": "http://*:5033" } } }
        });
        let info = read_kestrel_endpoint(&Some(value)).unwrap();
        assert_eq!(info.port, Some(5033));
        assert_eq!(info.host.as_deref(), Some("0.0.0.0"));
        assert!(!info.https);
    }

    #[test]
    fn https_appsettings_selects_tls_and_certificates() {
        let temp = tempfile::tempdir().unwrap();
        let cert = temp.path().join("cert.pem");
        let key = temp.path().join("key.pem");
        std::fs::write(&cert, "cert").unwrap();
        std::fs::write(&key, "key").unwrap();
        std::fs::write(
            temp.path().join("appsettings.json"),
            serde_json::json!({
                "Kestrel": {
                    "Endpoints": {
                        "http": {"Url": "http://*:5033"},
                        "https": {"Url": "https://*:5443"}
                    },
                    "Certificates": {
                        "Default": {"Path": "cert.pem", "KeyPath": "key.pem"}
                    }
                },
                "AppSettings": {"UserName": "u", "Password": "p"}
            })
            .to_string(),
        )
        .unwrap();
        let config = ServerConfig::load(ConfigOverrides {
            content_root: Some(temp.path().to_path_buf()),
            ..Default::default()
        })
        .unwrap();
        assert!(config.enable_https);
        assert_eq!(config.port, 5443);
        assert_eq!(config.certificate_pem_path.as_deref(), Some(cert.as_path()));
        assert_eq!(
            config.certificate_key_pem_path.as_deref(),
            Some(key.as_path())
        );
    }

    #[test]
    fn invalid_explicit_credentials_do_not_fall_back_to_defaults() {
        let temp = tempfile::tempdir().unwrap();
        for (username, password) in [("a:b", "secret"), ("user", " "), ("", "secret")] {
            let result = ServerConfig::load(ConfigOverrides {
                content_root: Some(temp.path().to_owned()),
                username: Some(username.into()),
                password: Some(password.into()),
                ..Default::default()
            });
            assert!(result.is_err());
        }
    }

    #[test]
    fn invalid_retention_settings_fail_before_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        for (key, value) in [
            ("MaxSavedHistoryCount", serde_json::json!(4294967297_u64)),
            ("HistoryRetentionMinutes", serde_json::json!(-1)),
            ("ProtectTaggedRecords", serde_json::json!("false")),
        ] {
            std::fs::write(
                temp.path().join("appsettings.json"),
                serde_json::json!({"AppSettings": { (key): value }}).to_string(),
            )
            .unwrap();
            let result = ServerConfig::load(ConfigOverrides {
                content_root: Some(temp.path().to_owned()),
                ..Default::default()
            });
            assert!(
                result
                    .err()
                    .is_some_and(|err| err.to_string().contains(key)),
                "{key}"
            );
        }
    }

    #[test]
    fn parses_commented_appsettings_with_trailing_commas() {
        let value = parse_json_with_comments(
            r#"{
                "Kestrel": {
                    "Endpoints": {
                        "http": {"Url": "http://*:5033"},
                        //"https": {"Url": "https://*:5033"}
                    },
                },
                "AppSettings": {
                    "UserName": "admin", // 注释
                    "Password": "admin",
                }
            }"#,
        )
        .unwrap();
        assert_eq!(value["AppSettings"]["Password"], "admin");
        assert_eq!(
            value["Kestrel"]["Endpoints"]["http"]["Url"],
            "http://*:5033"
        );
    }
}
