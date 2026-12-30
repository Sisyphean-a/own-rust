# syncclipboard 包

## 职责

在 `syncclipboard/` 内以 Rust 重写 SyncClipboard：提供与官方服务端协议兼容的独立服务端、剪贴板同步客户端（CLI 与 GPUI 桌面 GUI）、历史同步与管理能力。

## 边界

- 源码入口：`syncclipboard/src/lib.rs`。
- 二进制：`src/bin/syncclipboard-server.rs`（独立服务端，默认 `server` feature）、`src/bin/syncclipboard.rs`（CLI/后台客户端）、`src/bin/syncclipboard-gui.rs`（`gui` feature 下的桌面客户端）。
- `src/core/`：协议 DTO、哈希、profile 语义、过滤规则、历史共享规则；不依赖网络或平台剪贴板。
- `src/server/`：Axum HTTP/WebDAV 路由、Basic 认证、SQLite 历史库、清理任务、SignalR 服务端。
- `src/client/`：官方 API/WebDAV 客户端、SignalR 客户端、平台剪贴板、本地历史库、同步引擎、配置。
- 官方兼容性依赖：`E:\otherGit\SyncClipboard` 是协议事实来源，但本包构建、测试和运行不得依赖该目录存在。
- 客户端配置与运行期数据独立于官方 .NET 客户端；服务端 HTTP 契约、数据布局、SQLite 表结构和通知行为兼容官方。

## 实现职责

- Windows [文本库](../../../syncclipboard/src/client/snippets.rs)按规范化服务地址和用户名隔离本机 SQLite。管理窗口直接对本地代次做条件写，托盘[后台对账](../../../syncclipboard/src/client/snippets/worker.rs)不依赖剪贴板连接。AES-256-GCM 绑定用途和远端版本，恢复码由用户单独保管，设备密钥通过当前 Windows 用户的 DPAPI 保护。
- Rust [文本库接口](../../../syncclipboard/src/server/api/snippets.rs)沿用 Basic 认证，单服务端实例维护一个库。GET /api/snippets 通过 x-revision 条件读取，PUT 按版本原子替换，冲突返回 409。整库密文上限 4 MiB，备份需一致地保存 server/data/snippets.db（SQLite WAL），服务端不持有解密密钥。

- [文件任务发现](../../../syncclipboard/src/client/file_sync/catalog.rs)通过已有版本接口保存保留条目 `:syncclipboard:selection-v1`，不作为本地文件下发。清单只携带选择项和可选的用户主目录相对位置，不传绝对路径；该条目名称不能通过本地文件路径校验。
- 桌面端的[配置文件同步](../../../syncclipboard/src/client/file_sync.rs)由 `DesktopController` 独立调度，不依赖剪贴板连接或管理窗口。它与 Rust 服务端共用 `core::file_sync`，在原认证下扩展 `/api/file-sync/`，不改变官方剪贴板契约。[版本库](../../../syncclipboard/src/server/file_sync.rs)使用独立 SQLite 和内容目录，备份或迁移时必须同时保留 `server/data/file_sync.db` 和 `server/file_sync/blobs/`，不套用剪贴板清理策略。

- [`core::profile`](../../../syncclipboard/src/core/profile.rs) 保留统一入口；本地内容校验、持久化路径和传输文件生命周期分别由内部模块负责，多文件组清单与 ZIP 处理归 `group`。
- [`client::sync`](../../../syncclipboard/src/client/sync.rs) 编排剪贴板上传、拉取、远端事件与历史同步；底层请求和存储适配留在 `client::api`、`client::remote`，数据落库和合并留在 `client::history`。
- [服务端启动](../../../syncclipboard/src/server/mod.rs)先校验证书并绑定端口，再初始化存储，因为初始化会清除上次遗留的临时文件。账号或保留策略显式配置无效时不能按缺省值启动。[孤立目录清理](../../../syncclipboard/src/server/history/retention.rs)只用快照跳过已知目录，删除前与上传、恢复共用历史写锁并再次查库，避免删掉已落盘但尚未提交的数据。
- [`server::api`](../../../syncclipboard/src/server/api.rs) 拥有路由与请求解析；[`server::history`](../../../syncclipboard/src/server/history.rs) 拥有当前内容、历史写入、传输校验、查询和保留策略；SQLite 映射留在 `server::db`。
- [`syncclipboard-gui.rs`](../../../syncclipboard/src/bin/syncclipboard-gui.rs) 只负责启动组装。`syncclipboard-gui/app` 组合设置、历史页面和桌面会话；页面各自持有编辑状态，桌面会话收发后台动作和状态，不另立同步流程。托盘菜单按同步运行状态只暴露启动或停止，运行时另提供彻底重启；[`DesktopController`](../../../syncclipboard/src/client/desktop.rs) 在彻底重启前先校验磁盘配置并准备新运行时，避免无效配置中断正在运行的会话。设置写入后发送 `ApplySaved`，由后台按最新运行状态重连或自动启动，不能覆盖用户主动停止的决定；明确保存空地址会停止旧连接。
- Windows GUI 构建通过 [`build.rs`](../../../syncclipboard/build.rs) 复用运行时的[图标绘制](../../../syncclipboard/src/client/desktop/icon.rs)，生成多尺寸 ICO 并只嵌入 GUI 的 EXE，避免资源管理器、主窗口和托盘的图标分开维护。
- Windows 的[本地剪贴板历史](../../../syncclipboard/src/bin/syncclipboard-gui/quick_history.rs)由托盘后台独立采集，使用单独的 SQLite 库和按需启动的 [Win32/GDI 面板进程](../../../syncclipboard/src/bin/syncclipboard-gui/quick_history/panel.rs)。快捷面板不初始化 GPUI，保留与托盘后台的进程隔离。热键占用不阻止采集，释放后由后台重新注册；唤出时后台在逐屏 DPI 上下文中读取并传递鼠标物理坐标，面板再按目标显示器的 DPI 和工作区定位，不改变回贴目标。面板只渲染可见行；行内缩略图和悬停原图预览分开解码，非交错 PNG 逐行采样，[悬停预览](../../../syncclipboard/src/bin/syncclipboard-gui/quick_history/position.rs)只使用当前工作区内面板外的空间，无法容纳时不显示，离开后不保留；托盘进程不缓存预览。本机复制与远端写入走同一剪贴板采集路径。托盘在 Windows 写入成功、释放剪贴板前按变化序号交接 JPEG/PNG 原始字节，采集线程仍先检查历史排除标记和序号；无对应原图时按系统剪贴板读取。图片按实际存储字节和像素数单独限额，超限报告到桌面日志。系统剪贴板适配仅为面板回贴附加排除标记，标记与内容在同一次写入中提交。领域边界见 [SyncClipboard 领域上下文](../../requirements/contexts/syncclipboard.md)。

