# 原生助手构建

> **对应代码**
> - `scripts/Media.cs`、`scripts/Media.swift` — Windows 和 macOS 普通桌面的独立影音助手，构建细节与权限见[影音共享](../04-modules/08-media.md)
> - `scripts/build-helper.sh` — 编译 macOS 单设备 Swift 助手或 Linux 单设备 C 助手
> - `scripts/mac-keyboard.patch`、`scripts/MacKeyboardTests.swift` — macOS 跨屏松键处理与回归测试
> - `scripts/build-helper.ps1`、`scripts/windows-tools.ps1`、`scripts/Enrollment.cs` — Windows 工具链、单设备助手、登录服务、Agent 和凭据提供程序
> - `scripts/windows-keyboard.patch`、`scripts/WindowsKeyboardTests.cs` — Windows 修饰键交接、注入释放和隔离测试
> - `scripts/windows-device.patch`、`crates/runtime/src/device/native.rs` — Windows 设备助手的启动参数与命令范围
> - `crates/desktop/assets/TwinDesk.icns`、`crates/desktop/assets/TwinDesk.ico`、`crates/desktop/build.rs` — macOS 应用图标、Windows 安装器与桌面可执行文件图标（浅色彩色版）
>
> **维护提示** — 上游提交、编译参数、SDK 要求、产物路径、图标来源或标准流协议变化时更新本文档
> **最后验证** — 2026-12-27（TD-201、TD-204 Windows 助手与模拟注入代码复核，实际结果见 Windows 构建。既往验证见[迭代台账](../08-progress/04-iteration-ledger.md)）

TD-116　macOS 包将仓库浅色 ICNS 作为 `TwinDeskLight.icns` 写入 Resources，并以 `CFBundleIconFile` 指定。桌面启动后在 AppKit 主线程直接读取该资源，将图像设为非模板并设置运行中的 Dock 图标。未修改菜单栏模板图标、系统外观或用户的 Dock 偏好。

TD-118　构建时仅在临时副本应用 `scripts/mac-drag.patch`，并在 Windows 两种捕获实现中适配左键拖回时机。更换上游版本时同步核对 `Capture.swift`、`Drag.swift`、`main.swift`、`Capture.cs` 和 `CaptureMulti.cs`。

在目标平台上运行对应脚本。键鼠助手通过标准输入、标准输出交换 JSONL。Windows 和 macOS 另生成 `helpers/TwinDesk-media`（Windows 带 `.exe`），通过独立管道传输 JPEG 或 PCM。macOS 影音助手链接 CoreAudio 和 AudioToolbox。Windows 和 Linux 还从固定版本的 `windows-helper/pad` 和 `linux-helper/pad` 构建 `helpers/twindesk-pad`（Windows 带 `.exe`），增加设备就绪回报。Windows 同包提供 `ViGEmClient-LICENSE.txt`。只在用户授权直通时启动，不随包安装驱动。以下命令均从本仓库根目录执行。

## 一、选择源码

