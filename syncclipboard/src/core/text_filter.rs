//! 文本上传过滤规则，对应官方 `TextFilterConfig`。

use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextFilterMode {
    #[default]
    #[serde(rename = "")]
    Disabled,
    #[serde(rename = "BlackList")]
    BlackList,
    #[serde(rename = "WhiteList")]
    WhiteList,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextFilterRule {
    #[serde(default)]
    pub pattern: String,
    #[serde(default)]
    pub use_regex: bool,
    #[serde(default)]
    pub exclude_from_history: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextFilterConfig {
    #[serde(default)]
    pub mode: TextFilterMode,
    #[serde(default)]
    pub black_list: Vec<TextFilterRule>,
    #[serde(default)]
    pub white_list: Vec<TextFilterRule>,
}

impl TextFilterConfig {
    pub fn allows_upload(&self, text: &str) -> bool {
        let (rules, blacklist) = match self.mode {
            TextFilterMode::Disabled => return true,
            TextFilterMode::BlackList => (&self.black_list, true),
            TextFilterMode::WhiteList => (&self.white_list, false),
        };
        if rules.is_empty() {
            return blacklist;
        }
        let matched = rules.iter().any(|rule| matches(rule, text, blacklist));
        if blacklist { !matched } else { matched }
    }

    pub fn excludes_from_history(&self, text: &str) -> bool {
        self.mode == TextFilterMode::BlackList
            && self
                .black_list
                .iter()
                .any(|rule| rule.exclude_from_history && matches(rule, text, true))
    }
}

fn matches(rule: &TextFilterRule, text: &str, on_error: bool) -> bool {
    if rule.pattern.is_empty() {
        return false;
    }
    if !rule.use_regex {
        return text.contains(&rule.pattern);
    }
    match Regex::new(&rule.pattern) {
        Ok(regex) => regex.is_match(text),
        Err(_) => on_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blacklist_blocks_matching_text() {
        let config = TextFilterConfig {
            mode: TextFilterMode::BlackList,
            black_list: vec![TextFilterRule {
                pattern: "secret".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(!config.allows_upload("my secret value"));
        assert!(config.allows_upload("public value"));
    }

    #[test]
    fn whitelist_requires_match() {
        let config = TextFilterConfig {
            mode: TextFilterMode::WhiteList,
            white_list: vec![TextFilterRule {
                pattern: r"^https?://".into(),
                use_regex: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(config.allows_upload("https://example.com"));
        assert!(!config.allows_upload("plain text"));
    }
}
