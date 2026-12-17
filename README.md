# TwinDesk

> **对应代码** — `crates/desktop/`、`crates/runtime/`、`scripts/build-helper.*`
>
> **维护提示** — 平台范围、构建入口或交付状态变化时更新本文
> **最后验证** — 2026-12-17（源码核对，功能待测）

Windows 与 macOS 之间的一对一桌面共享客户端。控制窗口使用 GPUI Kit，Rust 负责发现、配对、会话、键鼠控制、剪贴板和文件传输。项目主分支为 `rust`。

## 一、当前状态

[![双平台构建](https://github.com/xjfyt/TwinDesk-Rust/actions/workflows/desktop.yml/badge.svg?branch=rust)](https://github.com/xjfyt/TwinDesk-Rust/actions/workflows/desktop.yml)

在 [GitHub Releases](https://github.com/xjfyt/TwinDesk-Rust/releases) 选择同一版 Beta，按每台电脑的处理器下载相应的包。新版本的应用与安装包统一叫 **TwinDesk**，仓库仍为 `xjfyt/TwinDesk-Rust`。首版 `v0.1.0-beta.1` 使用旧名称，仅包含 Windows x64 和 Mac Apple Silicon。

| 平台 | 下载文件 |
|---|---|
| Windows · Intel / AMD 64 位 | `TwinDesk-<版本>-x64.exe` |
| Windows · ARM64 | `TwinDesk-<版本>-arm64.exe` |
| macOS 13+ · Apple Silicon | `TwinDesk-<版本>-macOS-arm64.zip` |
| macOS 13+ · Intel | `TwinDesk-<版本>-macOS-x64.zip` |

实际可下载的架构以各次 Release 附件为准。可用 `SHA256SUMS.txt` 核对下载内容。[首次连接](docs/02-getting-started/01-first-connection.md) · [后续计划](docs/09-archive/plans/2026-12-17-desktop-next.md)

Beta 供开发验收。Windows 安装包未签名，Mac 应用为临时签名、未公证。Windows 升级前请先在「登录与 UAC」关闭并移除已启用的服务，再从托盘退出。双机操作、登录屏幕、Touch ID 和界面对照的验证进展见[迭代台账](docs/08-progress/04-iteration-ledger.md)。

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

Windows 不区分普通版与 Pro，两个架构均包含[登录与 UAC](docs/04-modules/05-professional.md)组件。按[构建说明](docs/06-build/01-local-build.md)运行 `.\scripts\package-windows.ps1`。安装后，在本机应用内选择已登录模式或登录前控制，由 Windows 请求管理员授权。登录屏幕交接尚待真机验证。

### 3、连接两台电脑

在两端打开「连接」，从一端选择附近的电脑，或输入对方的 IPv4 地址。核对六位配对码后在两端分别确认。新配置默认开启双向键鼠、文件收发与跨屏拖放。默认 Mac 在左、Windows 在右，可在「鼠标」中改变位置。旧配置可在「连接」页点「一键开启」。剪贴板同步和 Windows 登录与 UAC 需单独启用。详见[桌面操作与限制](docs/11-hosts/01-desktop/01-overview.md)。

关闭窗口后可从菜单栏或托盘重新打开。在「通用」设置登录启动、常驻、触控板手势、输入法和传输记录。连接后自动协商 tdv2 输入及 fx/fx2 文件通道。「文件共享」分方向显示进度、速度和预计剩余时间，支持暂停及同进程内与同一设备重连续传。启用[文件快捷键](docs/04-modules/04-sharing.md)后，直接在 Finder 或资源管理器选中文件按 `Ctrl+Alt+C`，在对方目标文件夹按 `Ctrl+Alt+V`。Mac 上 Alt 对应 Option。

## 三、开发与许可

[文档中心](docs/README.md) · [开发指引](AGENTS.md) · [本地构建](docs/06-build/01-local-build.md) · [提交规范](docs/00-doc-rules.md)

本项目按 [GNU GPL v3](LICENSE) 授权。协议、图标与系统助手来源见 [NOTICE](NOTICE)。
