use anyhow::Result;

use super::{ClipboardSnapshot, ClipboardWrite, SystemClipboard};

pub(super) fn platform_read(clipboard: &mut arboard::Clipboard) -> Result<ClipboardSnapshot> {
    #[cfg(target_os = "linux")]
    {
        use anyhow::Context;
        match clipboard.get().file_list() {
            Ok(files) if !files.is_empty() => return Ok(ClipboardSnapshot::Files(files)),
            Ok(_) | Err(arboard::Error::ContentNotAvailable) => (),
            Err(err) => return Err(err).context("读取剪贴板文件列表失败"),
        }
    }

    if let Ok(text) = clipboard.get_text() {
        return Ok(ClipboardSnapshot::Text(text));
    }
    if let Ok(image) = clipboard.get_image() {
        if image.width > 0 && image.height > 0 {
            return Ok(ClipboardSnapshot::Image {
                rgba: image.bytes.into_owned(),
                width: image.width,
                height: image.height,
            });
        }
    }
    Ok(ClipboardSnapshot::Empty)
}

impl SystemClipboard {
    pub(super) fn with_arboard<T>(
        &self,
        op: impl FnOnce(&mut arboard::Clipboard) -> Result<T>,
    ) -> Result<T> {
        use anyhow::Context;
        let open = || arboard::Clipboard::new().context("无法打开系统剪贴板");
        #[cfg(target_os = "linux")]
        {
            let mut clipboard = self
                .clipboard
                .lock()
                .map_err(|_| anyhow::anyhow!("系统剪贴板锁已损坏"))?;
            let clipboard = match clipboard.as_mut() {
                Some(clipboard) => clipboard,
                None => clipboard.insert(open()?),
            };
            op(clipboard)
        }
        #[cfg(not(target_os = "linux"))]
        op(&mut open()?)
    }

    fn write_image_arboard(&self, bytes: &[u8]) -> Result<()> {
        use anyhow::Context;
        let image = image::load_from_memory(bytes)
            .context("无法解码剪贴板图片")?
            .to_rgba8();
        let (width, height) = image.dimensions();
        self.with_arboard(|clipboard| {
            clipboard
                .set_image(arboard::ImageData {
                    width: width as usize,
                    height: height as usize,
                    bytes: image.into_raw().into(),
                })
                .context("写入剪贴板图片失败")
        })
    }

    pub(super) fn write_arboard(&self, content: &ClipboardWrite) -> Result<()> {
        use anyhow::Context;
        match content {
            ClipboardWrite::Text(text) => self.with_arboard(|clipboard| {
                clipboard
                    .set_text(text.clone())
                    .context("写入剪贴板文本失败")
            }),
            ClipboardWrite::ImagePng(bytes) => self.write_image_arboard(bytes),
            // 非 Windows 没有本地快捷面板的“文件+图片”回贴；优先写图片。
            ClipboardWrite::FilesWithImage { image, .. } => self.write_image_arboard(image),
            #[cfg(target_os = "linux")]
            ClipboardWrite::Files(files) => self.with_arboard(|clipboard| {
                clipboard
                    .set()
                    .file_list(files)
                    .context("写入剪贴板文件列表失败")
            }),
            #[cfg(not(target_os = "linux"))]
            ClipboardWrite::Files(_) => {
                anyhow::bail!("当前平台的剪贴板文件写入尚未实现；文本和图片同步可用")
            }
            ClipboardWrite::Empty => Ok(()),
        }
    }
}
