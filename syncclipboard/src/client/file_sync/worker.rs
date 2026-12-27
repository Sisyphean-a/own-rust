use super::*;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

pub(crate) struct Worker {
    pub commands: mpsc::UnboundedSender<(String, Action)>,
    pub updates: watch::Receiver<Status>,
}
impl Worker {
    pub fn new(paths: AppPaths, no_proxy: bool) -> Result<Self> {
        let (commands, mut rx) = mpsc::unbounded_channel::<(String, Action)>();
        let (tx, updates) = watch::channel(Status::default());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        std::thread::Builder::new()
            .name("file-sync".into())
            .spawn(move || {
                runtime.block_on(async move {
                    let mut active: Option<(String, Session)> = None;
                    let mut delay = 0;
                    loop {
                        let cmd = tokio::select! {
                            v=rx.recv()=>match v{Some(v)=>Some(v),None=>break},
                            _=tokio::time::sleep(Duration::from_secs(delay))=>None,
                        };
                        let init = async {
                            let config = ClientConfig::load(&paths)?;
                            let key = digest(&serde_json::to_vec(&config)?);
                            if active.as_ref().is_none_or(|(k, _)| *k != key) {
                                active =
                                    Some((key, Session::open(&paths, &config, no_proxy).await?));
                            }
                            Ok::<_, anyhow::Error>(())
                        }
                        .await;
                        if let Err(e) = init {
                            active = None;
                            delay = 5;
                            tx.send_replace(Status {
                                message: format!("{e:#}"),
                                ..Default::default()
                            });
                            continue;
                        }
                        let s = &mut active.as_mut().unwrap().1;
                        let manual = cmd.is_some();
                        let result = if let Some((scope, action)) = cmd {
                            s.status.action_error.clear();
                            if scope != s.status.scope {
                                Err(anyhow::anyhow!("服务器已切换，请重新操作"))
                            } else {
                                s.command(action).await
                            }
                        } else if s.status.tasks.is_empty() {
                            if tx.borrow().scope != s.status.scope {
                                tx.send_replace(s.status.clone());
                            }
                            delay = 5;
                            continue;
                        } else {
                            s.cycle(None).await
                        };
                        match result {
                            Ok(()) => {
                                delay = if s.pending.is_empty() || !s.status.conflicts.is_empty() {
                                    3
                                } else {
                                    1
                                };
                                s.status.message = if s.status.tasks.is_empty() {
                                    "未启用任务".into()
                                } else if !s.status.conflicts.is_empty() {
                                    format!(
                                        "{} 个文件等待选择，其余文件继续同步",
                                        s.status.conflicts.len()
                                    )
                                } else if !s.pending.is_empty() {
                                    "正在确认本地改动…".into()
                                } else {
                                    format!("已对账 · {}", chrono::Local::now().format("%H:%M:%S"))
                                };
                            }
                            Err(e) => {
                                delay = if manual { 3 } else { (delay * 2).clamp(3, 30) };
                                if manual {
                                    s.status.action_error = format!("{e:#}");
                                }
                                s.status.message = format!("{e:#} · {delay} 秒后重试对账");
                            }
                        }
                        tx.send_replace(s.status.clone());
                    }
                })
            })?;
        Ok(Self { commands, updates })
    }
}
