# 原生助手构建

> **对应代码**
> - `scripts/build-helper.sh` — 编译 macOS 单设备 Swift 助手
> - `scripts/build-helper.ps1`、`scripts/Enrollment.cs` — Windows 单设备助手、登录服务、Agent 和凭据提供程序
>
> **维护提示** — 上游提交、编译参数、SDK 要求、产物路径或标准流协议变化时更新本文档
> **最后验证** — 2026-12-17（[Beta 构建](https://github.com/xjfyt/TwinDesk-Rust/actions/runs/50038042037)已构建两端助手、Windows 服务、Agent 和凭据提供程序，未做真机操作验收）

在目标平台上运行对应脚本，生成供 Rust 宿主通过标准输入、标准输出调用的 JSONL 子进程。以下命令均从本仓库根目录执行。

## 一、选择源码

默认使用 [TwinDesk 3.3.5](https://github.com/InukaAsith/TwinDesk/tree/3f1671592f6dd94fff7ad9b9904aca481a447766)，固定提交为 `3f1671592f6dd94fff7ad9b9904aca481a447766`。两种取源方式任选其一：

1. **在线构建**：安装 Git 2.37 或更新版本并确保可访问 GitHub。脚本每次在 `target/helper.*` 临时目录内浅拉取固定提交，稀疏检出本平台源码、所需头文件及 `LICENSE`，直接调用本机编译器。脚本退出时清理临时目录。
2. **本地构建**：Mac 直接读取含 `mac-helper/` 的工作目录，不校验提交，复现时请使用上述提交的干净副本。Windows 仍需 Git 2.37 或更新版本，`-SourceRoot` 必须指向含上述提交的本地 Git 仓库。脚本从该仓库提取固定提交到临时目录，不使用工作区改动。

两种方式都不执行上游构建脚本。Mac 读取 `shared/icon/teindesk.icns`，Windows 读取 `windows/installer/icon.ico`，分别复制到 `target/helpers/TwinDesk.icns` 或 `target/helpers/TwinDesk.ico` 供打包使用。运行助手无需保留源码目录，也无需安装 Node.js 或 Electron。源码与编译参数固定后，编译器和 SDK 版本仍会影响二进制结果。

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

产物为 `target/helpers/macshare-helper`。Intel 架构可指定 `--arch x64`。每次只生成一个架构，两个架构共用同一路径。仅在临时源码副本中将 Touch ID 密钥目录改为 `TwinDesk-Rust/unlock`，与原版隔离。

### 2、Windows

使用 64 位 Windows、PowerShell 5.1 或更新版本、.NET Framework 4.8（含 `Framework64\v4.0.30319\csc.exe` 和 WPF）、Visual Studio x64 C++ 工具及 Windows 10/11 SDK。构建前先退出正在占用目标文件的助手进程。

```powershell
.\scripts\build-helper.ps1
```

默认选取 `%ProgramFiles(x86)%\Windows Kits\10\UnionMetadata` 下含 `Windows.winmd` 的最高 SDK 版本。使用本地源码并指定已安装的 SDK 版本：

```powershell
.\scripts\build-helper.ps1 -SourceRoot 'D:\Source\TwinDesk' -SdkVersion 10.0.26100.0
```

产物为 `target/helpers/macshare-winhelper.exe`（AnyCPU）。若找不到 `Windows.winmd`，请检查 SDK 组件和版本目录；`System32\WinMetadata` 中的分散文件无法替代统一元数据。

脚本从同一份固定提交的原始源码编译三个 AnyCPU 可执行文件，采用上游 `windows-helper/build.cmd` 和 `windows/fullkvm/build.cmd` 的 C# 编译选项，并显式指定 UTF-8 源码编码。全部编译成功后才输出到 `target/`。打包时将下列相对路径原样放在**主程序所在目录**下：

| 相对路径 | 编译来源 |
| --- | --- |
| `helpers/macshare-winhelper.exe` | `windows-helper/src/*.cs`，普通单设备助手 |
| `windows-helper/bin/macshare-winhelper-agent.exe` | 同一组助手源码，定义 `MULTI;FULLKVM` |
| `windows/fullkvm/bin/twindesk-fullkvm.exe` | `windows/fullkvm/service/*.cs` 与 `scripts/Enrollment.cs`，服务及本机登记管理入口 |
| `windows/fullkvm/bin/TwinDeskUnlock.dll` | `windows/fullkvm/unlock/TwinDeskUnlock.cpp` 和 `.def`，使用 MSVC x64 编译 |

上游 `Service.cs` 的 `Paths.AppRoot` 从服务所在的 `bin` 目录向上三级定位应用根目录，`Paths.Agent` 再从根目录定位 `windows-helper/bin/macshare-winhelper-agent.exe`。不能把 Agent 移入 `helpers/` 或将目录扁平化。

脚本只生成文件，不运行产物、不请求提权、不安装或启停服务，也不修改系统配置。登录屏幕节点运行同一 Rust 桌面可执行文件的无窗口入口。临时检出中的 `Unlock.cs` 和 `Service.cs` 适配登记读取和设备 ID 绑定。登记变更使用独立的内部刷新命令，作废未完成的挑战和批准，保留已连接的键鼠通道。匹配不到固定版本的代码则停止。凭据提供程序只在[本机登记](../04-modules/05-professional.md)时注册。

**与原版共用服务的风险**：两版使用同一服务名 `TwinDeskFullKvm`、命名管道 `TwinDesk.kvm` 和 `%ProgramData%\TwinDesk` 配置目录。服务绑定获授权的客户端路径；重新配置或移除服务可能使原版失效，甚至影响原版的 `TwinDeskFullKvmNode` 和机器配置。发现原版服务时不得自动接管、覆盖或卸载。启用须经用户明确同意和 Windows 管理员授权，保留官方客户端路径、管道权限和身份验证检查。

## 三、接入与限制

以下标准流协议适用于普通单设备助手。Rust 宿主应在交互式桌面会话中启动助手，以 UTF-8 写入每行一个 JSON 对象，持续读取标准输出，并单独处理标准错误。Full KVM 的 Agent 由服务管理。

1. **请求与响应**：例如写入 `{"id":1,"cmd":"portalCapabilities"}` 并追加换行，等待同一 `id` 的响应，检查 `ok` 和 `version`。异步事件可能穿插其间。Windows 会在标准输出发送 `ready` 事件，macOS 则把 `ready` 写入标准错误。关闭标准输入会触发退出，应先读完所需响应。
2. **功能范围**：默认只编译一对一助手，不定义 `MULTI` 或 `FULLKVM`。macOS 不定义 `TDFAST`，Windows 不生成 `tdfast.dll`，因此仅靠这些产物无法使用 `lane` 原生快速输入通道。
3. **系统权限**：macOS 的输入控制、输入监听和屏幕录制受系统隐私授权限制；Windows 的输入控制受进程权限级别限制。构建成功不代表系统已授权。脚本不负责发行签名或公证。
4. **许可**：上游构建脚本声明 `TwinDesk — Copyright (C) 2026 inukaasith. GPL-3.0, see LICENSE.`。分发时请保留助手源码中的第三方声明，并按 [LICENSE](../../LICENSE) 和 [NOTICE](../../NOTICE) 提供相应许可信息及对应源码。
