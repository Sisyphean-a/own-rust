use std::io::Cursor;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use image::{ImageFormat, RgbaImage};

use crate::client::clipboard::{ClipboardContent, ClipboardSnapshot, ClipboardWrite};
use crate::core::hash;
use crate::core::model::ProfileType;
use crate::core::profile::{Profile, file_name_string, working_dir};

use super::SyncEngine;

impl SyncEngine {
    pub(super) async fn write_profile_to_clipboard(&self, profile: &mut Profile) -> Result<()> {
        let local = profile.localize().await?;
        let content = match profile {
            Profile::Text(_) => ClipboardWrite::Text(local.text),
            Profile::Image(_) => {
                let path = local
                    .file_paths
                    .first()
                    .ok_or_else(|| anyhow!("图片 profile 缺少本地文件"))?;
                let bytes = tokio::fs::read(path).await?;
                ClipboardWrite::ImagePng(bytes)
            }
            Profile::File(_) | Profile::Group(_) => {
                if local.file_paths.iter().any(|path| !path.exists()) {
                    bail!("写入剪贴板的文件不存在");
                }
                ClipboardWrite::Files(local.file_paths)
            }
        };
        let clipboard = self.clipboard.clone();
        let mut last_error = None;
        for attempt in 0..2 {
            let content = content.clone();
            let clipboard = clipboard.clone();
            match tokio::task::spawn_blocking(move || clipboard.write_synced(&content)).await {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(error)) => last_error = Some(error),
                Err(error) => last_error = Some(error.into()),
            }
            if attempt == 0 {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow!("写入剪贴板失败")))
    }

    pub(super) fn read_clipboard_for_upload(
        &self,
        sequence: u64,
    ) -> Result<Option<ClipboardContent>> {
        if self.clipboard.is_local_history_replay()? {
            return Ok(None);
        }
        let content = self.clipboard.read_content()?;
        // 标记和内容必须属于同一次剪贴板写入；变化后留给下一轮采样。
        Ok((self.clipboard.sequence() == sequence).then_some(content))
    }

    pub(super) fn clipboard_filter_reason(&self, content: &ClipboardContent) -> Option<String> {
        if content.move_effect && self.config.sync.do_not_upload_when_cut {
            return Some("检测到剪切操作，按配置跳过上传".into());
        }
        if self
            .config
            .clipboard_owner_filter
            .should_filter(content.owner.as_ref())
        {
            return Some("剪贴板属主被过滤规则跳过".into());
        }
        None
    }

    pub(super) async fn profile_from_snapshot(
        &self,
        snapshot: ClipboardSnapshot,
    ) -> Result<Option<Profile>> {
        match snapshot {
            ClipboardSnapshot::Empty => Ok(None),
            ClipboardSnapshot::Text(text) => {
                if text.is_empty() {
                    return Ok(None);
                }
                Ok(Some(Profile::from_text(text)))
            }
            ClipboardSnapshot::Image {
                rgba,
                width,
                height,
            } => {
                if width == 0 || height == 0 {
                    return Ok(None);
                }
                let image = RgbaImage::from_raw(width as u32, height as u32, rgba)
                    .ok_or_else(|| anyhow!("剪贴板图片尺寸与像素数据不匹配"))?;
                let mut buffer = Cursor::new(Vec::new());
                image::DynamicImage::ImageRgba8(image).write_to(&mut buffer, ImageFormat::Png)?;
                let png = buffer.into_inner();
                let content_hash = hash::sha256_hex_upper(&png);
                let name = hash::image_file_name(&content_hash);
                let profile_hash = crate::core::profile::combine_file_hash(&name, &content_hash)?;
                let working =
                    working_dir(&self.paths.history_dir, ProfileType::Image, &profile_hash);
                tokio::fs::create_dir_all(&working).await?;
                let path = working.join(&name);
                if !path.exists() {
                    tokio::fs::write(&path, &png).await?;
                }
                Ok(Some(
                    Profile::from_local_file(path, ProfileType::Image).await?,
                ))
            }
            ClipboardSnapshot::Files(files) => {
                if files.is_empty() {
                    return Ok(None);
                }
                if files.iter().any(|path| !path.exists()) {
                    return Ok(None);
                }
                if files
                    .iter()
                    .any(|path| path.is_dir() && path.parent().is_none())
                {
                    bail!("不支持同步根目录");
                }
                if files.len() == 1 && files[0].is_file() {
                    let path = files[0].clone();
                    if hash::is_image_extension(&file_name_string(&path)) {
                        return Ok(Some(
                            Profile::from_local_file(path, ProfileType::Image).await?,
                        ));
                    }
                    return Ok(Some(
                        Profile::from_local_file(path, ProfileType::File).await?,
                    ));
                }
                Ok(Some(
                    Profile::from_local_group(files, self.config.file_filter.clone()).await?,
                ))
            }
        }
    }
}
