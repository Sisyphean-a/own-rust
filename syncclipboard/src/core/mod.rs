//! 协议模型与 profile 语义，供服务端和客户端共享。

pub mod file_sync;
pub mod filter;
pub mod hash;
pub mod history_rules;
pub mod model;
pub mod owner_filter;
pub mod profile;
pub mod text_filter;

/// 文本库按整库传输，限制单次读写的内存占用。
pub const MAX_SNIPPET_BYTES: usize = 4 * 1024 * 1024;
