# 研发更新日志

> **维护提示** — 新增用户可见行为、变更兼容范围或正式发布时更新
> **最后验证** — 2026-12-17（源码、构建和预发布记录）

## 一、v0.1.0-beta.1

2026-12-17，[首个预发布](https://github.com/xjfyt/TwinDesk-Rust/releases/tag/v0.1.0-beta.1)来自提交 `a6d5498e`。[自动测试](https://github.com/xjfyt/TwinDesk-Rust/actions/runs/50038042037)在 Windows x64 通过 34 项，在 macOS ARM64 通过 35 项。两端下载包均已回读并核对 SHA-256。

`TD-006`：双平台构建成功后自动生成一条 [Beta 预发布](https://github.com/xjfyt/TwinDesk-Rust/releases)，附 Windows 安装包、Apple Silicon 应用 ZIP 和 SHA-256 校验清单。修复取消文件、关闭方向或更换目录恰逢断线时可能恢复旧任务的问题。

`TD-005`：Windows 合并为单一安装包，默认包含登录服务、Agent 和凭据提供程序。增加登录屏幕授权及 Mac Touch ID 锁屏解锁流程。两端新增关窗常驻、登录启动、前台选区与文件夹粘贴、同设备短时续传、传输记录、速度和剩余时间。协商 tdv2、fx/fx2，加入手势、输入法跟随和高频移动合并。按 3.3.5 重新组织 GPUI 侧栏、分组与深浅色界面。验证边界见[台账](04-iteration-ledger.md)。

`TD-001`：建立 Rust 工作区、GPUI 控制窗口和单设备网络会话。加入原生助手构建、键鼠控制、剪贴板、文件队列与拖放工作线程。关联[事项状态](04-iteration-ledger.md)，真机与稳定版验收待执行。

`TD-002`：Windows 增加[登录与 UAC](../04-modules/05-professional.md)页面、已登录模式服务管理和键鼠路由，以及 x64 安装包构建入口。待在 Windows 验证系统桌面切换。

`TD-003`：仓库改为公开，[双平台构建](../06-build/01-local-build.md)支持自动打包。新配置预启用双向键鼠、文件收发和跨屏拖放，旧配置可一键开启。文件页显示对方拖入权限，并可定位最近接收的文件。

`TD-004`：补齐同会话发送暂停与继续、可选的系统文件快捷键、屏幕方位拖动、边缘阻力和双击返回键设置。修复多网卡发现、短连接重试、剪贴板回声、文件授权撤销和断开清理等问题。详见[台账与验收范围](04-iteration-ledger.md)。
