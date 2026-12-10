use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::core::filter::FileFilterConfig;

use super::{
    GroupEntryData, calculate_entries_hash, file_name_string, relative_path,
    trim_trailing_separators,
};

pub(in crate::core::profile) fn create_group_archive(
    files: &[PathBuf],
    archive_path: &Path,
    filter: &FileFilterConfig,
    expected_hash: Option<&str>,
) -> Result<()> {
    let output = File::create(archive_path)?;
    let mut archive = ZipWriter::new(output);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o755);
    let mut entries: Vec<GroupEntryData> = Vec::new();

    for path in files {
        if path.is_dir() {
            let dir_name = file_name_string(trim_trailing_separators(path));
            if dir_name.is_empty() {
                bail!("无法为根目录建立多文件归档");
            }
            archive.add_directory(format!("{dir_name}/"), options)?;
            entries.push(GroupEntryData {
                name: format!("{dir_name}/"),
                is_directory: true,
                length: 0,
                content_hash: None,
            });
            add_directory_to_archive(
                path,
                path,
                &dir_name,
                &mut archive,
                options,
                filter,
                &mut entries,
            )?;
        } else if path.is_file() {
            let name = file_name_string(path);
            if name.is_empty() || !filter.is_file_available(&name) {
                continue;
            }
            if let Some(entry) = add_file_to_archive(&mut archive, &name, path, options)? {
                entries.push(entry);
            }
        }
    }

    archive.finish()?;

    if entries.is_empty() {
        let _ = fs::remove_file(archive_path);
        bail!("多文件组没有可归档的内容");
    }
    if let Some(expected) = expected_hash {
        let actual = calculate_entries_hash(&entries);
        if !actual.eq_ignore_ascii_case(expected) {
            let _ = fs::remove_file(archive_path);
            bail!("多文件归档哈希不匹配");
        }
    }
    Ok(())
}

fn add_directory_to_archive(
    directory: &Path,
    base: &Path,
    archive_dir_name: &str,
    archive: &mut ZipWriter<File>,
    options: SimpleFileOptions,
    filter: &FileFilterConfig,
    entries: &mut Vec<GroupEntryData>,
) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        let relative = relative_path(base, &path)
            .to_string_lossy()
            .replace('\\', "/");
        if file_type.is_dir() {
            let entry_name = format!("{archive_dir_name}/{relative}/");
            archive.add_directory(&entry_name, options)?;
            entries.push(GroupEntryData {
                name: entry_name,
                is_directory: true,
                length: 0,
                content_hash: None,
            });
            add_directory_to_archive(
                &path,
                base,
                archive_dir_name,
                archive,
                options,
                filter,
                entries,
            )?;
        } else if file_type.is_file() {
            let entry_name = format!("{archive_dir_name}/{relative}");
            if !filter.is_file_available(&entry_name) {
                continue;
            }
            if let Some(entry) = add_file_to_archive(archive, &entry_name, &path, options)? {
                entries.push(entry);
            }
        }
    }
    Ok(())
}

fn add_file_to_archive(
    archive: &mut ZipWriter<File>,
    entry_name: &str,
    source: &Path,
    options: SimpleFileOptions,
) -> Result<Option<GroupEntryData>> {
    let mut source_file = File::open(source)?;
    archive.start_file(entry_name, options)?;
    let mut hasher = Sha256::new();
    let mut length = 0i64;
    let mut buffer = vec![0u8; 128 * 1024];
    loop {
        let read = source_file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        archive.write_all(&buffer[..read])?;
        hasher.update(&buffer[..read]);
        length += read as i64;
    }
    Ok(Some(GroupEntryData {
        name: entry_name.to_string(),
        is_directory: false,
        length,
        content_hash: Some(hex::encode_upper(hasher.finalize())),
    }))
}

fn read_zip_entries(path: &Path) -> Result<Vec<GroupEntryData>> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let name = entry.name().replace('\\', "/");
        if name.ends_with('/') {
            entries.push(GroupEntryData {
                name,
                is_directory: true,
                length: 0,
                content_hash: None,
            });
            continue;
        }
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 128 * 1024];
        loop {
            let read = entry.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        entries.push(GroupEntryData {
            name,
            is_directory: false,
            length: entry.size() as i64,
            content_hash: Some(hex::encode_upper(hasher.finalize())),
        });
    }
    Ok(entries)
}

