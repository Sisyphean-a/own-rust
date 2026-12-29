//! 剪贴板同步客户端。

pub mod api;
pub mod clipboard;
pub mod config;
#[cfg(feature = "gui")]
pub mod desktop;
mod file_merge;
pub mod file_sync;
pub mod history;
pub mod notify;
pub mod platform;
pub mod remote;
pub mod signalr;
#[cfg(feature = "gui")]
pub mod snippets;
pub mod sync;
