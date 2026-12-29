mod tasks;

use std::sync::mpsc;

use gpui::{
    AnyElement, ClickEvent, Context, Div, Entity, FontWeight, Subscription, Window, div,
    prelude::*, px, rgb,
};
use gpui_component::{
    Disableable, Icon, IconName, Sizable, WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    checkbox::Checkbox,
    dialog::DialogButtonProps,
    h_flex,
    input::{Input, InputEvent, InputState},
    scroll::ScrollableElement as _,
    spinner::Spinner,
    tooltip::Tooltip,
    v_flex,
};
use syncclipboard::client::config::{AppPaths, ClientConfig, ServerType};
use syncclipboard::client::desktop::Feedback;

use tasks::{SettingsAction, save_settings, test_remote_connection};

use super::super::theme::{card, colors, heading, muted};
use super::GuiApp;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsPage {
    Remote,
    Sync,
}

#[derive(Clone, Copy)]
enum Field {
    ServerAddress,
    UserName,
    Password,
    S3Bucket,
    S3Region,
    S3ObjectPrefix,
    IntervalSeconds,
    MaxFileMb,
}

struct SettingsInputs {
    server_address: Entity<InputState>,
    user_name: Entity<InputState>,
    password: Entity<InputState>,
    s3_bucket: Entity<InputState>,
    s3_region: Entity<InputState>,
    s3_object_prefix: Entity<InputState>,
    interval_seconds: Entity<InputState>,
    max_file_mb: Entity<InputState>,
}

pub(super) struct Settings {
    config: ClientConfig,
    settings_page: SettingsPage,
    settings_feedback: Option<Feedback>,
    connection_feedback: Option<Feedback>,
    settings_task: Option<(SettingsAction, mpsc::Receiver<tasks::TaskResult>)>,
    no_proxy: bool,
    max_file_mb: u64,
    show_password: bool,
    #[cfg(windows)]
    local_savings: Result<u64, String>,
    inputs: Option<SettingsInputs>,
    input_subscriptions: Vec<Subscription>,
}

impl Settings {
    pub(super) fn new(config: ClientConfig, no_proxy: bool) -> Self {
        let max_file_mb = (config.sync.max_file_bytes / (1024 * 1024)).max(1);
        Self {
            config,
            settings_page: SettingsPage::Remote,
            settings_feedback: None,
            connection_feedback: None,
            settings_task: None,
            no_proxy,
            max_file_mb,
            show_password: false,
            #[cfg(windows)]
            local_savings: Ok(0),
            inputs: None,
            input_subscriptions: Vec::new(),
        }
    }

    pub(super) fn config(&self) -> &ClientConfig {
        &self.config
    }

    pub(super) fn open_remote_page(&mut self) {
        self.settings_page = SettingsPage::Remote;
    }

    pub(super) fn task_pending(&self) -> bool {
        self.settings_task.is_some()
    }

    pub(super) fn save_for_start(&mut self, paths: &AppPaths) -> anyhow::Result<()> {
        self.config.sync.max_file_bytes = self.max_file_mb.saturating_mul(1024 * 1024);
        self.config.validate().and_then(|_| self.config.save(paths))
    }

    fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<GuiApp>) {
        if self.inputs.is_some() {
            return;
        }
        let server = self.config.server.clone();
        let sync = self.config.sync.clone();
        let show_password = self.show_password;
        let max_file_mb = self.max_file_mb;
        let server_address = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("例如 http://127.0.0.1:5033")
                .default_value(server.server_address)
        });
        let user_name = cx.new(|cx| InputState::new(window, cx).default_value(server.user_name));
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(!show_password)
                .default_value(server.password)
        });
        let s3_bucket = cx.new(|cx| InputState::new(window, cx).default_value(server.s3_bucket));
        let s3_region = cx.new(|cx| InputState::new(window, cx).default_value(server.s3_region));
        let s3_object_prefix =
            cx.new(|cx| InputState::new(window, cx).default_value(server.s3_object_prefix));
        let interval_seconds = cx.new(|cx| {
            InputState::new(window, cx)
                .validate(|value, _| !value.is_empty() && value.parse::<u64>().is_ok())
                .default_value(sync.interval_seconds.to_string())
        });
        let max_file_mb_input = cx.new(|cx| {
            InputState::new(window, cx)
                .validate(|value, _| !value.is_empty() && value.parse::<u64>().is_ok())
                .default_value(max_file_mb.to_string())
        });

        self.input_subscriptions = vec![
            subscribe_input(&server_address, Field::ServerAddress, window, cx),
            subscribe_input(&user_name, Field::UserName, window, cx),
            subscribe_input(&password, Field::Password, window, cx),
            subscribe_input(&s3_bucket, Field::S3Bucket, window, cx),
            subscribe_input(&s3_region, Field::S3Region, window, cx),
            subscribe_input(&s3_object_prefix, Field::S3ObjectPrefix, window, cx),
            subscribe_input(&interval_seconds, Field::IntervalSeconds, window, cx),
            subscribe_input(&max_file_mb_input, Field::MaxFileMb, window, cx),
        ];
        self.inputs = Some(SettingsInputs {
            server_address,
            user_name,
            password,
            s3_bucket,
            s3_region,
            s3_object_prefix,
            interval_seconds,
            max_file_mb: max_file_mb_input,
        });
    }

    fn apply_field_change(
        &mut self,
        field: Field,
        value: &str,
        window: &mut Window,
        cx: &mut Context<GuiApp>,
    ) {
        match field {
            Field::ServerAddress => {
                self.config.server.server_address = value.to_string();
                self.connection_feedback = None;
            }
            Field::UserName => {
                self.config.server.user_name = value.to_string();
                self.connection_feedback = None;
            }
            Field::Password => {
                self.config.server.password = value.to_string();
                self.connection_feedback = None;
            }
            Field::S3Bucket => {
                self.config.server.s3_bucket = value.to_string();
                self.connection_feedback = None;
            }
            Field::S3Region => {
                self.config.server.s3_region = value.to_string();
                self.connection_feedback = None;
            }
            Field::S3ObjectPrefix => {
                self.config.server.s3_object_prefix = value.to_string();
                self.connection_feedback = None;
            }
            Field::IntervalSeconds => {
                if let Ok(parsed) = value.trim().parse::<u64>() {
                    let clamped = parsed.clamp(1, 3600);
                    self.config.sync.interval_seconds = clamped;
                    if clamped != parsed {
                        self.set_field_text(field, clamped.to_string(), window, cx);
                    }
                }
            }
            Field::MaxFileMb => {
                if let Ok(parsed) = value.trim().parse::<u64>() {
                    let clamped = parsed.clamp(1, 4096);
                    self.max_file_mb = clamped;
                    if clamped != parsed {
                        self.set_field_text(field, clamped.to_string(), window, cx);
                    }
                }
            }
        }
    }

    fn set_field_text(
        &mut self,
        field: Field,
        value: String,
        window: &mut Window,
        cx: &mut Context<GuiApp>,
    ) {
        let Some(inputs) = &self.inputs else {
            return;
        };
        let entity = match field {
            Field::IntervalSeconds => &inputs.interval_seconds,
            Field::MaxFileMb => &inputs.max_file_mb,
            _ => return,
        };
        entity.update(cx, |state, cx| state.set_value(value, window, cx));
    }

    fn sync_inputs_from_config(&mut self, window: &mut Window, cx: &mut Context<GuiApp>) {
        let Some(inputs) = &self.inputs else {
            return;
        };
        let server = &self.config.server;
        let sync = &self.config.sync;
        let masked = !self.show_password;
        inputs.server_address.update(cx, |state, cx| {
            state.set_value(server.server_address.clone(), window, cx)
        });
        inputs.user_name.update(cx, |state, cx| {
            state.set_value(server.user_name.clone(), window, cx)
        });
        inputs.password.update(cx, |state, cx| {
            state.set_value(server.password.clone(), window, cx);
            state.set_masked(masked, window, cx);
        });
        inputs.s3_bucket.update(cx, |state, cx| {
            state.set_value(server.s3_bucket.clone(), window, cx)
        });
        inputs.s3_region.update(cx, |state, cx| {
            state.set_value(server.s3_region.clone(), window, cx)
        });
        inputs.s3_object_prefix.update(cx, |state, cx| {
            state.set_value(server.s3_object_prefix.clone(), window, cx)
        });
        inputs.interval_seconds.update(cx, |state, cx| {
            state.set_value(sync.interval_seconds.to_string(), window, cx)
        });
        inputs.max_file_mb.update(cx, |state, cx| {
            state.set_value(self.max_file_mb.to_string(), window, cx)
        });
    }

    fn reload_config(&mut self, paths: &AppPaths, window: &mut Window, cx: &mut Context<GuiApp>) {
        self.settings_feedback = Some(match ClientConfig::load(paths) {
            Ok(config) => {
                self.max_file_mb = (config.sync.max_file_bytes / (1024 * 1024)).max(1);
                self.config = config;
                self.show_password = false;
                self.connection_feedback = None;
                self.sync_inputs_from_config(window, cx);
                Feedback {
                    text: "已重新读取配置。".into(),
                    error: false,
                }
            }
            Err(error) => Feedback {
                text: format!("无法读取配置：{error}。请检查数据目录。"),
                error: true,
            },
        });
    }
}

