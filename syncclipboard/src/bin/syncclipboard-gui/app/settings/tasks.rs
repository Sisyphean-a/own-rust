use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui;
use syncclipboard::client::api::ClientApiError;
use syncclipboard::client::config::{AppPaths, ClientConfig};
use syncclipboard::client::desktop::Feedback;
use syncclipboard::client::platform::{AutostartTarget, set_autostart};
use syncclipboard::client::remote::RemoteClient;

use super::super::super::theme::MUTED;
use super::Settings;

#[derive(Clone, Copy)]
pub(super) enum SettingsAction {
    Save,
    Test,
}

impl SettingsAction {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Save => "正在保存配置…",
            Self::Test => "正在测试连接…",
        }
    }
}

pub(super) enum TaskResult {
    Saved(Feedback),
    Other(Feedback),
}

impl Settings {
    pub(in crate::app) fn poll_task(&mut self) -> bool {
        if let Some((action, _, result)) = &self.settings_task {
            let action = *action;
            let feedback = match result.try_recv() {
                Ok(feedback) => Some(feedback),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(TaskResult::Other(Feedback {
                    text: "设置任务异常结束，请重试。".into(),
                    error: true,
                })),
            };
            if let Some(result) = feedback {
                self.settings_task = None;
                let saved = matches!(result, TaskResult::Saved(_));
                let (TaskResult::Saved(feedback) | TaskResult::Other(feedback)) = result;
                *self.settings_result(action) = Some(feedback);
                return saved;
            }
        }
        false
    }

    pub(super) fn run_settings_task(
        &mut self,
        ctx: &egui::Context,
        action: SettingsAction,
        work: impl FnOnce() -> TaskResult + Send + 'static,
    ) {
        *self.settings_result(action) = None;
        let (tx, rx) = mpsc::channel();
        let repaint = ctx.clone();
        match std::thread::Builder::new().spawn(move || {
            let _ = tx.send(work());
            repaint.request_repaint();
        }) {
            Ok(_) => self.settings_task = Some((action, Instant::now(), rx)),
            Err(error) => {
                *self.settings_result(action) = Some(Feedback {
                    text: format!("无法启动设置任务：{error}。请重试。"),
                    error: true,
                });
            }
        }
    }

    fn settings_result(&mut self, action: SettingsAction) -> &mut Option<Feedback> {
        match action {
            SettingsAction::Save => &mut self.settings_feedback,
            SettingsAction::Test => &mut self.connection_feedback,
        }
    }
}

pub(super) fn task_status(ui: &mut egui::Ui, label: &str, started: Instant) {
    if started.elapsed() >= Duration::from_millis(150) {
        ui.add(egui::Spinner::new().size(16.0));
    }
    ui.colored_label(MUTED, label);
}

pub(super) fn save_settings(config: ClientConfig, paths: AppPaths) -> TaskResult {
    if let Err(error) = config.validate().and_then(|_| config.save(&paths)) {
        return TaskResult::Other(Feedback {
            text: format!("无法保存配置：{error}。请检查设置后重试。"),
            error: true,
        });
    }
    TaskResult::Saved(
        match set_autostart(
            config.sync.start_at_login,
            &paths.root,
            AutostartTarget::Desktop,
        ) {
            Ok(()) => Feedback {
                text: if config.server.is_configured() {
                    "配置已保存。"
                } else {
                    "配置已保存。未填写远端地址，同步已停止。"
                }
                .into(),
                error: false,
            },
            Err(error) => Feedback {
                text: format!("配置已保存，但开机启动设置失败：{error}。请检查系统权限后重试。"),
                error: true,
            },
        },
    )
}

pub(super) fn test_remote_connection(config: &ClientConfig, no_proxy: bool) -> anyhow::Result<()> {
    anyhow::ensure!(config.server.is_configured(), "请先填写服务端地址");
    config.validate()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let client = RemoteClient::new(
            &config.server,
            no_proxy || !config.sync.use_system_proxy,
            config.sync.timeout_seconds,
            config.sync.ignore_certificate_errors,
        )
        .await?;
        client.test_connection().await.map_err(|error| match error {
            ClientApiError::Http { status: 401, .. } => {
                anyhow::anyhow!("认证失败（HTTP 401），请检查账号和密码")
            }
            ClientApiError::Http { status: 403, .. } => {
                anyhow::anyhow!("访问被拒绝（HTTP 403），请检查凭证和访问权限")
            }
            ClientApiError::Http { status, .. } => {
                anyhow::anyhow!("服务端返回 HTTP {status}，请检查地址和服务端类型")
            }
            ClientApiError::Network(error) if error.is_timeout() => anyhow::anyhow!("请求超时"),
            ClientApiError::Network(error) => anyhow::anyhow!("{}", error.without_url()),
            error => anyhow::Error::new(error),
        })
    })
}

#[cfg(all(test, feature = "server"))]
mod connection_tests {
    use super::*;
    use axum::Router;
    use axum::http::{HeaderMap, Method, StatusCode, header};
    use axum::routing::any;

    #[tokio::test]
    async fn connection_test_checks_current_credentials_without_writing_to_server() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut config = ClientConfig::default();
        config.server.server_address = format!("http://{}", listener.local_addr().unwrap());
        config.server.user_name = "user".into();
        config.server.password = "wrong".into();
        let app = Router::new().route(
            "/",
            any(|method: Method, headers: HeaderMap| async move {
                if method.as_str() != "PROPFIND" {
                    return StatusCode::METHOD_NOT_ALLOWED;
                }
                if headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    != Some("Basic dXNlcjpwYXNz")
                {
                    return StatusCode::UNAUTHORIZED;
                }
                StatusCode::MULTI_STATUS
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        tokio::task::spawn_blocking(move || {
            let error = test_remote_connection(&config, true).unwrap_err();
            assert!(error.to_string().contains("401"));
            config.server.password = "pass".into();
            test_remote_connection(&config, true).unwrap();
        })
        .await
        .unwrap();
        server.abort();
    }
}
