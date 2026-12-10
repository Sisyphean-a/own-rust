//! 历史记录共享规则：标签/标题规范化与版本判定。

use unicode_normalization::UnicodeNormalization;

use crate::core::model::Timestamp;

pub const TAG_MAX_NAME_LENGTH: usize = 64;
pub const TAG_MAX_COUNT: usize = 32;
pub const TITLE_MAX_LENGTH: usize = 256;

pub fn normalize_tag_name(name: &str) -> Result<String, String> {
    let normalized: String = name.nfc().collect();
    let normalized = normalized.trim().to_string();
    if normalized.is_empty() {
        return Err(
            "Tag names must contain 1–64 characters without line breaks or control characters."
                .into(),
        );
    }
    if normalized.chars().count() > TAG_MAX_NAME_LENGTH {
        return Err(
            "Tag names must contain 1–64 characters without line breaks or control characters."
                .into(),
        );
    }
    if normalized.chars().any(|character| {
        character.is_control() || character == '\u{2028}' || character == '\u{2029}'
    }) {
        return Err(
            "Tag names must contain 1–64 characters without line breaks or control characters."
                .into(),
        );
    }
    Ok(normalized)
}

pub fn normalize_tag_names(tags: &[String]) -> Result<Vec<String>, String> {
    let mut names = Vec::with_capacity(tags.len());
    for tag in tags {
        names.push(normalize_tag_name(tag)?);
    }
    // 官方使用 StringComparer.Ordinal，等价于 UTF-16 码元排序。
    names.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    names.dedup();
    Ok(names)
}

pub fn normalize_tags(tags: &[String]) -> Result<Vec<String>, String> {
    let names = normalize_tag_names(tags)?;
    if names.len() > TAG_MAX_COUNT {
        return Err("A record can have at most 32 tags.".into());
    }
    Ok(names)
}

pub fn normalize_title(title: Option<&str>) -> Result<Option<String>, String> {
    let Some(title) = title else {
        return Ok(None);
    };
    let normalized: String = title.nfc().collect();
    let normalized = normalized.trim().to_string();
    if normalized.chars().count() > TITLE_MAX_LENGTH {
        return Err("History title is too long.".into());
    }
    if normalized.chars().any(|character| {
        matches!(
            character,
            '\r' | '\n' | '\u{0085}' | '\u{2028}' | '\u{2029}'
        )
    }) {
        return Err("History title cannot contain line breaks.".into());
    }
    if normalized.chars().any(char::is_control) {
        return Err("History title cannot contain control characters.".into());
    }
    Ok(Some(normalized))
}

/// 官方历史冲突规则：5 分钟内比较版本号，否则比较修改时间。
pub fn should_update(
    old_version: i32,
    new_version: i32,
    old_last_modified: Timestamp,
    new_last_modified: Timestamp,
) -> bool {
    let gap = (new_last_modified.utc() - old_last_modified.utc())
        .num_milliseconds()
        .abs();
    let within_threshold = gap <= 5 * 60 * 1000;
    if within_threshold {
        new_version >= old_version
    } else {
        new_last_modified >= old_last_modified
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_window_matches_official() {
        let old = Timestamp::parse("2026-01-01T00:00:00+00:00").unwrap();
        let within = Timestamp::parse("2026-01-01T00:04:00+00:00").unwrap();
        let outside = Timestamp::parse("2026-01-01T00:06:00+00:00").unwrap();
        assert!(!should_update(5, 4, old, within));
        assert!(should_update(5, 5, old, within));
        assert!(should_update(5, 4, old, outside));
        assert!(!should_update(5, 6, outside, old));
    }

    #[test]
    fn tags_are_normalized_and_sorted() {
        let tags = normalize_tags(&[" b ".into(), "a".into(), "a".into()]).unwrap();
        assert_eq!(tags, vec!["a".to_string(), "b".to_string()]);
        assert!(normalize_tags(&["".into()]).is_err());
        assert!(normalize_tags(&["a\nb".into()]).is_err());
    }

    #[test]
    fn titles_reject_line_breaks() {
        assert!(normalize_title(Some("a\nb")).is_err());
        assert_eq!(normalize_title(Some("  x  ")).unwrap(), Some("x".into()));
        assert_eq!(normalize_title(None).unwrap(), None);
    }
}