fn subscribe_input(
    entity: &Entity<InputState>,
    field: Field,
    window: &mut Window,
    cx: &mut Context<GuiApp>,
) -> Subscription {
    cx.subscribe_in(
        entity,
        window,
        move |app, input, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value();
                app.settings
                    .apply_field_change(field, value.as_ref(), window, cx);
                cx.notify();
            }
        },
    )
}

fn field(label: &'static str, control: impl IntoElement) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(muted(label))
        .child(control)
}

fn feedback_line(feedback: &Feedback) -> Div {
    div()
        .text_sm()
        .text_color(rgb(if feedback.error {
            colors().danger
        } else {
            colors().accent
        }))
        .child(feedback.text.clone())
}

impl GuiApp {
    pub(super) fn ui_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.settings.ensure_inputs(window, cx);
        let idle = self.settings.settings_task.is_none();
        let page = self.settings.settings_page;
        let nav = h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .child(self.settings_tab(SettingsPage::Remote, "远端连接", IconName::Globe, cx))
            .child(self.settings_tab(SettingsPage::Sync, "同步偏好", IconName::Settings2, cx));
        let content = match page {
            SettingsPage::Remote => self.ui_remote_settings(idle, cx),
            SettingsPage::Sync => {
                self.ui_sync_settings(idle, window.viewport_size().width < px(980.), cx)
            }
        };
        let footer = self.ui_settings_footer(idle, cx);
        v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(nav)
            .child(
                div().flex_1().min_h_0().w_full().child(
                    v_flex()
                        .id("settings-scroll")
                        .w_full()
                        .max_w(px(920.))
                        .gap_3()
                        .overflow_y_scrollbar()
                        .child(content),
                ),
            )
            .child(footer)
            .into_any_element()
    }

    fn settings_switch_page(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        self.settings.settings_page = page;
        #[cfg(windows)]
        if page == SettingsPage::Sync {
            self.settings.local_savings = crate::quick_history::saved_bytes(&self.paths.root)
                .map_err(|error| error.to_string());
        }
        cx.notify();
    }

    fn settings_tab(
        &self,
        page: SettingsPage,
        label: &'static str,
        icon: IconName,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let selected = self.settings.settings_page == page;
        h_flex()
            .id(label)
            .h(px(36.))
            .px_3()
            .gap_2()
            .items_center()
            .rounded_lg()
            .cursor_pointer()
            .when(selected, |this| {
                this.bg(rgb(colors().tint))
                    .text_color(rgb(colors().accent))
                    .font_weight(FontWeight::SEMIBOLD)
            })
            .when(!selected, |this| {
                this.text_color(rgb(colors().muted))
                    .hover(|style| style.bg(rgb(colors().line)).text_color(rgb(colors().text)))
            })
            .child(Icon::new(icon).size_4())
            .child(label)
            .on_click(cx.listener(move |app, _: &ClickEvent, _window, cx| {
                app.settings_switch_page(page, cx);
            }))
    }

    fn ui_remote_settings(&mut self, idle: bool, cx: &mut Context<Self>) -> AnyElement {
        let server = self.settings.config.server.clone();
        let sync = self.settings.config.sync.clone();
        let Some(inputs) = self.settings.inputs.as_ref() else {
            return v_flex().into_any_element();
        };
        let password_input = inputs.password.clone();
        let show_password = self.settings.show_password;
        let wait_tip = "请等待当前设置任务完成";

        let test_button = Button::new("test-connection")
            .label("测试连接")
            .outline()
            .disabled(!idle)
            .tooltip(if idle {
                "测试当前填写的配置，不保存或启动同步"
            } else {
                wait_tip
            })
            .on_click(cx.listener(|app, _: &ClickEvent, _window, cx| {
                let (config, no_proxy) = (app.settings.config.clone(), app.settings.no_proxy);
                app.settings
                    .run_settings_task(SettingsAction::Test, move || {
                        tasks::TaskResult::Other(match test_remote_connection(&config, no_proxy) {
                            Ok(()) => Feedback {
                                text: "连接测试通过，未保存配置。".into(),
                                error: false,
                            },
                            Err(error) => Feedback {
                                text: format!("连接测试失败：{error}。检查连接设置后重试。"),
                                error: true,
                            },
                        })
                    });
                cx.notify();
            }));

        let mut server_card = card().child(
            h_flex()
                .justify_between()
                .items_center()
                .gap_3()
                .child(
                    v_flex()
                        .gap_1()
                        .child(heading("服务器连接"))
                        .child(muted("配置远端服务地址与账户凭据")),
                )
                .child(test_button),
        );
        if let Some(feedback) = &self.settings.connection_feedback {
            server_card = server_card.child(feedback_line(feedback));
        }

        let mut type_buttons = h_flex().gap_2().flex_wrap();
        for (ix, kind) in [ServerType::Official, ServerType::Webdav, ServerType::S3]
            .into_iter()
            .enumerate()
        {
            let selected = server.server_type == kind;
            type_buttons = type_buttons.child(
                Button::new(("server-type", ix))
                    .label(server_type_label(kind))
                    .small()
                    .when(selected, |button| button.primary())
                    .when(!selected, |button| button.outline())
                    .disabled(!idle)
                    .on_click(cx.listener(move |app, _: &ClickEvent, _window, cx| {
                        if app.settings.config.server.server_type != kind {
                            app.settings.config.server.server_type = kind;
                            app.settings.connection_feedback = None;
                            cx.notify();
                        }
                    })),
            );
        }
        server_card = server_card
            .child(field("服务器类型", type_buttons))
            .child(field(
                "服务器地址",
                Input::new(&inputs.server_address).w_full().disabled(!idle),
            ));

        let password_toggle = Button::new("toggle-password")
            .label(if show_password {
                "隐藏密码"
            } else {
                "显示密码"
            })
            .small()
            .ghost()
            .disabled(!idle)
            .on_click(cx.listener(move |app, _: &ClickEvent, window, cx| {
                app.settings.show_password = !app.settings.show_password;
                let masked = !app.settings.show_password;
                password_input.update(cx, |state, cx| state.set_masked(masked, window, cx));
                cx.notify();
            }));
        let password_field = v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(muted("密码"))
                    .child(password_toggle),
            )
            .child(Input::new(&inputs.password).w_full().disabled(!idle));
        server_card = server_card.child(
            h_flex()
                .items_start()
                .gap_3()
                .child(field(
                    "用户名",
                    Input::new(&inputs.user_name).w_full().disabled(!idle),
                ))
                .child(password_field),
        );

        if server.server_type == ServerType::S3 {
            let mut s3 = v_flex()
                .gap_3()
                .border_t_1()
                .border_color(rgb(colors().line))
                .pt_3()
                .mt_1()
                .child(heading("S3 存储"));
            s3 = s3.child(
                h_flex()
                    .items_start()
                    .gap_3()
                    .child(field(
                        "存储桶",
                        Input::new(&inputs.s3_bucket).w_full().disabled(!idle),
                    ))
                    .child(field(
                        "区域",
                        Input::new(&inputs.s3_region).w_full().disabled(!idle),
                    )),
            );
            s3 = s3.child(field(
                "对象前缀",
                Input::new(&inputs.s3_object_prefix)
                    .w_full()
                    .disabled(!idle),
            ));
            s3 = s3.child(
                Checkbox::new("s3-path-style")
                    .label("使用路径样式")
                    .checked(server.s3_force_path_style)
                    .disabled(!idle)
                    .on_click(cx.listener(|app, checked: &bool, _window, cx| {
                        app.settings.config.server.s3_force_path_style = *checked;
                        app.settings.connection_feedback = None;
                        cx.notify();
                    })),
            );
            server_card = server_card.child(s3);
        }

        let proxy = Checkbox::new("use-system-proxy")
            .label("使用系统代理")
            .checked(sync.use_system_proxy)
            .disabled(!idle)
            .on_click(cx.listener(|app, checked: &bool, _window, cx| {
                app.settings.config.sync.use_system_proxy = *checked;
                app.settings.connection_feedback = None;
                cx.notify();
            }));
        let ignore_certificate = div()
            .id("ignore-certificate-tip")
            .tooltip(|window, cx| {
                Tooltip::new("仅用于可信测试环境；开启后无法验证服务器身份").build(window, cx)
            })
            .child(
                Checkbox::new("ignore-certificate-errors")
                    .label("忽略证书错误")
                    .checked(sync.ignore_certificate_errors)
                    .disabled(!idle)
                    .on_click(cx.listener(|app, checked: &bool, _window, cx| {
                        app.settings.config.sync.ignore_certificate_errors = *checked;
                        app.settings.connection_feedback = None;
                        cx.notify();
                    })),
            );
        let mut network = card().child(heading("网络与证书")).child(
            h_flex()
                .flex_wrap()
                .items_center()
                .gap_4()
                .child(proxy)
                .child(ignore_certificate),
        );
        if sync.ignore_certificate_errors {
            network = network.child(
                div()
                    .text_sm()
                    .text_color(rgb(colors().warning))
                    .child("已关闭服务器证书验证"),
            );
        }

        v_flex()
            .w_full()
            .gap_3()
            .child(server_card)
            .child(network)
            .into_any_element()
    }

    fn ui_sync_settings(
        &mut self,
        idle: bool,
        stacked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sync = self.settings.config.sync.clone();
        let Some(inputs) = self.settings.inputs.as_ref() else {
            return v_flex().into_any_element();
        };

        let history_sync = div()
            .id("history-sync-tip")
            .tooltip(|window, cx| {
                Tooltip::new("关闭后不批量同步历史，当前剪贴板同步和本地记录仍可用。")
                    .build(window, cx)
            })
            .child(
                Checkbox::new("history-sync")
                    .label("自动同步历史记录")
                    .checked(sync.history_sync_on)
                    .disabled(!idle)
                    .on_click(cx.listener(|app, checked: &bool, _window, cx| {
                        app.settings.config.sync.history_sync_on = *checked;
                        cx.notify();
                    })),
            );
        let left = card().child(heading("自动同步")).child(
            v_flex()
                .gap_2()
                .child(
                    Checkbox::new("sync-switch")
                        .label("自动同步剪贴板")
                        .checked(sync.sync_switch_on)
                        .disabled(!idle)
                        .on_click(cx.listener(|app, checked: &bool, _window, cx| {
                            app.settings.config.sync.sync_switch_on = *checked;
                            cx.notify();
                        })),
                )
                .child(history_sync)
                .child(
                    Checkbox::new("push-switch")
                        .label("上传本机剪贴板")
                        .checked(sync.push_switch_on)
                        .disabled(!idle)
                        .on_click(cx.listener(|app, checked: &bool, _window, cx| {
                            app.settings.config.sync.push_switch_on = *checked;
                            cx.notify();
                        })),
                )
                .child(
                    Checkbox::new("pull-switch")
                        .label("拉取远端剪贴板")
                        .checked(sync.pull_switch_on)
                        .disabled(!idle)
                        .on_click(cx.listener(|app, checked: &bool, _window, cx| {
                            app.settings.config.sync.pull_switch_on = *checked;
                            cx.notify();
                        })),
                )
                .child(
                    Checkbox::new("do-not-upload-when-cut")
                        .label("剪切时不上传")
                        .checked(sync.do_not_upload_when_cut)
                        .disabled(!idle)
                        .on_click(cx.listener(|app, checked: &bool, _window, cx| {
                            app.settings.config.sync.do_not_upload_when_cut = *checked;
                            cx.notify();
                        })),
                ),
        );

        #[cfg(windows)]
        let left = {
            let local_savings = self.settings.local_savings.clone();
            let local = v_flex()
                .gap_2()
                .border_t_1()
                .border_color(rgb(colors().line))
                .pt_3()
                .child(heading("本地快捷剪贴板"))
                .child(
                    Checkbox::new("compress-local-images")
                        .label("自动压缩 24 小时未使用的图片")
                        .checked(sync.compress_local_images)
                        .disabled(!idle)
                        .on_click(cx.listener(|app, checked: &bool, _window, cx| {
                            app.settings.config.sync.compress_local_images = *checked;
                            cx.notify();
                        })),
                )
                .child(muted(
                    "仅处理本机副本。照片可能轻微损失画质，关闭后不会还原。",
                ))
                .child(match local_savings {
                    Ok(bytes) => muted(format!(
                        "现有图片已节省 {:.1} MiB",
                        bytes as f64 / 1_048_576.0
                    ))
                    .into_any_element(),
                    Err(error) => div()
                        .id("savings-error-tip")
                        .tooltip(move |window, cx| Tooltip::new(error.clone()).build(window, cx))
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(colors().warning))
                                .child("暂时无法读取节省空间"),
                        )
                        .into_any_element(),
                });
            left.child(local)
        };

        let interval_input = Input::new(&inputs.interval_seconds)
            .w_full()
            .disabled(!idle)
            .suffix(muted("秒"));
        let max_input = Input::new(&inputs.max_file_mb)
            .w_full()
            .disabled(!idle)
            .suffix(muted("MB"));
        let right = card()
            .child(heading("频率与大小"))
            .child(
                h_flex()
                    .items_start()
                    .gap_3()
                    .child(field("轮询间隔", interval_input))
                    .child(field("内容大小上限", max_input)),
            )
            .child(
                v_flex()
                    .gap_2()
                    .border_t_1()
                    .border_color(rgb(colors().line))
                    .pt_3()
                    .child(heading("桌面行为"))
                    .child(
                        Checkbox::new("start-at-login")
                            .label("登录时启动")
                            .checked(sync.start_at_login)
                            .disabled(!idle)
                            .on_click(cx.listener(|app, checked: &bool, _window, cx| {
                                app.settings.config.sync.start_at_login = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        Checkbox::new("notify-downloaded")
                            .label("拉取后显示通知")
                            .checked(sync.notify_on_downloaded)
                            .disabled(!idle)
                            .on_click(cx.listener(|app, checked: &bool, _window, cx| {
                                app.settings.config.sync.notify_on_downloaded = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        Checkbox::new("notify-manual-upload")
                            .label("手动上传后显示通知")
                            .checked(sync.notify_on_manual_upload)
                            .disabled(!idle)
                            .on_click(cx.listener(|app, checked: &bool, _window, cx| {
                                app.settings.config.sync.notify_on_manual_upload = *checked;
                                cx.notify();
                            })),
                    ),
            );

        if stacked {
            return v_flex()
                .w_full()
                .gap_3()
                .child(left)
                .child(right)
                .into_any_element();
        }
        h_flex()
            .w_full()
            .items_start()
            .gap_3()
            .child(left.flex_1().min_w_0())
            .child(right.flex_1().min_w_0())
            .into_any_element()
    }

    fn ui_settings_footer(&mut self, idle: bool, cx: &mut Context<Self>) -> AnyElement {
        let wait_tip = "请等待当前设置任务完成";
        let mut footer = v_flex()
            .flex_shrink_0()
            .gap_2()
            .px_4()
            .py_3()
            .rounded_xl()
            .border_1()
            .border_color(rgb(colors().line))
            .bg(rgb(colors().panel));
        if let Some(feedback) = &self.settings.settings_feedback {
            footer = footer.child(feedback_line(feedback));
        }

        let status: AnyElement = if let Some((action, _)) = &self.settings.settings_task {
            h_flex()
                .flex_1()
                .gap_2()
                .child(Spinner::new().small())
                .child(muted(action.label()))
                .into_any_element()
        } else {
            div().flex_1().into_any_element()
        };

        let app_entity = cx.entity();
        let reload_button = Button::new("reload-config")
            .label("重新读取配置")
            .outline()
            .disabled(!idle)
            .tooltip(if idle {
                "从磁盘重新读取配置"
            } else {
                wait_tip
            })
            .on_click(cx.listener(move |_app, _: &ClickEvent, window, cx| {
                window.open_dialog(cx, {
                    let app_entity = app_entity.clone();
                    move |dialog, _, _| {
                        let app_for_ok = app_entity.clone();
                        dialog
                            .title("重新读取配置")
                            .child(muted(
                                "磁盘中的配置将替换当前填写的内容，未保存的修改会丢失。",
                            ))
                            .confirm()
                            .button_props(
                                DialogButtonProps::default()
                                    .ok_text("重新读取配置")
                                    .cancel_text("取消")
                                    .ok_variant(ButtonVariant::Danger),
                            )
                            .w(px(400.))
                            .on_ok(move |_, window, cx| {
                                app_for_ok.update(cx, |app, cx| {
                                    let paths = app.paths.clone();
                                    app.settings.reload_config(&paths, window, cx);
                                    cx.notify();
                                });
                                true
                            })
                    }
                });
            }));
        let open_dir_button = Button::new("open-data-dir")
            .label("打开数据目录")
            .outline()
            .disabled(!idle)
            .tooltip(if idle {
                "打开配置与数据所在目录"
            } else {
                wait_tip
            })
            .on_click(cx.listener(|app, _: &ClickEvent, _window, cx| {
                let paths = app.paths.clone();
                if let Err(error) = open_data_dir(&paths) {
                    app.settings.settings_feedback = Some(Feedback {
                        text: format!("无法打开数据目录：{error}。请检查目录是否存在。"),
                        error: true,
                    });
                }
                cx.notify();
            }));
        let save_button = Button::new("save-settings")
            .label("保存并应用")
            .primary()
            .disabled(!idle)
            .tooltip(if idle {
                "保存后自动应用，不会恢复手动停止的同步"
            } else {
                wait_tip
            })
            .on_click(cx.listener(|app, _: &ClickEvent, _window, cx| {
                app.settings.config.sync.max_file_bytes =
                    app.settings.max_file_mb.saturating_mul(1024 * 1024);
                let (config, paths) = (app.settings.config.clone(), app.paths.clone());
                app.settings
                    .run_settings_task(SettingsAction::Save, move || save_settings(config, paths));
                cx.notify();
            }));

        footer = footer.child(
            h_flex()
                .items_center()
                .gap_2()
                .child(reload_button)
                .child(open_dir_button)
                .child(status)
                .child(save_button),
        );
        footer.into_any_element()
    }
}

fn open_data_dir(paths: &AppPaths) -> std::io::Result<()> {
    let command = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(command)
        .arg(&paths.root)
        .spawn()
        .map(|_| ())
}

fn server_type_label(kind: ServerType) -> &'static str {
    match kind {
        ServerType::Official => "官方兼容服务端",
        ServerType::Webdav => "WebDAV 存储",
        ServerType::S3 => "S3 对象存储",
    }
}