默认使用 [TwinDesk 3.3.5](https://github.com/InukaAsith/TwinDesk/tree/3f1671592f6dd94fff7ad9b9904aca481a447766)，固定提交为 `3f1671592f6dd94fff7ad9b9904aca481a447766`。两种取源方式任选其一：

1. **在线构建**：安装 Git 2.37 或更新版本并确保可访问 GitHub。脚本每次在 `target/helper.*` 临时目录内浅拉取固定提交，稀疏检出本平台源码、所需头文件及 `LICENSE`，直接调用本机编译器。脚本退出时清理临时目录。
2. **本地构建**：Mac 和 Linux 直接读取含 `mac-helper/` 或 `linux-helper/` 的工作目录，不校验提交，复现时请使用上述提交的干净副本。Windows 仍需 Git 2.37 或更新版本，`-SourceRoot` 必须指向含上述提交的本地 Git 仓库。脚本从该仓库提取固定提交到临时目录，不使用工作区改动。

**TD-194　Windows 本地取源**。临时仓库通过 Git 对象目录读取本地源码，只还原 `LICENSE`、`windows-helper/src/`、`windows-helper/pad/`、`windows/fullkvm/service/` 和 `windows/fullkvm/unlock/`。不会从本地部分克隆再次拉取整个提交，也不会写入来源仓库的索引或工作区。使用部分克隆时须让这五处的对象在本地可用。对象不足会在编译前退出，保留已有助手。需要在线取源时省略 `-SourceRoot`。

两种方式都不执行上游构建脚本。图标不再取自上游检出：macOS 使用本仓库 `crates/desktop/assets/TwinDesk.icns`，Windows 使用本仓库 `crates/desktop/assets/TwinDesk.ico`（均为浅色彩色 TwinDesk 图标），构建时分别复制到 `target/helpers/TwinDesk.icns` 或 `target/helpers/TwinDesk.ico` 供打包使用。Windows 桌面可执行文件还由 `crates/desktop/build.rs` 在编译期通过 winresource 嵌入同一图标（资源 ID 为 `1`，GPUI 的 Windows 后端按此 ID 加载）和产品版本信息，因此资源管理器、标题栏、任务栏、快捷方式和安装器均显示浅色 TwinDesk 图标，不依赖 Internet 或上游图标文件。运行助手无需保留源码目录，也无需安装 Node.js 或 Electron。源码与编译参数固定后，编译器和 SDK 版本仍会影响二进制结果。

## 二、按平台构建

仅需执行所在平台的命令。脚本按自身位置确定输出目录，重新构建会替换同名文件，`target/` 由 Git 忽略且会被 `cargo clean` 清除。

### 1、macOS

TD-195　在已有拖放补丁后应用[上游松键修复](https://github.com/InukaAsith/TwinDesk/commit/6d5505a153680a1216ed07e48a108f3585e6cd62)。脚本在构建机上用临时副本的 `SyntheticMods.swift` 运行 [Swift 测试](../../scripts/MacKeyboardTests.swift)，覆盖本机、对端和延迟事件的松键顺序。测试不监听或注入系统按键。补丁或测试失败时停止构建。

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

TD-201　[Windows 助手补丁](../../scripts/windows-keyboard.patch)同时修改普通捕获和登录节点捕获。更换基线时需一并核对 `Capture.cs` 和 `CaptureMulti.cs` 的开始、停止和松键处理。[模拟测试](../../scripts/WindowsKeyboardTests.cs)增加左右 Ctrl、Alt、Shift、Win 的两种松开顺序、重复按键、鼠标组合操作和双击返回。

TD-204　模拟注入用例覆盖鼠标左、中、右键、两个侧键、拒绝按下、连续拒绝松开、成功后不重复释放，以及 Ctrl 配合双向滚轮。构建脚本在测试副本中用桩函数代替系统注入。

TD-187　构建时在固定提交的临时副本应用 `windows-keyboard.patch`，覆盖普通助手、登录节点助手及服务的组合键清理。编译正式助手前，脚本在另一份临时副本替换钩子传递、输入注入调用和重复按键计时，用模拟事件分别运行普通及 `MULTI;FULLKVM` 测试。包括八个左右修饰键的组合枚举和固定种子的 100 万步随机交接。测试不安装钩子，不发送系统按键，不随程序分发。测试失败会停止构建。凭据提供程序按 UTF-8 编译，避免中文代码页错误解析源码中的省略号。

开发时修改上述补丁后需要重新运行 `build-helper.ps1`，仅重新编译 Rust 程序不会替换助手。更换上游版本时核对 `Capture.cs`、`Crossing.cs`、`Inject.cs`、`Service.cs` 及 `Native.cs` 中的注入标记。

TD-188　`windows-device.patch` 在普通助手的 `Program.cs` 增加 `--device-only`。此入口的 `ready` 消息包含 `deviceOnly:true` 和 `clipWatch:false`，无需初始化键鼠或光标守护。构建测试核对[设备助手](../04-modules/07-device.md)允许的命令，不执行音量、电源或通知操作。更新时应配套替换桌面程序和助手，旧助手可能忽略此参数。

TD-112　构建脚本仅改写临时检出的 `Inject.cs` 和 `Screens.cs` 中的指针定位与屏幕查找逻辑。普通助手和登录节点助手都使用这份源码。屏幕查找直接遍历当前屏幕，避免每次构造矩形数组。更换上游版本时需核对替换位置，并验证普通桌面拖窗、多屏边界和锁屏定位回退。

使用 64 位 Windows、PowerShell 5.1 或更新版本、.NET Framework 4.8 或以上（含 `Framework64\v4.0.30319\csc.exe` 和 WPF）、Visual Studio MSVC C++ 目标工具和 Windows 10/11 SDK。ARM64 原生运行要求 Windows 11 和 [.NET Framework 4.8.1](https://learn.microsoft.com/dotnet/framework/whats-new/#introducing-net-framework-481)。构建前先退出正在占用目标文件的助手进程。

```powershell
.\scripts\build-helper.ps1 -Arch x64
.\scripts\build-helper.ps1 -Arch arm64
```

按需选择一条命令。默认使用主机架构。脚本通过 `vswhere` 查找 `VC.Tools.x86.x64` 或 `VC.Tools.ARM64`，用 `vcvarsall.bat` 选择目标；在 x64 主机上指定 `arm64` 时使用 `amd64_arm64` 交叉工具。默认选取 `%ProgramFiles(x86)%\Windows Kits\10` 下同时提供 `UnionMetadata`、目标架构的 UM/UCRT 库以及主机可执行的 `fxc.exe` 的最高 SDK 版本。使用本地源码并指定已安装的 SDK 版本：

```powershell
.\scripts\build-helper.ps1 -SourceRoot 'D:\Source\TwinDesk' -SdkVersion 10.0.26100.0
```

若找不到 `Windows.winmd`，请检查 SDK 组件和版本目录；`System32\WinMetadata` 中的分散文件无法替代统一元数据。桌面打包和 CI 会把 `GPUI_FXC_PATH` 指向所选 SDK 的 HLSL 编译器。ARM64 桌面还需在 PATH 提供 LLVM `clang-cl`、`clang`，供锁定的 `aws-lc-sys 0.48.0` 等原生依赖编译使用。CI 使用的 [Windows 11 ARM64 镜像](https://github.com/actions/runner-images/blob/main/images/windows/Windows11-VS2026-Arm64-Readme.md)提供 ARM64 MSVC、LLVM、Windows 11 SDK、.NET Framework 和 Inno Setup。

三个 C# 可执行文件使用 `/platform:anycpu`（不偏好 32 位），由对应系统的 CLR 即时编译为本机代码；凭据 DLL 是按架构编译的 C++ 文件，打包前核对 PE 机器类型。编译全部成功后才输出到 `target/`。打包时将下列相对路径原样放在**主程序所在目录**下：

| 相对路径 | 编译来源 |
| --- | --- |
| `helpers/macshare-winhelper.exe` | `windows-helper/src/*.cs`，普通单设备助手 |
| `windows-helper/bin/macshare-winhelper-agent.exe` | 同一组助手源码，定义 `MULTI;FULLKVM` |
| `windows/fullkvm/bin/twindesk-fullkvm.exe` | `windows/fullkvm/service/*.cs` 与 `scripts/Enrollment.cs`，服务及本机登记管理入口 |
| `windows/fullkvm/bin/TwinDeskUnlock.dll` | `windows/fullkvm/unlock/TwinDeskUnlock.cpp` 和 `.def`，使用 MSVC x64 或 ARM64 编译 |

上游 `Service.cs` 的 `Paths.AppRoot` 从服务所在的 `bin` 目录向上三级定位应用根目录，`Paths.Agent` 再从根目录定位 `windows-helper/bin/macshare-winhelper-agent.exe`。不能把 Agent 移入 `helpers/` 或将目录扁平化。

脚本只生成文件，不运行产物、不请求提权、不安装或启停服务，也不修改系统配置。登录屏幕节点运行同一 Rust 桌面可执行文件的无窗口入口。临时检出中的 `Unlock.cs` 和 `Service.cs` 适配登记读取和设备 ID 绑定。登记变更使用独立的内部刷新命令，作废未完成的挑战和批准，保留已连接的键鼠通道。匹配不到固定版本的代码则停止。凭据提供程序只在[本机登记](../04-modules/05-professional.md)时注册。

**与原版共用服务的风险**：两版使用同一服务名 `TwinDeskFullKvm`、命名管道 `TwinDesk.kvm` 和 `%ProgramData%\TwinDesk` 配置目录。服务绑定获授权的客户端路径；重新配置或移除服务可能使原版失效，甚至影响原版的 `TwinDeskFullKvmNode` 和机器配置。发现原版服务时不得自动接管、覆盖或卸载。启用须经用户明确同意和 Windows 管理员授权，保留官方客户端路径、管道权限和身份验证检查。

### 3、Linux

安装[构建依赖](01-local-build.md)，在本机架构运行 `sh scripts/build-helper.sh`，或指定 `--source-root ../TwinDesk`。用 `cc` 编译 `linux-helper/src/*.c`，链接 X11、Xi、Xtst、Xext、Xrandr 和 Xfixes。输出 `target/helpers/macshare-linuxhelper`；压缩包中为 `TwinDesk/helpers/macshare-linuxhelper`。上游键鼠助手不启用蓝牙、原生快速通道或多设备模式，不安装系统服务。

构建脚本用 Python 3 在临时副本中应用 [X11 拖放适配](../../scripts/linux-xdnd.py)，保留原始文件 URI 供 Rust 校验。若上游源码片段不匹配，构建会停止。旧助手提供的已解码路径不会用于拖放发送。

助手按桌面会话选择后端。建议先在 X11 上验证。Wayland 后端依赖输入设备访问权限，打包脚本不修改用户组或设备权限。CI 在虚拟 X11 显示中发送 `ping` 并检查桌面窗口。Linux 的 `keyLayout` 回复只回显数字 ID，宿主按本机序号匹配当前路由的布局请求；不向该助手请求 `displays` 或 `caps`。

## 三、接入与限制

以下标准流协议适用于普通单设备助手。Rust 宿主应在交互式桌面会话中启动助手，以 UTF-8 写入每行一个 JSON 对象，持续读取标准输出，并单独处理标准错误。Full KVM 的 Agent 由服务管理。

1. **请求与响应**：例如写入 `{"id":1,"cmd":"portalCapabilities"}` 并追加换行，等待同一 `id` 的响应，检查 `ok` 和 `version`。异步事件可能穿插其间。Windows 会在标准输出发送 `ready` 事件，macOS 则把 `ready` 写入标准错误。关闭标准输入会触发退出，应先读完所需响应。
2. **功能范围**：默认只编译一对一助手，不定义 `MULTI` 或 `FULLKVM`。macOS 不定义 `TDFAST`，Windows 不生成 `tdfast.dll`，因此仅靠这些产物无法使用 `lane` 原生快速输入通道。
3. **系统权限**：macOS 的输入控制、输入监听和屏幕录制受系统隐私授权限制；Windows 的输入控制受进程权限级别限制。构建成功不代表系统已授权。脚本不负责发行签名或公证。
4. **许可**：上游构建脚本声明 `TwinDesk — Copyright (C) 2026 inukaasith. GPL-3.0, see LICENSE.`。分发时请保留助手源码中的第三方声明，并按 [LICENSE](../../LICENSE) 和 [NOTICE](../../NOTICE) 提供相应许可信息及对应源码。
