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
- **HTTPS**：独立服务端支持 PEM 证书/私钥；客户端支持忽略自签名证书（HTTP 与 SignalR 一致）。
- **部署**：提供 Dockerfile 与 docker-compose。

当前已包含系统托盘、开机启动、单实例和桌面通知；自动更新和完整多语言界面尚未实现。

Windows 桌面版只需一个 `syncclipboard-gui.exe`。双击打开管理窗口；加 `--background` 时只启动常驻后台。窗口打开时由同一个 EXE 启动独立进程；关闭管理窗口不停止后台。可从托盘重新打开窗口，选择「退出程序」才会停止后台。

**桌面端「历史」页**：按内容、文件名或备注搜索，点缩略图或「详情」预览，点「整理」可添加备注、标签或收藏。列表按最近使用时间排序。「复制」将原内容写入系统剪贴板，开启自动上传时可能同步到其他设备。显示「无原件」表示本机仅有记录，不能用摘要代替原文或文件。

**本地剪贴板历史（Windows）**：后台启动时读取当前 Windows 剪贴板，运行期间记录其中的文本、图片和文件，包括从手机等其他设备同步过来的内容。按 **Ctrl + 反引号** 在鼠标旁打开面板；它会留在鼠标所在显示器的可用区域内。打开后移动鼠标不会拖动面板。在底部搜索，悬停查看详情；图片从原图生成预览，过大时缩到当前屏幕能放下。按 ↑ / ↓ 选择，按 Enter 或双击回贴到原窗口，Esc 关闭。成功发送粘贴后，该条目会移到历史第一位。如果快捷键被 Ditto 等应用占用，退出占用它的应用后，本客户端会自动重新注册，无需重启。

本地面板关闭同步后仍可用，回贴不会上传。它最多保留 100 条，内容合计不超过 256 MiB，超出时从最久未使用的记录开始清理。单张图片最多 64 MiB、50,331,648 像素，其他单条内容最多 16 MiB；超限不会收录，原因可在「日志」查看。托盘同步拉取的 JPEG、PNG 优先保存原图（可能包含拍摄信息），仅有像素时存为 PNG。数据未加密，存放在桌面数据目录的 `data/local-clipboard.db`。程序遵守 Windows 的历史排除标记，但没有标记的敏感复制也可能被记录。文件条目只存路径，原文件需要仍存在。

**节省空间（默认关闭）**：在「设置 → 同步偏好 → 本地快捷剪贴板」勾选「自动压缩 24 小时未使用的图片」，点「保存并应用」。电脑空闲时，后台逐张处理距复制或成功回贴已满 24 小时的图片。老记录从升级后首次打开本地库起计时。JPEG 使用高质量有损 WebP，PNG 使用无损 WebP，保留分辨率，节省不足 10% 则不替换。仅替换快捷面板内的图片副本，不改原文件或同步历史。压缩可能移除拍摄信息，关掉开关不会恢复已压缩的副本。重新进入「同步偏好」可查看现存图片节省的内容大小，不等于数据库文件立即缩小的字节数。

从双 EXE 版本升级时，先从旧托盘退出应用，再替换 `syncclipboard-gui.exe`，旧的 `syncclipboard-agent.exe` 不再需要。如果之前启用了开机启动，在新版的「设置」重新保存一次配置，更新启动路径。

在「设置 → 远端连接」填写地址与凭证后，可先点「测试连接」。测试使用当前表单内容，不保存配置、不启动同步；确认通过后点「保存并应用」。开启「自动同步剪贴板」时，首次配置会自动连接；正在运行的同步会按新配置重连。手动停止后，保存不会重新启动同步。清空远端地址并保存会停止同步。

## 构建

```bash
cd syncclipboard
cargo build --release --bins
# 桌面版，按体积优化且不构建服务端
cargo build --profile desktop --no-default-features --features gui --bin syncclipboard-gui
```

产物位于工作区的 `target/`：

- `release/syncclipboard-server`：独立服务端。
- `release/syncclipboard`：命令行客户端 / 后台同步进程。
- `desktop/syncclipboard-gui`：桌面版（Windows 为 `syncclipboard-gui.exe`）。

## 服务端

