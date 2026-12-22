# SyncClipboard 领域上下文

## 语言

- **Profile**：一次可同步的剪贴板内容，类型为 `Text`、`Image`、`File` 或 `Group`，Identity 为 `profileId = "{Type}-{Hash}"`。
- **Profile Hash**：内容的 SHA-256 大写十六进制标识。文本取 UTF-8 全文；文件与图片取 `{文件名}|{内容SHA-256大写}` 的 SHA-256；多文件组取排序后的条目描述串拼接哈希。
- **Transfer Data**：大文本、图片、单文件和多文件组在服务端与历史中的二进制载荷；文本超过 10240 个 UTF-16 码元时改为附加文件。
- **History Record**：同步历史中的条目，带版本、时间戳、标签、标题、星标、置顶和删除标记，版本冲突按时间窗口规则解决。
- **本地剪贴板历史**：Windows 桌面快捷面板使用的本机记录，独立于同步历史。后台启动时读取当前系统剪贴板，随后监听其变化；手机等远端写入的内容与本机复制一样收录，来源不改变采集规则。同步开关不控制采集；面板回贴不重复采集，也不会上传。列表按最近使用排列：记录复制以及成功发送回贴会使该条目排到第一位，单独选中不改变顺序。用户正常复制仍遵循现有同步设置。
- **Capabilities**：服务端通过 `/api/capabilities` 声明 `historySync`、`historyTags`、`historyTitle`；旧服务端返回 404 时按 `/api/version` 回退。

## 稳定规则

- [本地图片压缩](../../../syncclipboard/src/bin/syncclipboard-gui/quick_history/compression.rs)仅在显式启用后处理快捷面板内嵌图片，绝不改动路径指向的文件或同步历史。复制和成功回贴更新使用时间，浏览不算使用；旧库仅有排序序号，升级时从当前时间起算。满 24 小时且空闲时才可压缩，分辨率不变，节省至少 10% 才替换，已处理副本不重复压缩。关闭开关不恢复画质。

- 对外协议以官方 SyncClipboard 实现为准：HTTP 路径、JSON 字段名与大小写、Basic 认证、WebDAV 方法、`X-SyncClipboard-Transfer-Data-Hash` 头、SignalR `/SyncClipboardHub` 的 JSON 消息必须一致。
- 所有 SHA-256 对外规范化时使用 64 位大写十六进制；比较大小写不敏感。
- 历史更新使用 `version` 与 `lastModified` 共同判定：两者时间差在 5 分钟内时以版本号为准，否则以较新的修改时间为准。
- 删除历史条目是软删除；软删除超过 30 天的记录才物理清理。自动清理保护星标、置顶以及按配置保护带标签或标题的记录。
- 服务端传输数据必须按 profile 重新校验哈希后才能进入历史；校验失败返回 422 `history_data_invalid`，不得保留无效文件。
- 当前 profile 缓存只在设置 profile 或传输文件目录变更时失效；读取 `SyncClipboard.json` 缓存与官方行为一致。
- `SyncClipboard.json` 磁盘格式使用官方默认序列化的 PascalCase，HTTP JSON 使用 camelCase；服务端必须能读回官方文件并写出官方可读文件。
- 客户端把收到且未删除的 profile 视为当前剪贴板内容；本地元数据修改先落本地并标记待推送，由运行中的引擎或显式同步推送。
- 客户端连接远端，不提供服务端；CLI、GUI 共用同一同步引擎。

## 不变条件

- 服务端不能因为重启、缓存或清理改变 `SyncClipboard.json` 的协议结构。
- 文本、文件、图片和多文件组在不同客户端之间必须能通过传输数据还原为相同内容与相同 profile hash。
- 认证失败统一返回 401 并携带 `WWW-Authenticate: Basic realm="SyncClipboard"`。
- 服务端 SQLite 表结构与官方 EF Core 迁移兼容，双向切换服务端不得要求导出/导入历史。
- 同一份线上协议只能有一处实现来源：客户端与服务端都复用 `core` 的模型、哈希和 profile 代码。
