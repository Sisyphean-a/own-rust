//! SyncClipboard Rust 重写。
//!
//! 对外协议模型、profile 语义、服务端和客户端共享本 crate 的实现。

pub mod client;
pub mod core;
#[cfg(feature = "server")]
pub mod server;

pub const APP_VERSION: &str = "3.3.5";
pub const APP_NAME: &str = "SyncClipboard";
