use anyhow::{Context, Result, bail};
use clap::{Subcommand, ValueEnum};
use syncclipboard::client::config::{AppPaths, ClientConfig, ServerType, normalize_server_url};
use syncclipboard::client::platform::{AutostartTarget, set_autostart};

#[derive(Debug, Subcommand)]
pub(super) enum ConfigAction {
    /// 显示当前配置（密码已隐藏）。
    Show,
    /// 显示配置文件路径。
    Path,
    /// 设置配置项。
    Set { key: ConfigKey, value: String },
}

#[derive(Debug, Clone, ValueEnum)]
pub(super) enum ConfigKey {
    ServerType,
    ServerAddress,
    Username,
    Password,
    IntervalSeconds,
    SyncSwitch,
    PushSwitch,
    PullSwitch,
    HistorySync,
    IgnoreCertificate,
    UseProxy,
    StartAtLogin,
    MaxFileMb,
    S3Bucket,
    S3Region,
    S3Prefix,
    S3PathStyle,
}

pub(super) fn handle_config(
    paths: &AppPaths,
    config: &mut ClientConfig,
    action: ConfigAction,
) -> Result<()> {
    match action {
        ConfigAction::Path => {
            println!("{}", paths.config_file.display());
            return Ok(());
        }
        ConfigAction::Show => {
            let mut redacted = config.clone();
            if !redacted.server.password.is_empty() {
                redacted.server.password = "***".into();
            }
            println!("{}", serde_json::to_string_pretty(&redacted)?);
            println!("# 配置文件: {}", paths.config_file.display());
            return Ok(());
        }
        ConfigAction::Set { key, value } => apply_config(config, key, &value)?,
    }
    config.validate()?;
    config.save(paths)?;
    if let Err(error) = set_autostart(
        config.sync.start_at_login,
        &paths.root,
        AutostartTarget::Cli,
    ) {
        eprintln!("更新开机启动失败: {error:#}");
    }
    println!("配置已保存: {}", paths.config_file.display());
    Ok(())
}

fn apply_config(config: &mut ClientConfig, key: ConfigKey, value: &str) -> Result<()> {
    let parse_bool = |value: &str| -> Result<bool> {
        match value.to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "yes" => Ok(true),
            "0" | "false" | "off" | "no" => Ok(false),
            _ => bail!("布尔值必须是 on/off 或 true/false"),
        }
    };
    match key {
        ConfigKey::ServerType => {
            config.server.server_type = ServerType::parse(value)?;
        }
        ConfigKey::ServerAddress => {
            config.server.server_address = normalize_server_url(value)?;
        }
        ConfigKey::Username => config.server.user_name = value.to_string(),
        ConfigKey::Password => config.server.password = value.to_string(),
        ConfigKey::IntervalSeconds => {
            let interval = value.parse::<u64>().context("同步间隔必须是整数秒")?;
            if interval == 0 {
                bail!("同步间隔必须大于 0");
            }
            config.sync.interval_seconds = interval;
        }
        ConfigKey::SyncSwitch => config.sync.sync_switch_on = parse_bool(value)?,
        ConfigKey::PushSwitch => config.sync.push_switch_on = parse_bool(value)?,
        ConfigKey::PullSwitch => config.sync.pull_switch_on = parse_bool(value)?,
        ConfigKey::HistorySync => config.sync.history_sync_on = parse_bool(value)?,
        ConfigKey::IgnoreCertificate => config.sync.ignore_certificate_errors = parse_bool(value)?,
        ConfigKey::UseProxy => config.sync.use_system_proxy = parse_bool(value)?,
        ConfigKey::StartAtLogin => config.sync.start_at_login = parse_bool(value)?,
        ConfigKey::MaxFileMb => {
            let megabytes = value.parse::<u64>().context("文件大小限制必须是整数 MB")?;
            config.sync.max_file_bytes = megabytes.saturating_mul(1024 * 1024);
        }
        ConfigKey::S3Bucket => config.server.s3_bucket = value.to_string(),
        ConfigKey::S3Region => config.server.s3_region = value.to_string(),
        ConfigKey::S3Prefix => config.server.s3_object_prefix = value.to_string(),
        ConfigKey::S3PathStyle => config.server.s3_force_path_style = parse_bool(value)?,
    }
    Ok(())
}
