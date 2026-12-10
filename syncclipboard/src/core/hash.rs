//! SHA-256 与官方命名规则。

use std::path::Path;

use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

/// 对内存字节计算大写十六进制 SHA-256。
pub fn sha256_hex_upper(data: impl AsRef<[u8]>) -> String {
    let digest = Sha256::digest(data.as_ref());
    hex::encode_upper(digest)
}

/// 对 UTF-8 字符串计算大写十六进制 SHA-256。
pub fn sha256_text_upper(text: &str) -> String {
    sha256_hex_upper(text.as_bytes())
}

/// 流式计算文件 SHA-256，返回大写十六进制。
pub async fn sha256_file_upper(path: impl AsRef<Path>) -> std::io::Result<String> {
    let mut file = tokio::fs::File::open(path.as_ref()).await?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 128 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode_upper(hasher.finalize()))
}

/// 把哈希规范化为 64 位大写十六进制；格式错误返回官方一致的错误语义。
pub fn normalize_required_sha256(value: &str) -> Result<String, String> {
    if !is_valid_sha256(value) {
        return Err("Hash must be a 64-character SHA-256 hex string.".to_string());
    }
    Ok(value.to_ascii_uppercase())
}

pub fn is_valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// 大小写不敏感比较 SHA-256；两个 `None` 视为相同。
pub fn sha256_same(left: Option<&str>, right: Option<&str>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
        _ => false,
    }
}

/// 生成官方风格的临时文件名：`yyyy-MM-dd_HH-mm-ss_<random>`。
pub fn time_based_file_name() -> String {
    let now = chrono::Local::now();
    let random = uuid::Uuid::new_v4().simple().to_string();
    format!("{}_{}", now.format("%Y-%m-%d_%H-%M-%S"), &random[..8])
}

/// 官方图片文件名：`Image_<hash 前 32 位>.png`。
pub fn image_file_name(content_hash: &str) -> String {
    let normalized =
        normalize_required_sha256(content_hash).unwrap_or_else(|_| content_hash.to_string());
    let prefix: String = normalized.chars().take(32).collect();
    format!("Image_{prefix}.png")
}

pub fn is_image_extension(name: &str) -> bool {
    let extension = Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    ["jpg", "jpeg", "gif", "bmp", "png"]
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(extension))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_hash_matches_official() {
        assert_eq!(
            sha256_hex_upper(b""),
            "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855"
        );
    }

    #[test]
    fn normalization_requires_exact_hex() {
        assert!(normalize_required_sha256("abc").is_err());
        let value = "a".repeat(64);
        assert_eq!(normalize_required_sha256(&value).unwrap(), "A".repeat(64));
    }

    #[test]
    fn file_names_follow_official_shape() {
        let hash = "a".repeat(64);
        assert_eq!(
            image_file_name(&hash),
            format!("Image_{}.png", "A".repeat(32))
        );
        assert!(time_based_file_name().len() >= 20);
    }
}
