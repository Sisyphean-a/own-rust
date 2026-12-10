# syncclipboard

SyncClipboard 的 Rust 重写，作为 `own-rust` 单仓库中的一个独立项目。目标是保持与官方 SyncClipboard 完全一致的线上协议和内容模型，并提供一个可直接运行的独立服务端与剪贴板同步客户端。

- 协议兼容说明：[docs/protocol.md](docs/protocol.md)
- 官方实现参考：`E:\otherGit\SyncClipboard`（仅作为协议事实来源，构建与运行不依赖该目录）

## 能力

- **服务端**：HTTP / WebDAV 兼容端点、Basic 认证、当前 profile、历史记录 CRUD、传输数据上传下载、历史查询/统计/清理、SignalR 实时通知。
- **内容类型**：文本（含大文本附加文件）、图片、单文件、多文件组（ZIP）。
- **历史同步**：版本 + 时间冲突规则、标签、标题、星标、置顶、软删除、自动清理；服务端 SQLite 表结构、迁移历史和 `SyncClipboard.json` 磁盘格式与官方兼容，官方服务端与 Rust 服务端可共用同一数据目录。
- **客户端**：剪贴板文本/图片读写（Windows、Linux、macOS），文件列表读写（Windows、Linux）；另支持 SignalR 订阅、轮询回退、本地历史库、历史元数据双向同步、一次性 push/pull/sync、后台 `run`。
- **远端适配器**：官方 SyncClipboard 服务端（历史 + SignalR）、WebDAV 存储、S3 存储（AWS Signature V4 / MinIO 等 S3 兼容服务）。
- **桌面 GUI**：中文深色界面，首页显示连接状态、手动同步和最近传输；设置、历史和运行日志单独查看。与 CLI 共用同一同步引擎，可选编译。
- **内置服务端**：客户端可直接启用内置服务端，供局域网内其他 SyncClipboard 客户端连接。
- **HTTPS**：服务端与内置服务端支持 PEM 证书/私钥；客户端支持忽略自签名证书（HTTP 与 SignalR 一致）。
- **部署**：提供 Dockerfile 与 docker-compose。

当前已包含系统托盘、开机启动、单实例和桌面通知；自动更新、全局快捷键/粘贴模拟和完整多语言界面尚未实现。

Windows 上，`syncclipboard-agent.exe` 负责托盘和同步，关闭窗口只退出 GUI。点击托盘图标或选择「显示窗口」可重新打开；选择「退出程序」才会停止后台同步。运行时请将 `syncclipboard-gui.exe` 与 `syncclipboard-agent.exe` 放在同一目录。

## 构建

```bash
cd syncclipboard
cargo build --release --bins
# 可选：Windows 桌面版，生成 GUI 和托盘后台
cargo build --release --features gui --bin syncclipboard-gui --bin syncclipboard-agent
# Linux / macOS 仅需要 --bin syncclipboard-gui
```

产物：

- `syncclipboard-server`：独立服务端。
- `syncclipboard`：命令行客户端 / 后台同步进程。
- `syncclipboard-gui`：桌面 GUI（启用 `gui` feature 时）。
- `syncclipboard-agent`：Windows 托盘后台；可单独用 `--features desktop-agent --bin syncclipboard-agent` 构建，不引入图形库。

## 服务端

```bash
syncclipboard-server \
  --content-root ./runtime/server-root \
  --port 5033 \
  --username admin \
  --password admin
```

数据目录：

```text
<content-root>/server/SyncClipboard.json
<content-root>/server/file/
<content-root>/server/data/history.db
<content-root>/server/history/<Type>_<Hash>/
```

配置优先级：命令行 > 环境变量 `SYNCCLIPBOARD_USERNAME` / `SYNCCLIPBOARD_PASSWORD` > `appsettings.json` > 默认值。`appsettings.json` 支持官方模板中的注释、`Kestrel:Endpoints` 与 `AppSettings`，HTTPS 端点与证书路径会相对内容根目录解析。示例见 [appsettings.example.json](appsettings.example.json)。

HTTPS：

```bash
syncclipboard-server \
  --content-root ./runtime/server-root \
  --port 5443 --https \
  --cert ./cert.pem --key ./key.pem
```

## 客户端

默认数据目录为 `%APPDATA%\SyncClipboard\rust`；可用 `--data-dir <DIR>` 或 `SYNCCLIPBOARD_DATA_DIR` 覆盖。

```bash
# 配置远端服务端
syncclipboard config set server-address http://127.0.0.1:5033
syncclipboard config set username admin
syncclipboard config set password admin

# 连通性、版本与历史统计
syncclipboard status

# 前台同步（剪贴板监听 + SignalR + 轮询）
syncclipboard run

# 桌面 GUI（可选编译）
syncclipboard-gui

# 一次性操作
syncclipboard push
syncclipboard pull
syncclipboard sync
```

### 配置命令

```bash
syncclipboard config show
syncclipboard config path
syncclipboard config set <KEY> <VALUE>
```

`KEY`：

