# SyncClipboard 协议兼容说明

本项目的目标是与官方 SyncClipboard（`E:\otherGit\SyncClipboard`，C#/.NET）保持**同一套线上协议**：官方客户端可以连接本服务端，本项目客户端也可以连接官方服务端，双方可以互相还原文本、图片、文件和文件组。

协议来源以官方仓库的以下实现为准：

- `SyncClipboard.Server.Core/Controllers/SyncClipboardController.cs`
- `SyncClipboard.Server.Core/Controllers/HistoryController.cs`
- `SyncClipboard.Server.Core/Web.cs`
- `SyncClipboard.Shared/Profiles/*`
- `SyncClipboard.Shared/Utilities/Utility.cs`
- `SyncClipboard.Core/RemoteServer/Adapter/OfficialServer/OfficialAdapter.cs`
- `SyncClipboard.Core/Utilities/History/*`

## 1. 基础约定

- 传输：HTTP/1.1 或 HTTP/2；可启用 HTTPS（PEM 证书 + 私钥）。
- 认证：所有路由（包括 WebDAV、`/api/*` 和 SignalR）都使用 HTTP Basic。
  - 凭据按 UTF-8 解码，只在第一个冒号处分隔用户名和密码。用户名不能含冒号，密码可以；两者均不能全为空白。
  - 失败返回 `401`，并带 `WWW-Authenticate: Basic realm="SyncClipboard"`。
  - 服务端凭证优先级：命令行 > 环境变量 `SYNCCLIPBOARD_USERNAME` / `SYNCCLIPBOARD_PASSWORD` > `appsettings.json` 的 `AppSettings:UserName` / `Password` > `admin/admin`。
- JSON：
  - 字段名使用 camelCase；枚举值使用字符串（`"Text"`、`"Image"`、`"File"`、`"Group"`）。
  - 时间为 ISO 8601 `DateTimeOffset`，例如 `2026-12-09T23:40:00.1234567+08:00`，UTC 偏移写作 `+00:00`。
  - 固定响应头：`Content-Type: application/json; charset=utf-8`。
- 服务端数据目录（与官方一致）：

```text
<content-root>/server/SyncClipboard.json      当前 profile（磁盘使用 PascalCase，HTTP 使用 camelCase）
<content-root>/server/file/<DataName>         临时传输文件
<content-root>/server/data/history.db         SQLite 历史库
<content-root>/server/history/<Type>_<Hash>/  历史 profile 数据
```

SQLite 表结构与官方 EF Core 迁移保持一致（`HistoryRecords`，列 `From`、`TransferDataHash`、`Title` 等），可直接读取官方服务端生成的数据库。

## 2. 当前 profile 与 WebDAV 兼容端点

