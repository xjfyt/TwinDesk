# 单设备原生助手构建

> **对应代码**
> - `scripts/build-helper.sh` — 编译 macOS 单设备 Swift 助手
> - `scripts/build-helper.ps1` — 编译 Windows 单设备 C# 助手
>
> **维护提示** — 上游提交、编译参数、SDK 要求、产物路径或标准流协议变化时更新本文档
> **最后验证** — 2026-12-17（静态核对上游构建脚本与协议入口，未执行构建或测试）

在目标平台上运行对应脚本，生成供 Rust 宿主通过标准输入、标准输出调用的 JSONL 子进程。以下命令均从本仓库根目录执行。

## 一、选择源码

默认使用 [TwinDesk 3.3.5](https://github.com/InukaAsith/TwinDesk/tree/3f1671592f6dd94fff7ad9b9904aca481a447766)，固定提交为 `3f1671592f6dd94fff7ad9b9904aca481a447766`。两种取源方式任选其一：

1. **在线构建**：安装 Git 2.37 或更新版本并确保可访问 GitHub。脚本每次在 `target/helper.*` 临时目录内浅拉取固定提交，稀疏检出本平台源码、所需头文件及 `LICENSE`，直接调用本机编译器。脚本退出时清理临时目录。
2. **本地构建**：指定已有的 TwinDesk 源码根目录，路径中应包含 `mac-helper/` 或 `windows-helper/`。脚本直接读取工作目录，跳过 Git 和网络步骤。此模式不校验提交，未提交的源码也会参与编译；复现默认构建时请使用上述提交的干净副本。

两种方式都不执行上游构建脚本。运行助手无需保留源码目录，也无需安装 Node.js 或 Electron。源码与编译参数固定后，编译器和 SDK 版本仍会影响二进制结果。

## 二、按平台构建

仅需执行所在平台的命令。脚本按自身位置确定输出目录，重新构建会替换同名文件，`target/` 由 Git 忽略且会被 `cargo clean` 清除。

### 1、macOS

安装带有 `swiftc` 和 macOS SDK 的 Xcode 或 Command Line Tools。默认使用 `uname -m` 返回的架构，部署目标为 macOS 13.0。脚本在临时目录复制 `Info.plist`，修改为独立标识 `org.twindesk.rust.helper` 后嵌入助手。

```sh
./scripts/build-helper.sh
```

使用本地源码并指定 Apple Silicon 架构：

```sh
./scripts/build-helper.sh --source-root "/Volumes/Source/TwinDesk" --arch arm64
```

产物为 `target/helpers/macshare-helper`。Intel 架构可指定 `--arch x64`。每次只生成一个架构，两个架构共用同一路径。

### 2、Windows

使用 64 位 Windows、PowerShell 5.1 或更新版本、.NET Framework 4.x（含 `Framework64\v4.0.30319\csc.exe` 和 WPF）及 Windows 10/11 SDK。构建前先退出正在占用目标文件的助手进程。

```powershell
.\scripts\build-helper.ps1
```

默认选取 `%ProgramFiles(x86)%\Windows Kits\10\UnionMetadata` 下含 `Windows.winmd` 的最高 SDK 版本。使用本地源码并指定已安装的 SDK 版本：

```powershell
.\scripts\build-helper.ps1 -SourceRoot 'D:\Source\TwinDesk' -SdkVersion 10.0.26100.0
```

产物为 `target/helpers/macshare-winhelper.exe`（AnyCPU）。若找不到 `Windows.winmd`，请检查 SDK 组件和版本目录；`System32\WinMetadata` 中的分散文件无法替代统一元数据。

## 三、接入与限制

Rust 宿主应在交互式桌面会话中启动对应可执行文件，以 UTF-8 写入每行一个 JSON 对象，持续读取标准输出，并单独处理标准错误。

1. **请求与响应**：例如写入 `{"id":1,"cmd":"portalCapabilities"}` 并追加换行，等待同一 `id` 的响应，检查 `ok` 和 `version`。异步事件可能穿插其间。Windows 会在标准输出发送 `ready` 事件，macOS 则把 `ready` 写入标准错误。关闭标准输入会触发退出，应先读完所需响应。
2. **功能范围**：只编译一对一助手，不定义 `MULTI` 或 `FULLKVM`，不构建桌面应用、驱动、扩展或其他辅助程序。macOS 不定义 `TDFAST`，Windows 不生成 `tdfast.dll`，因此仅靠这些产物无法使用 `lane` 原生快速输入通道。
3. **系统权限**：macOS 的输入控制、输入监听和屏幕录制受系统隐私授权限制；Windows 的输入控制受进程权限级别限制。构建成功不代表系统已授权。脚本不负责发行签名或公证。
4. **许可**：上游构建脚本声明 `TwinDesk — Copyright (C) 2026 inukaasith. GPL-3.0, see LICENSE.`。分发时请保留助手源码中的第三方声明，并按 [LICENSE](../../LICENSE) 和 [NOTICE](../../NOTICE) 提供相应许可信息及对应源码。
