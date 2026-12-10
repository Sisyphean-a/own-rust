//! 平台集成：单实例与开机启动。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

const APP_NAME: &str = "SyncClipboardRust";

pub struct InstanceGuard {
    #[cfg(windows)]
    _handle: windows::Win32::Foundation::HANDLE,
    #[cfg(not(windows))]
    _file: std::fs::File,
}

/// 获取单实例锁；已有实例时返回 `None`。
pub fn acquire_instance() -> Result<Option<InstanceGuard>> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
        use windows::Win32::System::Threading::CreateMutexW;
        use windows::core::HSTRING;
        let name = HSTRING::from(format!("Local\\{APP_NAME}"));
        let handle = unsafe { CreateMutexW(None, false, &name) }.context("无法创建单实例互斥量")?;
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(handle);
            }
            return Ok(None);
        }
        Ok(Some(InstanceGuard { _handle: handle }))
    }
    #[cfg(not(windows))]
    {
        use fs2::FileExt;
        let path = std::env::temp_dir().join(format!("{APP_NAME}.lock"));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("无法打开单实例锁 {}", path.display()))?;
        match file.try_lock_exclusive() {
            Ok(()) => Ok(Some(InstanceGuard { _file: file })),
            Err(_) => Ok(None),
        }
    }
}

/// 配置开机启动。Windows 使用当前用户的 Run 注册表项，Linux/macOS 使用
/// 用户级 autostart/LaunchAgent。
pub fn set_autostart(enabled: bool, data_dir: &Path) -> Result<()> {
    let executable = autostart_executable()?;
    let mut arguments = Vec::new();
    if executable
        .file_name()
        .map(|name| {
            let name = name.to_string_lossy();
            !name.to_ascii_lowercase().contains("gui")
                && !name.eq_ignore_ascii_case("syncclipboard-agent.exe")
        })
        .unwrap_or(true)
    {
        arguments.push("run".to_string());
    }
    arguments.push("--data-dir".to_string());
    arguments.push(data_dir.to_string_lossy().to_string());

    #[cfg(windows)]
    {
        let command = format!(
            "\"{}\" {}",
            executable.display(),
            arguments
                .iter()
                .map(|argument| format!("\"{argument}\""))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        if enabled {
            let status = std::process::Command::new("reg")
                .args([
                    "add", key, "/v", APP_NAME, "/t", "REG_SZ", "/d", &command, "/f",
                ])
                .status()
                .context("无法执行 reg add")?;
            if !status.success() {
                bail!("设置开机启动失败（reg add 返回 {status}）");
            }
        } else {
            let status = std::process::Command::new("reg")
                .args(["delete", key, "/v", APP_NAME, "/f"])
                .status()
                .context("无法执行 reg delete")?;
            // 项不存在时也视为已关闭。
            let _ = status;
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let autostart_dir = dirs::config_dir()
            .context("无法定位配置目录")?
            .join("autostart");
        std::fs::create_dir_all(&autostart_dir)?;
        let path = autostart_dir.join("syncclipboard-rust.desktop");
        if enabled {
            let command = std::iter::once(executable.to_string_lossy().to_string())
                .chain(arguments.iter().cloned())
                .map(|value| format!("\"{value}\""))
                .collect::<Vec<_>>()
                .join(" ");
            std::fs::write(
                path,
                format!(
                    "[Desktop Entry]\nType=Application\nName=SyncClipboard\nExec={command}\nX-GNOME-Autostart-enabled=true\n"
                ),
            )?;
        } else if path.exists() {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        let launch_dir = dirs::home_dir()
            .context("无法定位用户目录")?
            .join("Library/LaunchAgents");
        std::fs::create_dir_all(&launch_dir)?;
        let path = launch_dir.join("top.syncclipboard.rust.plist");
        if enabled {
            let mut args = String::new();
            for argument in std::iter::once(executable.to_string_lossy().to_string())
                .chain(arguments.iter().cloned())
            {
                args.push_str(&format!(
                    "        <string>{}</string>\n",
                    argument
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;")
                ));
            }
            std::fs::write(
                path,
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>Label</key><string>top.syncclipboard.rust</string><key>ProgramArguments</key><array>\n{args}        </array><key>RunAtLoad</key><true/></dict></plist>\n"
                ),
            )?;
        } else if path.exists() {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (enabled, data_dir, executable, arguments);
        bail!("当前平台未实现开机启动")
    }
}

fn autostart_executable() -> Result<PathBuf> {
    let current = std::env::current_exe().context("无法定位当前可执行文件")?;
    let gui_name = if cfg!(windows) {
        "syncclipboard-gui.exe"
    } else {
        "syncclipboard-gui"
    };
    if let Some(parent) = current.parent() {
        #[cfg(windows)]
        {
            let agent = parent.join("syncclipboard-agent.exe");
            if agent.is_file() {
                return Ok(agent);
            }
        }
        let gui = parent.join(gui_name);
        if gui.is_file() {
            return Ok(gui);
        }
    }
    Ok(current)
}