官方客户端把当前 profile 当作 WebDAV 存储使用。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/` | 返回 `text/plain` 的 `Server is running.` |
| `PROPFIND` | `/` | 连通性测试，返回 200 空响应 |
| `PROPFIND` / `MKCOL` | `/file` | 创建/确认传输文件目录，返回 200 空响应 |
| `DELETE` | `/file` | 递归删除传输文件目录，返回 200 空响应 |
| `PUT` | `/file/{fileName}` | 写入临时传输文件；文件名为 URL 编码后的单段名称，不允许 `/` 或 `\` |
| `GET` / `HEAD` | `/file/{fileName}` | 返回最近一次历史记录中同名传输文件；找不到返回 404 |
| `GET` | `/SyncClipboard.json` | 返回当前 profile；无文件或解析失败时返回空文本 profile |
| `PUT` | `/SyncClipboard.json` | 设置当前 profile（JSON body） |

空文本 profile：

```json
{
  "type": "Text",
  "hash": "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855",
  "text": "",
  "hasData": false,
  "dataName": null,
  "size": 0
}
```

`ProfileDto`：

```json
{
  "type": "Text | File | Image | Group",
  "hash": "64 位十六进制，大写规范化",
  "text": "文本前缀或文件名/文件列表",
  "hasData": true,
  "dataName": "传输文件名",
  "transferDataHash": "传输数据 SHA-256，大写",
  "size": 123,
  "syncedAt": "2026-12-09T23:40:00+08:00"
}
```

- `dataName` 始终输出（无值时为 `null`）；`transferDataHash`、`size`、`syncedAt` 为 null 时省略。
- 服务端磁盘上的 `SyncClipboard.json` 使用官方 `JsonSerializer` 默认格式，即 PascalCase（`Type`、`Hash`、`DataName`…）；HTTP 的 GET/PUT 使用 camelCase。两种格式不能在同一个通道混用。
- `PUT /SyncClipboard.json` 的规则：
  1. 规范化 `transferDataHash`；`hasData=false` 时不得设置。
  2. 若 `hash` 命中未删除的历史记录，更新 `lastAccessed`/`lastModified`、`version += 1`，直接切换当前 profile 并广播，不要求重新上传数据。
  3. 否则创建 profile：
     - `hasData=false`：校验内联数据与 hash；文件/图片/多文件组没有数据传输时拒绝。
     - `hasData=true`：要求 `dataName`；读取 `/file/<dataName>` 对应文件，校验声明的 `transferDataHash`，按 profile 语义校验后移入 `server/history/<Type>_<Hash>/`，写入历史。
  4. 保存 `SyncClipboard.json`，写入 `syncedAt` 并广播 `RemoteProfileChanged`。
- 错误语义：缺少数据文件 `404`；hash 不匹配或内联数据不匹配 `400`；非法 `transferDataHash` `400`。

## 3. 历史同步 API

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `POST` | `/api/history/query` | 查询历史；接受 `multipart/form-data` 或 `application/x-www-form-urlencoded` |
| `POST` | `/api/history` | 创建/更新历史，`multipart/form-data` 流式上传 |
| `GET` | `/api/history/{profileId}` | `profileId = "{Type}-{Hash}"`，返回 `HistoryRecordDto` |
| `GET` | `/api/history/{profileId}/data` | 下载历史传输数据，响应头带 `X-SyncClipboard-Transfer-Data-Hash` |
| `PATCH` | `/api/history/{type}/{hash}` | 更新标签、标题、星标、置顶、删除状态和访问时间 |
| `GET` | `/api/history/statistics` | 历史统计 |
| `DELETE` | `/api/history/clear` | 清空全部历史与数据，返回 `{"deleted": n}` |
| `GET` | `/api/version` | 服务端版本字符串（`text/plain`，例如 `3.3.5`） |
| `GET` | `/api/time` | 服务端本地时间（DateTimeOffset） |
| `GET` | `/api/capabilities` | `{"historySync":true,"historyTags":true,"historyTitle":true}` |

### 3.1 历史记录 JSON

```json
{
  "tags": ["important", "工作"],
  "title": "示例",
  "hash": "ABC...",
  "text": "hello",
  "type": "Text",
  "createTime": "2026-12-09T23:40:00+08:00",
  "lastModified": "2026-12-09T23:40:00+08:00",
  "lastAccessed": "2026-12-09T23:40:00+08:00",
  "starred": false,
  "pinned": false,
  "size": 5,
  "hasData": false,
  "version": 0,
  "isDeleted": false
}
```

- `tags` 为 null 表示从未提供，`[]` 表示显式清空；没有标签时字段省略。
- `title` 没有时省略；修改时 `null` 表示保持不变，`""` 表示清空。
- `hasData` 由记录是否存在传输文件或历史文件派生。
- 历史查询保留软删除记录（tombstone），客户端据此传播删除。

### 3.2 查询表单字段

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `Page` | int | 从 1 开始，固定每页 50 条 |
| `Before` | DateTimeOffset | 创建时间或最后访问时间 `< before` |
| `After` | DateTimeOffset | 创建时间或最后访问时间 `>= after`；`after >= before` 返回 400 |
| `ModifiedAfter` | DateTimeOffset | `lastModified >= value` |
| `Types` | flags | `All`、`FileAndGroup`、`Text, File` 或数值 |
| `SearchText` | string | 仅 ASCII 大小写折叠的包含匹配 |
| `SearchTitles` | bool | 同时搜索标题 |
| `Starred` | bool? | 空字符串表示不过滤 |
| `SortByLastAccessed` | bool | 默认按创建时间倒序 |
| `OnlyUntagged` | bool | 仅无标签记录，不能与非空 `Tags` 同时使用 |
| `Tags` | JSON 字符串数组 | 命中任一标签 |

### 3.3 创建/更新历史（`POST /api/history`）

`multipart/form-data` 字段：

```text
hash, type, createTime, lastModified, lastAccessed, starred, pinned,
version, isDeleted, text, size, hasData, title?, tags?, data?
```

- `type` 必须是 `Text`、`File`、`Image`、`Group`，不区分大小写。
- `hash` 必填。
- `tags` 是 JSON 数组；非法 JSON 返回 400。
- 非 `multipart/form-data` 请求返回 `415`。
- `data` 必须是最后一个部分；内容是原始文件字节。
- 可选请求头 `X-SyncClipboard-Transfer-Data-Hash: <SHA-256>`；没有 `data` 时带该头返回 400。
- 数据先写入工作目录，校验后持久化；失败返回 `422`：

```json
{
  "type": null,
  "title": "History transfer data is invalid",
  "status": 422,
  "detail": "...",
  "code": "history_data_invalid"
}
```

- 已存在记录：仅在“恢复删除”时要求数据传输；否则按版本/时间规则更新元数据，行为与官方一致。
- 版本规则（`ShouldUpdate`）：两次 `lastModified` 相差不超过 5 分钟时比较 `version`，超过 5 分钟时比较时间。

### 3.4 更新历史（`PATCH`）

请求/响应字段：

```json
{
  "tags": ["a"],
  "title": "标题",
  "starred": true,
  "pinned": false,
  "isDelete": false,
  "version": 2,
  "lastModified": "2026-12-09T23:40:00+08:00",
  "lastAccessed": "2026-12-09T23:40:00+08:00"
}
```

- 成功 `200` 返回服务端 `HistoryRecordUpdateDto`。
- 版本落后 `409`，body 是服务端当前状态。
- 记录不存在 `404`。
- 已删除且存在传输数据时，`isDelete=false` 的恢复请求返回 `404`（官方行为）。
- 删除为软删除，并立即删除历史数据目录。
- 自动清理：删除超过 30 天的记录物理删除；按配置保护星标、置顶、带标签和带标题的记录。

## 4. Profile 与哈希

所有对外 hash 使用 64 位**大写**十六进制 SHA-256；比较时大小写不敏感。

### Text

- `hash = SHA256(UTF-8 全文)`。
- `size = UTF-16 码元数量`。
- 全文 `size > 10240` 时：
  - `text` 是前 10240 个 UTF-16 码元；
  - `hasData=true`，传输文件为 UTF-8、无 BOM 的全文；
  - `transferDataHash = hash`。
- 否则 `text` 为全文，`hasData=false`。

### File / Image

- 传输数据：文件原始字节。
- `transferDataHash = SHA256(文件字节)`。
- `hash = SHA256("{文件名}|{transferDataHash 大写}")`。
- `text` / `dataName` = 文件名；`size` = 文件字节数。
- Image 与 File 共用算法；`ProfileDto.Type=File` 且文件名是 `.jpg/.jpeg/.gif/.bmp/.png` 时，官方会按 Image 处理。
- 从剪贴板读取的图片统一编码为 PNG；文件名 `Image_<contentHash 前 32 位>.png`。

### Group（多文件）

- 输入为多个文件或目录；根目录为第一个输入路径的父目录。
- 每个目录条目 `entryName` 以 `/` 结尾；文件条目为 `entryName|length|contentSHA256`。
- 哈希输入按 `entryName` 的 UTF-8 字节升序排序，拼接：

```text
D|{entryName}\0
F|{entryName}|{length}|{SHA256 大写}\0
```

- 对拼接结果计算 SHA-256，输出大写。
- `text` 为顶层条目名称（目录使用目录名）按 `\n` 拼接；`size` 为所有文件字节数之和。
- 传输数据是 ZIP（DEFLATE），条目名使用 `/`；顶层条目决定接收端还原出的文件/目录。
- 接收端解压后重新计算条目哈希并与 profile hash 比对；路径包含 `.`、`..`、绝对路径或盘符时拒绝。

## 5. SignalR

- Hub 路径：`/SyncClipboardHub`。
- 协商：`POST /SyncClipboardHub/negotiate?negotiateVersion=1`，返回：

```json
{
  "negotiateVersion": 1,
  "connectionId": "...",
  "connectionToken": "...",
  "availableTransports": [
    { "transport": "WebSockets", "transferFormats": ["Text", "Binary"] }
  ]
}
```

- WebSocket：`ws(s)://<server>/SyncClipboardHub?id=<connectionToken>`，握手头带 Basic。
- 协议：SignalR JSON over WebSocket，消息以 `\x1e` 分隔。
- 握手请求：`{"protocol":"json","version":1}\x1e`；成功响应 `{}\x1e`。
- 服务端推送：

