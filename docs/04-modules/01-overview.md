# 模块总览

> **对应代码** — `Cargo.toml`、`crates/`
>
> **维护提示** — 工作区成员、公开接口或模块归属变化时更新
> **最后验证** — 2026-12-18（源码核对）

## 一、职责分配

每项系统资源由一个模块管理。以工作区成员目录定位代码，包名统一加 `twindesk-` 前缀。

| 目录 | 职责 |
|---|---|
| `crates/core` | 跨屏几何、输入模式、复制时间顺序、流式分块、临时文件与 Windows 用户级数据保护 |
| `crates/session` | [局域网发现、配对、加密会话、连接恢复与通道统计](02-link.md) |
| `crates/input` | [助手进程、手柄直通与输入所有权](03-input.md)、[Windows 登录服务、输入通道和 Touch ID 助手](05-professional.md) |
| `crates/drag` | [跨屏文件清单、投放和系统拖动](03-input.md) |
| `crates/clipboard` | [系统剪贴板、同步策略、最近记录与加密存储](04-sharing.md) |
| `crates/files` | [普通文件、断点恢复、目录批次与粘贴回执](04-sharing.md)、[只读共享、变化监听、增量同步、归档恢复和清理](06-folders.md) |
| `crates/runtime` | [会话编排、偏好和传输记录、登录节点与生物识别](../01-overview/02-architecture.md)、[设备与通知](07-device.md)、[影音共享](08-media.md)、[独立手机文件、目录浏览与相簿增量导入](02-link.md)、[离线待发箱和草稿](04-sharing.md)与额外设备的输入授权 |
| `crates/display-setup` | [Windows 虚拟显示驱动安装助手](08-media.md)，独立本机确认，无网络和服务入口 |
| `crates/desktop` | [GPUI 窗口、共享范围、权限引导、诊断、常驻与启动](../11-hosts/01-desktop/01-overview.md)、[按目标投放与系统分享](../11-hosts/01-desktop/02-integration.md)、[Beta 更新](../06-build/03-updates.md) |

## 二、依赖方向

窗口通过 `runtime` 提交业务请求。各工作线程通过有界通道传递指令与状态；模块间不传递窗口引用。`core` 使用 Rust 数据类型表达算法与传输帧，不启动线程或连接。新功能先明确资源归属，再接窗口。
