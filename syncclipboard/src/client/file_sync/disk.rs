use super::*;
use std::io::{Read, Write};

pub(super) use crate::core::file_sync::MAX_FILE_SIZE as MAX;

pub(super) fn valid(path: &str) -> Result<()> {
    for part in path.split('/') {
        let stem = part
            .split('.')
            .next()
            .unwrap()
            .trim_end()
            .to_ascii_uppercase();
        ensure!(
            !part.is_empty()
                && !part.ends_with(['.', ' '])
                && !part.contains(['\\', ':', '*', '?', '"', '<', '>', '|', '~'])
                && !part.chars().any(char::is_control)
                && !matches!(
                    stem.as_str(),
                    "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                )
                && !((stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.chars().count() == 4
                    && stem.ends_with(|c: char| c.is_numeric())),
            "不安全的文件名：{part}"
        );
    }
    Ok(())
}

pub(super) fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "不能同步重解析点：{}",
            path.display()
        );
    }
    ensure!(
        meta.is_file() || meta.is_dir(),
        "不支持链接或特殊文件：{}",
        path.display()
    );
    Ok(Some(meta))
}

pub(super) fn checked(task: &Task, name: &str) -> Result<PathBuf> {
    valid(name)?;
    ensure!(task.root.canonicalize()? == task.root, "根目录已变化");
    let mut path = task.root.clone();
    for part in name.split('/') {
        path.push(part);
        if metadata(&path)?.is_some() {
            ensure!(
                path.canonicalize()? == path,
                "路径大小写或映射不一致：{name}"
            );
        }
    }
    Ok(path)
}

pub(super) fn scan(task: &Task, files: &mut BTreeSet<String>) -> Result<()> {
    ensure!(
        task.root.is_dir() && task.root.canonicalize()? == task.root,
        "本地根目录不可用，已暂停"
    );
    let mut pending = Vec::new();
    for entry in &task.include {
        if let Some(dir) = entry.strip_suffix('/') {
            pending.push(dir.to_owned());
        } else {
            files.insert(entry.clone());
        }
    }
    while let Some(name) = pending.pop() {
        let path = checked(task, &name)?;
        if metadata(&path)?.is_none() {
            continue;
        }
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let part = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("文件名不是 UTF-8"))?;
            if part.starts_with(".syncclipboard-stage-") {
                continue;
            }
            let rel = format!("{name}/{part}");
            valid(&rel)?;
            if let Some(meta) = metadata(&entry.path())? {
                if meta.is_dir() {
                    pending.push(rel);
                } else {
                    files.insert(rel);
                }
            }
        }
    }
    Ok(())
}

pub(super) fn read(task: &Task, name: &str) -> Result<Option<Vec<u8>>> {
    let path = checked(task, name)?;
    if metadata(&path)?.is_none() {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX, "单文件超过 4 MiB");
    Ok(Some(bytes))
}

pub(super) fn replace(
    task: &Task,
    name: &str,
    expected: &Option<Vec<u8>>,
    next: Option<&[u8]>,
    backups: &Path,
) -> Result<()> {
    let path = checked(task, name)?;
    if let Some(old) = expected {
        fs::create_dir_all(backups)?;
        let file = backups.join(digest(old));
        let mut record = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(backups.join("index.jsonl"))?;
        writeln!(
            record,
            "{}",
            serde_json::json!({"task":task.name,"path":name,"hash":digest(old),"time":chrono::Utc::now()})
        )?;
        record.sync_all()?;
        if !file.try_exists()? {
            let mut copy = tempfile::NamedTempFile::new_in(backups)?;
            copy.write_all(old)?;
            copy.as_file().sync_all()?;
            copy.persist_noclobber(&file)?;
        }
        ensure!(fs::read(&file)? == *old, "恢复副本校验失败");
    }
    let parent = path.parent().unwrap();
    if let Some(bytes) = next {
        fs::create_dir_all(parent)?;
        checked(task, name)?;
        let mut tmp = tempfile::Builder::new()
            .prefix(".syncclipboard-stage-")
            .tempfile_in(parent)?;
        tmp.write_all(bytes)?;
        if expected.is_some() {
            tmp.as_file()
                .set_permissions(fs::metadata(&path)?.permissions())?;
        }
        tmp.as_file().sync_all()?;
        ensure!(&read(task, name)? == expected, "写入前文件已变化");
        if expected.is_some() {
            tmp.persist(path)?;
        } else {
            tmp.persist_noclobber(path)?;
        }
    } else if expected.is_some() {
        ensure!(&read(task, name)? == expected, "删除前文件已变化");
        fs::remove_file(path)?;
    }
    Ok(())
}
