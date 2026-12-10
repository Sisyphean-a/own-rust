//! 桌面通知。失败时只记录日志，不影响同步。

pub fn show(summary: &str, body: &str) {
    let mut notification = notify_rust::Notification::new();
    notification
        .summary(summary)
        .body(body)
        .appname("SyncClipboard");
    if let Err(error) = notification.show() {
        tracing::debug!("无法显示桌面通知: {error}");
    }
}
