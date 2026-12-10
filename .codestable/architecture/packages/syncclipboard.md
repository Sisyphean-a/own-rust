# syncclipboard 包

## 职责

在 `syncclipboard/` 内以 Rust 重写 SyncClipboard：提供与官方服务端协议兼容的独立服务端、剪贴板同步客户端（CLI 与 egui 桌面 GUI）、历史同步与管理能力。

## 边界

- 源码入口：`syncclipboard/src/lib.rs`。
- 二进制：`src/bin/syncclipboard-server.rs`（独立服务端）、`src/bin/syncclipboard.rs`（CLI/后台客户端）、`src/bin/syncclipboard-gui.rs`（`gui` feature 下的桌面窗口）、`src/bin/syncclipboard-agent.rs`（Windows 托盘后台，`desktop-agent` feature）。
- `src/core/`：协议 DTO、哈希、profile 语义、过滤规则、历史共享规则；不依赖网络或平台剪贴板。
- `src/server/`：Axum HTTP/WebDAV 路由、Basic 认证、SQLite 历史库、清理任务、SignalR 服务端。
- `src/client/`：官方 API/WebDAV 客户端、SignalR 客户端、平台剪贴板、本地历史库、同步引擎、配置。
- 官方兼容性依赖：`E:\otherGit\SyncClipboard` 是协议事实来源，但本包构建、测试和运行不得依赖该目录存在。
- 客户端配置与运行期数据独立于官方 .NET 客户端；服务端 HTTP 契约、数据布局、SQLite 表结构和通知行为兼容官方。

## 依赖方向

`server` 与 `client` 依赖 `core`；`server` 不依赖 `client`。`client::config` 为内置服务端模式引用 `server::config` 的配置结构，`client::sync` 不依赖服务端内部实现。平台剪贴板代码由 `client::clipboard` 抽象隔离。

## 验证锚点

- 单元测试：哈希、文本阈值、文件/多文件组归档、EF 时间解析、DTO/时间序列化、标签/标题规则。
- `tests/server_api.rs`：真实 Axum 服务端上的认证、WebDAV、当前 profile、历史写入/查询/筛选/冲突/删除、错误码。
- `tests/signalr.rs`、`tests/signalr_client.rs`：SignalR 协商、握手、服务端推送与客户端订阅。
- `tests/https.rs`：自签名 HTTPS 下的 HTTP API 与 WSS。
- `tests/e2e_sync.rs`：两个客户端通过真实服务端同步短文本、长文本、图片、单文件、多文件组、单目录组、历史元数据与删除。
- `tests/common/`：集成测试共用服务端启动器。
- Windows 桌面版验证包含 `syncclipboard-gui` 与 `syncclipboard-agent`：关闭和重开窗口时，后台保持同一进程并继续同步；退出托盘时两者退出。GUI 的 `--smoke-test` 只验证数据目录与历史库初始化。

## 已知取舍

- 服务端兼容官方 EF Core 数据库，支持与官方服务端之间切换；客户端不读取官方客户端本地配置。
- 系统剪贴板适配见 [`client/clipboard.rs`](../../../syncclipboard/src/client/clipboard.rs)。Windows 和 Linux 支持文本、图片及文件列表；macOS 只支持文本与图片。Linux 使用 arboard 的 X11 或 Wayland Data Control 后端，并在客户端运行期间保留句柄，避免写入后立即失去剪贴板所有权。
- GUI 覆盖状态、配置、历史和一次性操作，包含系统托盘、开机启动和单实例。Windows 后台独占托盘、同步引擎和单实例锁，不依赖 egui；GUI 通过后台创建的匿名管道读取状态并发送操作，关窗不影响同步连接。非 Windows 保持同进程桌面宿主，复用 [`client/desktop.rs`](../../../syncclipboard/src/client/desktop.rs) 的同步控制器。未实现自动更新、全局快捷键/粘贴模拟和完整 i18n。
- 客户端实现官方 SyncClipboard、WebDAV、S3 三种远端；WebDAV/S3 仅同步当前 profile，不提供远端历史。
- 客户端可关闭自动历史同步；此开关不改变当前 profile 的兼容上传下载和本地数据管理。GUI 不进入历史页就不打开列表用的历史库。
- 不复刻官方桌面 UI 的视觉细节。