pub(in crate::core::profile) async fn verify_group_transfer_archive(
    path: &Path,
    expected_hash: &str,
) -> Result<bool> {
    let path = path.to_path_buf();
    let expected = expected_hash.to_string();
    tokio::task::spawn_blocking(move || {
        let entries = read_zip_entries(&path)?;
        if entries.is_empty() {
            bail!("多文件归档为空");
        }
        Ok(calculate_entries_hash(&entries).eq_ignore_ascii_case(&expected))
    })
    .await
    .context("多文件归档校验任务失败")?
}

pub(in crate::core::profile) fn validate_group_archive_path(path: &Path) -> Result<()> {
    if !path.is_file() {
        bail!("多文件归档不存在");
    }
    if !path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.eq_ignore_ascii_case("zip"))
        .unwrap_or(false)
    {
        bail!("多文件传输数据不是 zip 归档");
    }
    Ok(())
}

pub(in crate::core::profile) async fn extract_group_archive_next_to(
    archive_path: &Path,
) -> Result<PathBuf> {
    validate_group_archive_path(archive_path)?;
    let parent = archive_path
        .parent()
        .ok_or_else(|| anyhow!("归档缺少父目录"))?;
    let stem = archive_path
        .file_stem()
        .and_then(|value| value.to_str())
        .ok_or_else(|| anyhow!("归档文件名无效"))?;
    if stem.is_empty() || stem == "." || stem == ".." {
        bail!("归档文件名无法作为解压目录");
    }
    let extract_dir = parent.join(format!("{stem}.{}", uuid::Uuid::new_v4().simple()));
    let archive_for_task = archive_path.to_path_buf();
    let extract_for_task = extract_dir.clone();
    let result = tokio::task::spawn_blocking(move || {
        extract_group_archive(&archive_for_task, &extract_for_task)
    })
    .await
    .context("多文件解压任务失败")?;
    if let Err(error) = result {
        let _ = tokio::fs::remove_dir_all(&extract_dir).await;
        return Err(error);
    }
    Ok(extract_dir)
}

fn extract_group_archive(archive_path: &Path, extract_dir: &Path) -> Result<()> {
    fs::create_dir_all(extract_dir)?;
    let file = File::open(archive_path)?;
    let mut archive = ZipArchive::new(file)?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let raw_name = entry.name().replace('\\', "/");
        let trimmed = raw_name.trim_end_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        let components: Vec<&str> = trimmed.split('/').collect();
        if components.iter().any(|part| *part == "." || *part == "..") {
            bail!("多文件归档包含非法路径: {raw_name}");
        }
        if raw_name.starts_with('/') || raw_name.starts_with("\\\\") || trimmed.contains(':') {
            bail!("多文件归档包含绝对路径: {raw_name}");
        }
        let destination = extract_dir.join(trimmed);
        if !destination.starts_with(extract_dir) {
            bail!("多文件归档路径越界: {raw_name}");
        }
        if raw_name.ends_with('/') {
            fs::create_dir_all(&destination)?;
            continue;
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&destination)
            .with_context(|| format!("解压文件失败: {}", destination.display()))?;
        std::io::copy(&mut entry, &mut output)?;
    }
    Ok(())
}

pub(in crate::core::profile) fn collect_top_level(extract_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut result = Vec::new();
    for entry in fs::read_dir(extract_dir)? {
        let entry = entry?;
        result.push(entry.path());
    }
    result.sort();
    if result.is_empty() {
        bail!("多文件归档没有顶层条目");
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::super::compute_group_hash;
    use super::*;
    use crate::core::profile::Profile;

    #[test]
    fn group_archive_roundtrip() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("folder");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("a.txt"), b"hello").unwrap();
        fs::write(dir.join("sub/b.bin"), b"world").unwrap();

        let archive = temp.path().join("data.zip");
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (expected, _) = runtime
            .block_on(Profile::from_local_group(
                vec![dir],
                FileFilterConfig::default(),
            ))
            .map(|profile| {
                (
                    profile.hash().unwrap().to_string(),
                    profile.size().unwrap_or_default(),
                )
            })
            .unwrap();
        create_group_archive(
            &[temp.path().join("folder")],
            &archive,
            &FileFilterConfig::default(),
            Some(&expected),
        )
        .unwrap();
        let entries = read_zip_entries(&archive).unwrap();
        assert_eq!(calculate_entries_hash(&entries), expected);
        let extract_dir = temp.path().join("extract");
        extract_group_archive(&archive, &extract_dir).unwrap();
        let top = collect_top_level(&extract_dir).unwrap();
        assert_eq!(top.len(), 1);
        let (actual, _) = compute_group_hash(&top, &FileFilterConfig::default()).unwrap();
        assert_eq!(actual, expected);
    }
}
