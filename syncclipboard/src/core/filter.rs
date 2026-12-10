//! 多文件同步的文件过滤规则，对应官方 `FileFilterConfig`。

use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileFilterMode {
    #[default]
    #[serde(rename = "")]
    Disabled,
    #[serde(rename = "BlackList")]
    BlackList,
    #[serde(rename = "WhiteList")]
    WhiteList,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileFilterMatchMode {
    #[default]
    Suffix,
    Regex,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFilterRule {
    #[serde(default)]
    pub pattern: String,
    #[serde(default)]
    pub match_mode: FileFilterMatchMode,
    #[serde(default)]
    pub exclude_from_history: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFilterConfig {
    #[serde(default)]
    pub mode: FileFilterMode,
    #[serde(default)]
    pub white_list: Vec<FileFilterRule>,
    #[serde(default)]
    pub black_list: Vec<FileFilterRule>,
}

impl FileFilterConfig {
    pub fn is_file_available(&self, path_or_name: &str) -> bool {
        let base_name = path_or_name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(path_or_name);

        let matches = |rule: &FileFilterRule| -> bool {
            match rule.match_mode {
                FileFilterMatchMode::Suffix => path_or_name
                    .to_lowercase()
                    .ends_with(&rule.pattern.trim().to_lowercase()),
                FileFilterMatchMode::Regex => Regex::new(&rule.pattern)
                    .map(|regex| regex.is_match(base_name))
                    .unwrap_or(false),
            }
        };

        match self.mode {
            FileFilterMode::Disabled => true,
            FileFilterMode::BlackList => !self.black_list.iter().any(matches),
            FileFilterMode::WhiteList => self.white_list.iter().any(matches),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffix_blacklist_matches_path_case_insensitively() {
        let config = FileFilterConfig {
            mode: FileFilterMode::BlackList,
            black_list: vec![FileFilterRule {
                pattern: ".tmp".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(!config.is_file_available("dir/A.TMP"));
        assert!(config.is_file_available("dir/a.txt"));
    }

    #[test]
    fn disabled_filter_keeps_everything() {
        assert!(FileFilterConfig::default().is_file_available("anything"));
    }
}