```json
{"type":1,"target":"RemoteProfileChanged","arguments":[ProfileDto]}
{"type":1,"target":"RemoteHistoryChanged","arguments":[HistoryRecordDto]}
```

- 心跳 `{"type":6}\x1e`，客户端断开前可发送 `{"type":7}\x1e`。
- 客户端断线后按 1s～30s 退避重连；轮询仍是可靠回退。

## 6. 远端适配器

客户端支持三种远端：

| 类型 | 当前 profile | 传输文件 | 历史 | 实时通知 |
| --- | --- | --- | --- | --- |
| `official` | `/SyncClipboard.json` | `/file/{name}` + 历史接口 | 支持 | SignalR |
| `webdav` | `SyncClipboard.json` | `file/{name}` | 仅本地 | 轮询 |
| `s3` | `<prefix>/SyncClipboard.json` | `<prefix>/file/{name}` | 仅本地 | 轮询 |

- WebDAV 使用 `PROPFIND`、`MKCOL`、`GET`、`PUT`、`DELETE`，Basic 认证，文件名按 URI 编码。
- S3 使用 AWS Signature V4；`ServiceURL`、`BucketName`、`Region`、`ObjectPrefix`、`ForcePathStyle`、`AccessKeyId`、`SecretAccessKey`。对象键规则与官方 S3 适配器一致：`<prefix>/SyncClipboard.json`、`<prefix>/file/<name>`。
- WebDAV/S3 模式每次推送可清理远端 `file/` 目录（`DeletePreviousFilesOnPush`），不调用官方历史接口。

