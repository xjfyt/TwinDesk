# MiWork 工程实践借鉴记录

> **维护提示** — 工作区分层、宿主桥或协作规则调整时更新
> **最后验证** — 2026-12-17（查阅本地 MiWork 源码和开发规范）

## 一、借鉴范围

参照 MiWork 根工作区、`crates/miwork-gpui/src/host_bridge.rs`、文件投放入口和 `docs/00-doc-rules.md`。仅记录适用于桌面共享的做法。

| 实践 | 在本仓的落点 |
|---|---|
| 核心不依赖窗口 | `crates/core` 与各业务工作线程 |
| 界面只消费状态、提交命令 | `crates/runtime` 的状态快照、合并唤醒与会话序号 |
| 系统投放与选择器走同一入口 | `crates/desktop` 的 `Action::Send` |
| 维护与版本控制 | 编号文档中心、日期归档、迭代台账、分节中文提交钩子 |

## 二、依赖边界

本项目选择自己的 Rust 与 GPUI Kit 版本。桌面运行、Cargo 构建和仓库维护均不读取 MiWork 的文件或服务配置。
