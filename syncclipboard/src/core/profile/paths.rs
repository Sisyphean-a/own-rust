use std::path::{Component, Path, PathBuf};

/// 只接受单段文件名，避免远端 `dataName` 造成目录穿越。
pub fn safe_transfer_name(name: &str) -> Option<String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return None;
    }
    Some(name.to_string())
}

pub fn file_name_string(path: impl AsRef<Path>) -> String {
    path.as_ref()
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_default()
}

pub fn trim_trailing_separators(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    let root = path.components().next();
    let trimmed = text.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        match root {
            Some(Component::RootDir) => PathBuf::from("/"),
            Some(Component::Prefix(prefix)) => PathBuf::from(prefix.as_os_str()),
            _ => path.to_path_buf(),
        }
    } else {
        PathBuf::from(trimmed)
    }
}

pub fn is_root_directory(path: &Path) -> bool {
    path.parent().is_none()
}
