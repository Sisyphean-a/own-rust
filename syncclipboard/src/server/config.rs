//! 服务端配置来源：命令行 > 环境变量 > appsettings.json > 默认值。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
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
            .clone()
            .or_else(|| std::env::var_os("SYNCCLIPBOARD_CONTENT_ROOT").map(PathBuf::from))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let content_root = std::path::absolute(&content_root).unwrap_or(content_root);
        std::fs::create_dir_all(&content_root)
            .with_context(|| format!("无法创建内容目录 {}", content_root.display()))?;

        let app_settings_path = content_root.join("appsettings.json");
        let settings = read_json_if_exists(&app_settings_path)?;

        let app = settings
            .as_ref()
            .and_then(|value| value.get("AppSettings"))
            .cloned()
            .unwrap_or(Value::Null);

        let string_setting = |key: &str| -> Option<String> {
            app.get(key)
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .filter(|value| !value.is_empty())
        };
        let bool_setting = |key: &str| app.get(key).and_then(Value::as_bool);
        let number_setting = |key: &str| app.get(key).and_then(Value::as_u64);

        let username = overrides
            .username
            .clone()
            .or_else(|| {
                std::env::var("SYNCCLIPBOARD_USERNAME")
                    .ok()
                    .filter(|value| !value.is_empty())
            })
            .or_else(|| string_setting("UserName"))
            .unwrap_or_else(|| "admin".to_string());
        let password = overrides
            .password
            .clone()
            .or_else(|| {
                std::env::var("SYNCCLIPBOARD_PASSWORD")
                    .ok()
                    .filter(|value| !value.is_empty())
            })
            .or_else(|| string_setting("Password"))
            .unwrap_or_else(|| "admin".to_string());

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

        let max_saved_history_count = number_setting("MaxSavedHistoryCount")
            .map(|value| value as u32)
            .unwrap_or(1000);
        let history_retention_minutes = number_setting("HistoryRetentionMinutes")
            .map(|value| value as u32)
            .unwrap_or(0);
        let protect_tagged_records = bool_setting("ProtectTaggedRecords").unwrap_or(true);
        let protect_titled_records = bool_setting("ProtectTitledRecords").unwrap_or(true);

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

    pub fn temp_dir(&self) -> PathBuf {
        self.data_root().join("tmp")
    }

    pub fn ensure_directories(&self) -> Result<()> {
        for directory in [
            self.data_root(),
            self.file_dir(),
            self.history_dir(),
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

fn read_json_if_exists(path: &Path) -> Result<Option<Value>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("无法读取 {}", path.display()));
        }
    };
    let value = parse_json_with_comments(&text)
        .with_context(|| format!("无法解析配置文件 {}", path.display()))?;
    Ok(Some(value))
}

/// appsettings.json 使用 JSONC：允许 `//`、`/* */` 注释和尾随逗号。
fn parse_json_with_comments(text: &str) -> Result<Value> {
    let without_comments = strip_json_comments(text);
    let without_trailing_commas = strip_trailing_commas(&without_comments);
    Ok(serde_json::from_str(&without_trailing_commas)?)
}

fn strip_json_comments(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(character) = chars.next() {
        if in_string {
            output.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        if character == '"' {
            in_string = true;
            output.push(character);
            continue;
        }
        if character == '/' {
            match chars.peek().copied() {
                Some('/') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if next == '\n' {
                            output.push('\n');
                            break;
                        }
                    }
                    continue;
                }
                Some('*') => {
                    chars.next();
                    let mut previous = '\0';
                    for next in chars.by_ref() {
                        if previous == '*' && next == '/' {
                            break;
                        }
                        previous = next;
                    }
                    continue;
                }
                _ => {}
            }
        }
        output.push(character);
    }
    output
}

fn strip_trailing_commas(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut output = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut index = 0usize;
    while index < chars.len() {
        let character = chars[index];
        if in_string {
            output.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if character == '"' {
            in_string = true;
            output.push(character);
            index += 1;
            continue;
        }
        if character == ',' {
            let mut lookahead = index + 1;
            while lookahead < chars.len() && chars[lookahead].is_whitespace() {
                lookahead += 1;
            }
            if lookahead < chars.len() && matches!(chars[lookahead], '}' | ']') {
                index += 1;
                continue;
            }
        }
        output.push(character);
        index += 1;
    }
    output
}

#[derive(Clone, Debug, Default)]
struct KestrelInfo {
    port: Option<u16>,
    host: Option<String>,
    https: bool,
    certificate_pem_path: Option<PathBuf>,
    certificate_key_pem_path: Option<PathBuf>,
}

fn read_kestrel_endpoint(settings: &Option<Value>) -> Result<KestrelInfo> {
    let Some(settings) = settings else {
        return Ok(KestrelInfo::default());
    };
    let mut info = KestrelInfo::default();
    if let Some(certificates) = settings
        .get("Kestrel")
        .and_then(|value| value.get("Certificates"))
        .and_then(|value| value.get("Default"))
    {
        info.certificate_pem_path = certificates
            .get("Path")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        info.certificate_key_pem_path = certificates
            .get("KeyPath")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
    }
    let Some(endpoints) = settings
        .get("Kestrel")
        .and_then(|value| value.get("Endpoints"))
        .and_then(Value::as_object)
    else {
        return Ok(info);
    };
    let mut selected: Option<(u16, String, bool)> = None;
    for endpoint in endpoints.values() {
        if let Some(url) = endpoint.get("Url").and_then(Value::as_str)
            && let Some((port, host, https)) = parse_endpoint_url(url)?
        {
            // 同时存在 http/https 时优先 HTTPS。
            if selected
                .as_ref()
                .map(|(_, _, current)| !current && https)
                .unwrap_or(true)
            {
                selected = Some((port, host, https));
            }
        }
    }
    if let Some((port, host, https)) = selected {
        info.port = Some(port);
        info.host = Some(host);
        info.https = https;
    }
    Ok(info)
}

fn parse_endpoint_url(url: &str) -> Result<Option<(u16, String, bool)>> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(anyhow!("无效的 Kestrel 地址: {url}"));
    };
    if !matches!(scheme, "http" | "https") {
        return Err(anyhow!("不支持的 Kestrel 协议: {scheme}"));
    }
    let authority = rest.split('/').next().unwrap_or(rest);
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, port.parse::<u16>()?),
        None => return Ok(None),
    };
    let host = match host {
        "*" | "+" => "0.0.0.0".to_string(),
        host if host.starts_with('[') => host.trim_matches(['[', ']']).to_string(),
        host => host.to_string(),
    };
    Ok(Some((port, host, scheme == "https")))
}

#[cfg(test)]
mod tests {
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
