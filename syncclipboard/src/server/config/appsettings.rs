use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

pub(super) fn read_json_if_exists(path: &Path) -> Result<Option<Value>> {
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
pub(super) fn parse_json_with_comments(text: &str) -> Result<Value> {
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
pub(super) struct KestrelInfo {
    pub(super) port: Option<u16>,
    pub(super) host: Option<String>,
    pub(super) https: bool,
    pub(super) certificate_pem_path: Option<PathBuf>,
    pub(super) certificate_key_pem_path: Option<PathBuf>,
}

pub(super) fn read_kestrel_endpoint(settings: &Option<Value>) -> Result<KestrelInfo> {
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
