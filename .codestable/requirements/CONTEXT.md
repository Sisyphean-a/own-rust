# 需求与领域范围地图

本文件只做单仓库作用域入口，不重复定义各领域术语。默认先读取它，再进入目标子项目的直接上下文。

## 工作区范围

`workspace` 覆盖根目录的独立 Rust 子项目、仓库级组织和构建入口。整体架构与包归属见 [architecture/INDEX.md](../architecture/INDEX.md)。

## 领域上下文

| 上下文 | 所有者 | 适用范围 | 入口 |
| --- | --- | --- | --- |
| `syncclipboard` | SyncClipboard 兼容重写能力 | `syncclipboard/` 的剪贴板内容模型、官方协议同步、历史记录和服务端行为 | [syncclipboard.md](contexts/syncclipboard.md) |

包是实现边界；领域上下文只由语义所有权决定。各子项目之间没有默认共享的业务术语或跨包协议。

## 作用域规则

- 一个术语或不变量只在最窄的拥有页面定义；其他页面链接，不复制定义。
- 当前代码和测试是实现事实的校验依据；`history/` 只承载变化原因、迁移来源和仍需追溯的风险。
- 记忆目录只有根级 `.codestable/`；子项目不得重新引入各自的 `.codestable/`。
