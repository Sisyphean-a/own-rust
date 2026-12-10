# own-rust

这是一个包含多个独立 Rust 项目的单仓库。每个子目录都是一个完整项目，拥有自己的 `Cargo.toml`、源码、测试和运行文档。

## 子项目

| 目录 | 技术栈 | 用途 |
| --- | --- | --- |
| [`syncclipboard/`](syncclipboard/README.md) | Rust + Tokio + Axum + egui | SyncClipboard 服务端、CLI 客户端与桌面 GUI 的完整重写，保持官方 HTTP / WebDAV / SignalR 协议 |

各项目独立构建和测试，根目录只提供 Cargo workspace 聚合，不定义共享依赖或统一入口。后续新增项目时，在根 `Cargo.toml` 的 `members` 中加入对应目录。

## 开发命令

命令在对应子项目目录执行：

```bash
cd syncclipboard
cargo test
cargo build --release --bins
cargo build --profile desktop --no-default-features --features gui --bin syncclipboard-gui
```

根目录也可运行聚合检查：

```bash
cargo test --workspace
```

## 仓库边界

- 每个子项目保留自己的 `Cargo.toml`、测试、README 和运行期数据目录。
- 根目录不提供第二套依赖版本定义；依赖属于各子项目。
- `.codestable/` 是整个单仓库唯一的项目记忆入口，按子项目范围组织架构和领域规则。
- `target/`、`.tmp/`、运行期数据目录不纳入版本控制。