| Key | 说明 |
| --- | --- |
| `server-type` | `official` / `webdav` / `s3` |
| `server-address` | 远端服务端地址（S3 为 ServiceURL）；缺少 scheme 时补 `http://` |
| `username` / `password` | Basic 凭证 |
| `interval-seconds` | 轮询间隔 |
| `sync-switch` / `push-switch` / `pull-switch` | `on` / `off` |
| `history-sync` | `on` / `off`，控制自动同步历史记录；默认 `on` |
| `ignore-certificate` | 忽略 HTTPS 证书错误 |
| `use-proxy` | `on` 使用系统代理（回环地址自动直连） |
| `start-at-login` | `on` 设置当前用户开机启动 |
| `max-file-mb` | 单个 profile 大小上限（MB） |
| `builtin-switch` / `builtin-port` | 内置服务端开关与端口 |
| `builtin-username` / `builtin-password` | 内置服务端凭证 |
| `builtin-https` | 内置服务端 HTTPS 开关 |
| `builtin-certificate-path` / `builtin-certificate-key-path` | 内置服务端证书 |
| `s3-bucket` / `s3-region` / `s3-prefix` / `s3-path-style` | S3 适配器配置；AccessKey/Secret 使用 `username`/`password` |

启用内置服务端：

```bash
syncclipboard config set builtin-switch on
syncclipboard run
```

只运行内置服务端（不配置远端）时，`run` 会持续提供局域网服务，直到 Ctrl+C。

Linux 上，文件同步使用 X11 或支持剪贴板 Data Control 的 Wayland 会话。文件管理器复制单个或多个文件后，接收端可在目标目录手动粘贴。建议保持 GUI 或 `syncclipboard run` 运行；一次性 `pull` / `sync` 退出后，剪贴板能否保留取决于桌面环境。

### 历史命令

```bash
syncclipboard history list [--page 1] [--search 文本] [--types All] \
  [--starred] [--untagged] [--tag 标签] [--by-last-accessed] [--json]
syncclipboard history show Text-<HASH>
syncclipboard history star Text-<HASH>
syncclipboard history pin Text-<HASH>
syncclipboard history tag Text-<HASH> important 工作
syncclipboard history title Text-<HASH> "标题"
syncclipboard history delete Text-<HASH>
syncclipboard history sync
```

本地修改先写入本地库并标记为待推送。只需要同步当前剪贴板时，在 GUI 的「设置 → 同步偏好」关闭「自动同步历史记录」，或运行 `syncclipboard config set history-sync off`，再重启同步。这样不会批量拉取历史或自动推送历史修改，不影响文本、图片和文件的当前剪贴板同步。当前内容仍可能生成兼容传输所需的记录，已有历史不会删除；如需手动同步历史，仍可运行 `syncclipboard history sync`。

## 数据目录

```text
<client-root>/config.json                 客户端配置
<client-root>/data/history.db             本地历史库
<client-root>/data/history/<Type>_<Hash>/ 本地 profile 数据
<client-root>/temp/                       临时文件
<client-root>/server/                     内置服务端数据（与官方布局一致）
```

客户端配置与官方 .NET 客户端互不覆盖；服务端历史库与官方服务端兼容。

## Docker

```bash
cd syncclipboard
docker compose up -d --build
```

容器内容根目录为 `/app/data`（历史库位于 `/app/data/server`），默认账号 `admin/admin`，端口 `5033`。

## 测试

```bash
cargo test
cargo clippy --all-targets
```

测试范围：

- 单元测试：哈希、文本阈值、文件/多文件组归档、时间格式、标签/标题校验、数据库读写。
- 契约测试：真实 HTTP 服务端的认证、WebDAV、profile、历史、分页、筛选、错误码、SQLite 兼容。
- SignalR 测试：服务端协商/WebSocket/推送，以及客户端订阅。
- HTTPS 测试：自签名证书下的 HTTP API 与 WSS。
- 端到端测试：两个客户端通过真实服务端同步文本、长文本、图片、单文件、多文件组和历史元数据/删除。
- 互操作验证：Rust 客户端对官方 Docker 服务端完成文本/长文本/图片/文件/多文件组/历史/SignalR 全流程；Rust 服务端与官方服务端共用数据目录时互相读取当前 profile、历史记录和传输文件。
- 存储适配器：WebDAV 与 S3（本地模拟）端到端测试。
- 官方服务端互操作（可选，需要 Docker）：

```bash
docker run -d --name sc-official -p 15050:5033 \
  -e SYNCCLIPBOARD_USERNAME=u -e SYNCCLIPBOARD_PASSWORD=p \
  -v "$PWD/.tmp/official-server:/app/data" jericx/syncclipboard-server:latest
SYNC_OFFICIAL_URL=http://127.0.0.1:15050 SYNC_OFFICIAL_USER=u SYNC_OFFICIAL_PASSWORD=p \
  cargo test --test interop_official -- --ignored
```

真实 Windows 剪贴板依赖交互式桌面会话，CI/沙箱环境无法访问时只能验证编解码与数据路径；正常桌面运行时使用系统剪贴板 API。

## 目录

```text
src/core/     协议模型、哈希、profile 数据语义、过滤规则
src/server/   HTTP/WebDAV API、认证、SQLite 历史、SignalR、清理任务
src/client/   官方 API 客户端、SignalR 客户端、剪贴板、本地历史、同步引擎
src/bin/      syncclipboard / syncclipboard-server / syncclipboard-gui
tests/        协议、SignalR、HTTPS、端到端测试
docs/         协议文档
```
