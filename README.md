# TwinDesk Rust

> **对应代码** — `crates/desktop/`、`crates/runtime/`、`scripts/build-helper.*`
>
> **维护提示** — 平台范围、构建入口或交付状态变化时更新本文
> **最后验证** — 2026-12-17（源码核对，功能待测）

Windows 与 macOS 之间的一对一桌面共享客户端。控制窗口使用 GPUI Kit，Rust 负责发现、配对、会话、键鼠控制、剪贴板和文件传输。项目主分支为 `rust`。

## 一、当前状态

[![双平台构建](https://github.com/xjfyt/TwinDesk-Rust/actions/workflows/desktop.yml/badge.svg?branch=rust)](https://github.com/xjfyt/TwinDesk-Rust/actions/workflows/desktop.yml)

下载开发版：登录 GitHub，打开 [Desktop build](https://github.com/xjfyt/TwinDesk-Rust/actions/workflows/desktop.yml)，选择成功的构建，在 **Artifacts** 下载 Windows Professional x64 安装包或 macOS Apple Silicon 应用。产物保留 14 天。

首轮 [Windows 与 macOS 构建](https://github.com/xjfyt/TwinDesk-Rust/actions/runs/50022379682)已通过。开发包尚未正式发布，两台真机之间的操作和界面对照留待后续验收。查看[迭代台账](docs/08-progress/04-iteration-ledger.md)与[实施计划](docs/09-archive/plans/2026-12-17-desktop.md)。

## 二、从源码运行

安装 rustup 和对应平台编译器。键鼠共享与跨屏拖放还需要[原生助手](docs/06-build/02-native-helper.md)。以下命令在项目根目录执行。

### 1、macOS

```sh
./scripts/build-helper.sh
cargo run --locked
```

### 2、Windows

```powershell
.\scripts\build-helper.ps1
cargo run --locked
```

Windows Professional 的[登录与 UAC](docs/04-modules/05-professional.md)使用独立安装布局。按[构建说明](docs/06-build/01-local-build.md)运行 `.\scripts\package-professional.ps1` 生成 x64 安装包，再从 Windows 应用内启用已登录模式。服务和安装包尚未在 Windows 实机验证。

### 3、连接两台电脑

在两端打开「连接」，从一端选择附近的电脑，或输入对方的 IPv4 地址。核对六位配对码后在两端分别确认。新配置默认开启双向键鼠、文件收发与跨屏拖放。默认 Mac 在左、Windows 在右，可在「鼠标」中改变位置。旧配置可在「连接」页点「一键开启」。剪贴板同步和 Windows 登录与 UAC 需单独启用。详见[桌面操作与限制](docs/11-hosts/01-desktop/01-overview.md)。

文件可以直接跨屏拖动，也可在「文件共享」选择发送，使用「暂停发送」和「继续发送」控制当前队列。需要用快捷键复制文件时，请先阅读[文件剪贴板](docs/04-modules/04-sharing.md)的启用条件。

## 三、开发与许可

[文档中心](docs/README.md) · [开发指引](AGENTS.md) · [本地构建](docs/06-build/01-local-build.md) · [提交规范](docs/00-doc-rules.md)

本项目按 [GNU GPL v3](LICENSE) 授权。协议、图标与系统助手来源见 [NOTICE](NOTICE)。
