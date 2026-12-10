# 架构索引

本文件是单仓库范围地图和代码入口。包是实现边界；领域术语由 `requirements/` 下的上下文唯一拥有。

## 工作区

| 范围 | 目录 | 入口 |
| --- | --- | --- |
| `workspace` | 仓库根 | `Cargo.toml`、`README.md` |
| `package:syncclipboard` | `syncclipboard/` | [syncclipboard.md](packages/syncclipboard.md) |

工作区只聚合独立包；新增项目需要同时更新根 `member` 列表与本索引。

## 共享机制

当前没有跨包共享机制。各包自行声明依赖、配置目录和运行期数据；协议兼容性属于 `syncclipboard` 包内部契约。
