# 项目记忆入口

`.codestable/` 是整个单仓库的唯一默认记忆入口。开始工作时先读取本文件、`architecture/INDEX.md`，再按目标子项目读取对应架构页和领域上下文。

## 当前硬边界

- 各子项目是独立的 Rust 项目；根目录只做 Cargo workspace 聚合，不提供共享依赖或统一二进制。
- `syncclipboard/` 的外部契约以官方 SyncClipboard 项目的协议为准：HTTP 路径、JSON 字段与大小写、Basic 认证、profile/hash 算法、传输数据命名和 SignalR 消息必须保持一致。
- 协议细节以 `syncclipboard/tests/` 的契约测试和本机运行结果校验；记忆只保存稳定规则和取舍原因。
- 服务端数据目录、账号配置和清理策略属于可观察行为；不得为通过测试而静默降级或伪造成功。
- 客户端支持官方 SyncClipboard、WebDAV、S3 三种远端。Windows 支持完整剪贴板（文本/图片/文件列表），其他平台的文件列表同步尚未实现。
- GUI 是可选 `gui` feature；修改 GUI 必须保持 CLI 与 GUI 共用同一同步引擎，不得复制协议逻辑。

## 最小验证

- 全仓库：`cargo test --workspace`
- `syncclipboard/`：`cargo test`、`cargo clippy --all-targets`、`cargo build --release --bins`
- GUI：`cargo check --no-default-features --features gui --bin syncclipboard-gui`；发布使用 `cargo build --profile desktop --no-default-features --features gui --bin syncclipboard-gui`。

记忆页面只记录已验证的术语、稳定规则、架构边界和重要原因；任务过程、截图、生成产物和普通实现细节不进入这里。
