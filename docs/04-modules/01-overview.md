# 模块总览

> **对应代码** — `Cargo.toml`、`crates/`
>
> **维护提示** — 工作区成员、公开接口或模块归属变化时更新
> **最后验证** — 2026-12-17（源码核对）

## 一、职责分配

每项系统资源由一个模块管理。以工作区成员目录定位代码，包名统一加 `twindesk-` 前缀。

| 目录 | 职责 |
|---|---|
| `crates/core` | 跨屏几何、输入模式、复制时间顺序、流式分块与临时文件 |
| `crates/session` | [局域网发现、配对和加密会话](02-link.md) |
| `crates/input` | [助手进程与输入所有权](03-input.md)、[Windows 登录服务、输入通道和 Touch ID 助手](05-professional.md) |
| `crates/drag` | [跨屏文件清单、投放和系统拖动](03-input.md) |
| `crates/clipboard` | [系统剪贴板与同步策略](04-sharing.md) |
| `crates/files` | [普通发送、目录批次与接收](04-sharing.md) |
| `crates/runtime` | [会话编排、偏好和传输记录、登录节点与生物识别](../01-overview/02-architecture.md) |
| `crates/desktop` | [GPUI 窗口、常驻菜单、登录启动和前台文件操作](../11-hosts/01-desktop/01-overview.md) |

## 二、依赖方向

窗口通过 `runtime` 提交业务请求。各工作线程通过有界通道传递指令与状态；模块间不传递窗口引用。`core` 使用 Rust 数据类型表达算法与传输帧，不启动线程或连接。新功能先明确资源归属，再接窗口。
