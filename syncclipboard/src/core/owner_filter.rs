//! 剪贴板属主过滤，对应官方 `ClipboardOwnerFilterConfig`。

use serde::{Deserialize, Serialize};

use crate::core::filter::FileFilterMode;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    #[serde(default)]
    pub process_name: String,
    #[serde(default)]
    pub window_title: String,
    #[serde(default)]
    pub executable_name: String,
}

impl WindowInfo {
    pub fn matches(&self, target: &WindowInfo) -> bool {
        if !self.process_name.is_empty() && self.process_name != target.process_name {
            return false;
        }
        if !self.window_title.is_empty() && self.window_title != target.window_title {
            return false;
        }
        if !self.executable_name.is_empty() && self.executable_name != target.executable_name {
            return false;
        }
        !self.process_name.is_empty()
            || !self.window_title.is_empty()
            || !self.executable_name.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardOwnerFilterConfig {
    #[serde(default)]
    pub mode: FileFilterMode,
    #[serde(default)]
    pub white_list: Vec<WindowInfo>,
    #[serde(default)]
    pub black_list: Vec<WindowInfo>,
}

impl ClipboardOwnerFilterConfig {
    pub fn should_filter(&self, owner: Option<&WindowInfo>) -> bool {
        match self.mode {
            FileFilterMode::Disabled => false,
            FileFilterMode::BlackList => {
                let Some(owner) = owner else { return false };
                self.black_list.iter().any(|rule| rule.matches(owner))
            }
            FileFilterMode::WhiteList => {
                let Some(owner) = owner else { return true };
                if self.white_list.is_empty() {
                    return false;
                }
                !self.white_list.iter().any(|rule| rule.matches(owner))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blacklist_matches_process() {
        let config = ClipboardOwnerFilterConfig {
            mode: FileFilterMode::BlackList,
            black_list: vec![WindowInfo {
                process_name: "keepass".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let owner = WindowInfo {
            process_name: "keepass".into(),
            ..Default::default()
        };
        assert!(config.should_filter(Some(&owner)));
        assert!(!config.should_filter(None));
    }
}