## 依赖方向

`server` 与 `client` 依赖 `core`，互不依赖。发布桌面版时关闭默认 `server` feature，避免构建服务端。平台剪贴板代码由 `client::clipboard` 抽象隔离。

## Windows 桌面交付

- 在仓库根目录用 `cargo build -p syncclipboard --profile desktop --no-default-features --features gui --bin syncclipboard-gui --locked` 构建。交付只指向 `target/desktop/syncclipboard-gui.exe`，不创建额外的输出目录或交付调试符号、构建中间文件。
- 打包前如本仓的 Windows 桌面客户端仍在运行，可直接关闭其托盘后台和图形子进程，等待退出后在原路径重建。不要为绕开占用改发布路径，也不要因此清理客户端配置、历史数据或停止服务端。
- 桌面 release 构建成功后直接以 `--background` 启动新产物（`target/desktop/syncclipboard-gui.exe`）再报告完成，用户无需手动启动，也不弹出管理窗口；构建失败不启动。

## 服务端交付

[发布工作流](../../../.github/workflows/syncclipboard-server-image.yml) 使用项目 Dockerfile 构建并验证 Linux amd64 镜像，再发布到 GHCR。构建、发布与服务器切换分离：主机拉取预编译镜像，沿用自己的凭据和数据挂载，CI 不连接生产主机。部署入口见 [Docker 指南](../../../syncclipboard/README.md#docker)。

## 验证锚点

- 单元测试：哈希、文本阈值、文件/多文件组归档、EF 时间解析、DTO/时间序列化、标签/标题规则。
- `tests/server_api.rs`：真实 Axum 服务端上的认证、WebDAV、当前 profile、历史写入/查询/筛选/冲突/删除、错误码。
- `tests/signalr.rs`、`tests/signalr_client.rs`：SignalR 协商、握手、服务端推送与客户端订阅。
- `tests/https.rs`：自签名 HTTPS 下的 HTTP API 与 WSS。
- `tests/e2e_sync.rs`：两个客户端通过真实服务端同步短文本、长文本、图片、单文件、多文件组、单目录组、历史元数据与删除。
- `tests/common/`：集成测试共用服务端启动器。
- Windows 桌面版在仅有一个 EXE 的目录验证：纯后台启动不创建窗口进程；关闭和重开窗口时后台保持同一进程并继续同步；退出托盘时结束两个进程。`--smoke-test` 只验证数据目录与历史库初始化。

## 已知取舍

- 服务端兼容官方 EF Core 数据库，支持与官方服务端之间切换；客户端不读取官方客户端本地配置。
- 系统剪贴板适配见 [`client/clipboard.rs`](../../../syncclipboard/src/client/clipboard.rs)。Windows 和 Linux 支持文本、图片及文件列表；macOS 只支持文本与图片。Linux 使用 arboard 的 X11 或 Wayland Data Control 后端，并在客户端运行期间保留句柄，避免写入后立即失去剪贴板所有权。
- GUI 覆盖状态、配置、历史和一次性操作，包含系统托盘、开机启动和单实例。Windows 用同一个 EXE 运行常驻后台和按需窗口：后台独占托盘、同步引擎和单实例锁，不初始化 GPUI；[管理窗口](../../../syncclipboard/src/bin/syncclipboard-gui/app/mod.rs)使用 GPUI 与 gpui-component，通过匿名管道与后台通信，本地剪贴板历史面板可通过全局快捷键打开，窗口关闭后退出各自的图形进程。非 Windows 保持同进程桌面宿主，没有本地快捷面板。未实现自动更新和完整 i18n。
- 客户端实现官方 SyncClipboard、WebDAV、S3 三种远端；WebDAV/S3 仅同步当前 profile，不提供远端历史。
- 客户端可关闭自动历史同步；此开关不改变当前 profile 的兼容上传下载和本地数据管理。GUI 不进入历史页就不打开列表用的历史库。
- 不复刻官方桌面 UI 的视觉细节。