## 7. 客户端兼容性

- 客户端连接官方服务端时：
  - 先 `PROPFIND /` 测试，再 `MKCOL /file` 初始化；
  - 通过 `/api/capabilities` 判断历史能力，404 时回退读取 `/api/version`（要求 ≥ 3.1.1）；
  - 历史上传使用 multipart + `X-SyncClipboard-Transfer-Data-Hash`；
  - 历史下载校验响应头 hash；
  - 当前 profile 通过 `PUT /SyncClipboard.json` 设置。
- 客户端本地数据目录默认为 `%APPDATA%\SyncClipboard\rust`（可用 `--data-dir` 或 `SYNCCLIPBOARD_DATA_DIR` 覆盖），与官方 .NET 客户端配置互不覆盖。
- CLI 与桌面 GUI 共用同一个同步引擎、协议客户端和本地历史库。
- 服务端不读取官方客户端本地目录，只使用协议和 `server/` 数据目录。

## 8. 明确的行为差异

以下差异不改变线上协议，但会影响边界行为：

- 文本阈值截断落在 UTF-8 字符边界；官方按 UTF-16 码元切片，极端代理对可能被截断为半个字符。
- 客户端收到“空文本且无数据”的初始 profile 时不覆盖本地剪贴板。
- 当前服务端只实现一种监听端点：`appsettings.json` 同时配置 http/https 时优先 HTTPS。
- 客户端本地历史与官方桌面客户端不共用数据库；服务端历史库与官方 EF Core 数据库兼容。
