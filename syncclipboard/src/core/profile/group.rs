mod archive;

pub(super) use archive::{
    collect_top_level, create_group_archive, extract_group_archive_next_to,
    validate_group_archive_path, verify_group_transfer_archive,
};

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

use crate::core::filter::FileFilterConfig;
use crate::core::hash;

use super::{file_name_string, trim_trailing_separators};

fn root_for_first_path(first: &Path) -> PathBuf {
    if first.is_dir() {
        let trimmed = trim_trailing_separators(first);
        trimmed
            .parent()
            .map(Path::to_path_buf)
            .or(Some(trimmed))
            .unwrap_or_else(|| PathBuf::from("."))
    } else {
        first
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    }
}

fn relative_entry_name(root: &Path, path: &Path, is_directory: bool) -> String {
    let relative = relative_path(root, path);
    let mut normalized = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("/");
    normalized = normalized.trim_matches('/').to_string();
    if normalized.is_empty() || normalized == "." {
        return String::new();
    }
    if is_directory {
        normalized.push('/');
    }
    normalized
}

fn relative_path(root: &Path, path: &Path) -> PathBuf {
    if let Ok(relative) = path.strip_prefix(root) {
        return relative.to_path_buf();
    }
    let root_components: Vec<_> = root.components().collect();
    let path_components: Vec<_> = path.components().collect();
    let mut common = 0usize;
    while common < root_components.len()
        && common < path_components.len()
        && root_components[common] == path_components[common]
    {
        common += 1;
    }
    let mut result = PathBuf::new();
    for _ in common..root_components.len() {
        result.push("..");
    }
    for component in &path_components[common..] {
        result.push(component.as_os_str());
    }
    result
}

#[derive(Clone, Debug)]
struct GroupEntryData {
    name: String,
    is_directory: bool,
    length: i64,
    content_hash: Option<String>,
}

fn collect_group_entries(
    files: &[PathBuf],
    filter: &FileFilterConfig,
) -> Result<(Vec<GroupEntryData>, i64)> {
    if files.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let root = root_for_first_path(&files[0]);
    let mut entries = Vec::new();
    let mut total_size = 0i64;

    for path in files {
        if path.is_dir() {
            let name = relative_entry_name(&root, path, true);
            if !name.is_empty() {
                entries.push(GroupEntryData {
                    name,
                    is_directory: true,
                    length: 0,
                    content_hash: None,
                });
            }
            collect_directory_entries(path, &root, filter, &mut entries, &mut total_size)?;
        } else if path.is_file() {
            let name = relative_entry_name(&root, path, false);
            if name.is_empty() || !filter.is_file_available(&name) {
                continue;
            }
            let metadata = fs::metadata(path)?;
            entries.push(GroupEntryData {
                name,
                is_directory: false,
                length: metadata.len() as i64,
                content_hash: Some(blocking_file_sha256(path)?),
            });
            total_size += metadata.len() as i64;
        }
    }
    Ok((entries, total_size))
}

fn collect_directory_entries(
    directory: &Path,
    root: &Path,
    filter: &FileFilterConfig,
    entries: &mut Vec<GroupEntryData>,
    total_size: &mut i64,
) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            let name = relative_entry_name(root, &path, true);
            if !name.is_empty() {
                entries.push(GroupEntryData {
                    name,
                    is_directory: true,
                    length: 0,
                    content_hash: None,
                });
            }
            collect_directory_entries(&path, root, filter, entries, total_size)?;
        } else if file_type.is_file() {
            let name = relative_entry_name(root, &path, false);
            if name.is_empty() || !filter.is_file_available(&name) {
                continue;
            }
            let metadata = entry.metadata()?;
            entries.push(GroupEntryData {
                name,
                is_directory: false,
                length: metadata.len() as i64,
                content_hash: Some(blocking_file_sha256(&path)?),
            });
            *total_size += metadata.len() as i64;
        }
    }
    Ok(())
}

fn blocking_file_sha256(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 128 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode_upper(hasher.finalize()))
}

fn calculate_entries_hash(entries: &[GroupEntryData]) -> String {
    let mut sorted: Vec<&GroupEntryData> = entries.iter().collect();
    sorted.sort_by(|left, right| left.name.as_bytes().cmp(right.name.as_bytes()));
    let mut hasher = Sha256::new();
    for entry in sorted {
        let line = if entry.is_directory {
            format!("D|{}\0", entry.name)
        } else {
            format!(
                "F|{}|{}|{}\0",
                entry.name,
                entry.length,
                entry
                    .content_hash
                    .as_deref()
                    .unwrap_or_default()
                    .to_ascii_uppercase()
            )
        };
        hasher.update(line.as_bytes());
    }
    hex::encode_upper(hasher.finalize())
}

pub(super) fn compute_group_hash(
    files: &[PathBuf],
    filter: &FileFilterConfig,
) -> Result<(String, i64)> {
    let (entries, size) = collect_group_entries(files, filter)?;
    if entries.is_empty() {
        return Ok((hash::sha256_hex_upper(b""), 0));
    }
    Ok((calculate_entries_hash(&entries), size))
}

pub(super) async fn compute_group_hash_from_paths(files: Vec<PathBuf>) -> Result<(String, i64)> {
    tokio::task::spawn_blocking(move || {
        let filter = FileFilterConfig::default();
        compute_group_hash(&files, &filter)
    })
    .await
    .context("多文件哈希任务失败")?
}