```bash
syncclipboard-server \
  --content-root ./runtime/server-root \
  --bind 127.0.0.1 --port 5033 \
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

上面的示例仅供本机开发。省略 `--bind` 且未指定 Kestrel 端点时监听 `0.0.0.0`，缺省账号和密码均为 `admin`。对外提供服务前请设置独立密码，使用 HTTPS，或仅允许可信的 HTTPS 反向代理访问 HTTP 端口。启动警告不会阻止监听。

显式设置的用户名和密码不能全为空白，用户名不能含冒号。历史保留设置 `MaxSavedHistoryCount` 和 `HistoryRetentionMinutes` 使用 0 到 4294967295 的整数（0 关闭对应限制），`ProtectTaggedRecords` 和 `ProtectTitledRecords` 使用 JSON 布尔值。无效配置会阻止启动，不会按默认保留策略执行清理。

HTTPS（先通过环境变量或配置文件设置密码）：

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

配置有误时先用 `config path` 定位文件，即使 JSON 已损坏也能查看路径。JSON 可解析时，`config show` 隐藏密码，`config set` 在修改后校验整份配置，校验失败不写盘。只有设置 `start-at-login` 才会更新系统启动项。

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
| `max-file-mb` | 单个 profile 大小上限（正整数 MB） |
| `s3-bucket` / `s3-region` / `s3-prefix` / `s3-path-style` | S3 适配器配置；AccessKey/Secret 使用 `username`/`password` |

客户端需要已配置的远端，不再提供内置服务端；如需在本机提供服务，请使用独立的 [`syncclipboard-server`](#服务端)。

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

本地修改先写入本地库并标记为待推送。只需要同步当前剪贴板时，在 GUI 的「设置 → 同步偏好」关闭「自动同步历史记录」并点「保存并应用」；也可以运行 `syncclipboard config set history-sync off` 后重启同步。这样不会批量拉取历史或自动推送历史修改，不影响文本、图片和文件的当前剪贴板同步。当前内容仍可能生成兼容传输所需的记录，已有历史不会删除；如需手动同步历史，仍可运行 `syncclipboard history sync`。

## 数据目录

```text
<client-root>/config.json                 客户端配置
<client-root>/data/history.db             本地历史库
<client-root>/data/history/<Type>_<Hash>/ 本地 profile 数据
<client-root>/temp/                       临时文件
```

客户端配置与官方 .NET 客户端互不覆盖；服务端历史库与官方服务端兼容。

## Docker

### 生产部署：从 GHCR 拉取

[发布工作流](../.github/workflows/syncclipboard-server-image.yml) 在 `master` 的服务端镜像相关文件变更后运行，也可在 Actions 页选择 `master` 手动运行。GitHub 构建并验证 `linux/amd64` 镜像，成功后发布到 `ghcr.io/sisyphean-a/syncclipboard-server`，不自动部署服务器。

- `latest`：最近一次发布成功的镜像。`sha-<完整 Git commit SHA>`：按源码版本选用镜像。要求镜像内容始终不变时，使用 `ghcr.io/sisyphean-a/syncclipboard-server@sha256:<digest>`。
- 第一次发布后，在 GitHub 的包设置中确认可见性。公开包可匿名拉取；保留私有时，服务器用有包读取权限的 GitHub 账户及带 `read:packages` 的 classic PAT，通过 `docker login ghcr.io --password-stdin` 登录。工作流发布使用仓库的 `GITHUB_TOKEN`，不需要另存发布令牌。

**已使用固定 GHCR 镜像的 Linux 主机**可以用 [更新脚本](scripts/update-server.py)。适用条件为服务和容器均名为 `syncclipboard-server`，使用 `docker-compose.yml` 与 `docker-compose.override.yml`，后者有独立的 `image: ...:sha-...` 或 `image: ...@sha256:...` 行。需要本机 `127.0.0.1` 映射容器端口 `5033`、绑定挂载 `/app/data`、通过环境变量配置账号密码，且当前服务支持文件同步接口。

以 root 在 Linux 仓库根目录安装一次。主机需要 Python 3.6+、GNU tar 和 Docker Compose v2。

```bash
install -m 0755 syncclipboard/scripts/update-server.py /usr/local/sbin/update-syncclipboard
```

之后在任意目录执行以下命令即可更新。加 `--check` 只拉取并对比版本。

```bash
update-syncclipboard
```

脚本使用 GHCR 最近成功发布的 `latest`。镜像相同时不重启。有更新时只停止该服务，在数据目录旁创建 `syncclipboard-backup-*`，备份并校验数据，保存原 override，再按镜像摘要切换。脚本检查本机文件同步和文本库接口，失败时尝试恢复原配置和镜像，不自动覆盖数据。备份含私有数据，按需保管和清理。若遇到不兼容的数据迁移，停服后再从备份的 `data.tar` 恢复到空数据目录。

**其他已有 Compose 部署**：不要另起一套容器。在现有 `syncclipboard-server` 服务或 override 中，只把 `image` 改为上面的 GHCR 镜像；移除已有的 `pull_policy: never`；保留端口、凭据、Docker 网络及 `/app/data` 的宿主机挂载。然后在原 Compose 目录执行：

```bash
docker compose pull syncclipboard-server &&
  docker compose up -d --no-deps --no-build syncclipboard-server
```

**新部署**：将 [`docker-compose.ghcr.yml`](docker-compose.ghcr.yml) 复制到服务器，手动创建数据目录，并在 Compose 文件旁创建仅部署用户可读（`0600`）的 `syncclipboard.env`。填写实际账号和密码（当前服务端的 Basic 认证不支持凭据包含冒号 `:`），不提交此文件：

```dotenv
SYNCCLIPBOARD_USERNAME='替换为实际账号'
SYNCCLIPBOARD_PASSWORD='替换为实际密码'
SYNCCLIPBOARD_DATA_DIR=/opt/syncclipboard-server
# SYNCCLIPBOARD_PORT=5033
# SYNCCLIPBOARD_IMAGE=ghcr.io/sisyphean-a/syncclipboard-server:latest
```

```bash
docker compose --env-file syncclipboard.env -f docker-compose.ghcr.yml pull &&
  docker compose --env-file syncclipboard.env -f docker-compose.ghcr.yml up -d --no-build
```

更新前记录已运行镜像的 tag 或 digest，并备份 `/app/data` 对应的宿主机目录（历史库在其中的 `server/` 下）。回滚时把镜像引用改回之前的版本，再执行相同的 `pull` 和 `up`；如果版本涉及不兼容的数据变更，先停服务并恢复对应备份。

### 本地开发：从源码构建

```bash
cd syncclipboard
docker compose up -d --build
```

本地开发配置仅向宿主机的 `127.0.0.1:5033` 发布端口，示例账号为 `admin/admin`。跨设备使用请按上面的部署步骤配置账号和网络。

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
