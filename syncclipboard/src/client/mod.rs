//! 剪贴板同步客户端。

pub mod api;
pub mod clipboard;
pub mod config;
#[cfg(feature = "desktop-agent")]
pub mod desktop;
pub mod history;
pub mod notify;
pub mod platform;
pub mod remote;
pub mod signalr;
pub mod sync;
