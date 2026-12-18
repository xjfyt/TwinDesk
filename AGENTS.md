# TwinDesk — 开发指引

> **维护提示** — 调整分支、模块职责、工具链和提交要求时更新本文
> **最后验证** — 2026-12-18（源码核对）

## 一、仓库与分支

默认分支 `rust`，公开仓库 `xjfyt/TwinDesk-Rust`。接手先看 `git status -sb` 和 `git remote -v`。关联工作树可能共用其他远端；本地历史远端名 `private` 不代表仓库可见性。提交前确认当前目录和分支，推送前核对目标 URL。只有用户明确要求时才推送或创建 PR。

## 二、工程约定

根目录 Cargo workspace，Rust 1.100.1、edition 2024。`crates/core` 放通用算法，`crates/runtime` 组装经过认证的会话和各工作线程；GPUI 只消费状态与发送命令。额外连接使用独立配对和配置，可发文件。仅在主连接释放键鼠并明确授权后，额外连接才能使用普通助手单向控制第三台电脑，断开即撤销。影音通过双方主动同意后启动的普通桌面助手传输，登录节点不得创建媒体线程。模块分工见[模块总览](docs/04-modules/01-overview.md)。

1. 会话和业务队列有上限。退出、取消、连接丢失必须终止捕获，释放输入，清理未完成的接收。
2. 系统助手只执行本机模块构建的命令。网络元数据不能直接当作系统命令或本机绝对路径。
3. 使用独立配置目录。不得把真实设备密钥、剪贴板内容、用户文件、日志或本地产物提交到 Git。
4. 平台接口发生变化时核对两端协议。不得将本机编译结果记为跨设备通过。
5. Windows 使用 `scripts/package-windows.ps1` 和 Inno Setup 为 x64、ARM64 各构建一个统一安装包，默认包含[登录与 UAC](docs/04-modules/05-professional.md)组件。`crates/display-setup` 在单独的 Windows 安装助手中嵌入对应架构的 MttVDD，相关文件按原始字节保存并在打包时核对驱动目录签名。安装或卸载 TwinDesk 不改动显示设备。管理操作只能由本机窗口发起。首次安装不自动启用服务。机器节点只读已授权配对，仅允许键鼠。
   - [TD-052](docs/06-build/03-updates.md) 仅允许 Beta.6 起的交互安装包对已登记原目录中的 `TwinDesk.exe` 执行服务维护。经本机确认，核对主服务与登录节点的注册路径和状态。节点仍在运行时等待它自行退出后重试。暂时停止原先运行的主服务，自检成功或确认旧文件完整恢复后才尝试恢复运行。节点由主服务管理。保留注册、启动类型和授权，不启动原已停止的服务，不接管其他安装。静默升级、旧版目标和卸载保留原限制。
   - 应用内安装以目标包版本判断。Beta.6 起可在主连接空闲且键鼠属于本机时通过正常退出通知对端，再按原设置重连。保留额外连接、传输、同步、影音、配对、解锁请求和服务操作等限制。
6. `rust` 分支代码和构建入口变更会触发 [Desktop build](.github/workflows/desktop.yml)。Windows、macOS、Linux 各自的 x64 和 ARM64 目标全部成功后自动发布一条 Beta 预发布，含六个包与校验清单。Linux 优先使用原生 Wayland 剪贴板，回退到 X11。写入验证仅在独立测试合成器或 Xvfb 中运行。X11 拖放助手由 `scripts/linux-xdnd.py` 在临时副本中适配，托盘使用 StatusNotifier，XDG 启动项仅按本机选择写入。Linux 用原生 Ubuntu 24.04 运行器和 `scripts/package-linux.sh` 打包桌面、单设备助手和手柄客户端。应用和包使用 TwinDesk；保留旧配置、应用标识和仓库路径以兼容升级。实际结果以对应提交的 Actions 和 Release 记录为准。
7. [Mobile build](.github/workflows/mobile.yml) 仅由移动端工作流、`mobile/` 变更或手动操作触发。使用固定提交的上游 Android 与 iOS 原生源码，单独发布 `mobile-v` 开头的预发布。变更基线时同步核对版本、许可、源码包、应用标识和移动端协议。

## 三、文档与提交

正式事实源为代码和[编号文档](docs/README.md)。需求、设计和进度按宿主与模块归属维护；计划放 `docs/09-archive/plans/`。每个事项使用稳定台账编号，按可审阅的功能切片提交，详见[规范第八节](docs/00-doc-rules.md)。

```sh
git -c core.hooksPath=.githooks commit
node scripts/check-docs.mjs
```

提交说明强制中文，包含「原因、事项、关联、改动、验证」。有 AI 参与时按实际协作者写 `Co-Authored-By`。未执行的验证明确标注，不生成虚构记录。
