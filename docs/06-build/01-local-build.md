# 本地构建

> **对应代码** — `Cargo.toml`、`Cargo.lock`、`rust-toolchain.toml`、`scripts/package-windows.ps1`、`scripts/windows-tools.ps1`、`scripts/windows.iss`、`scripts/inno/`、`scripts/UpgradeServices.cs`、`scripts/package-macos.sh`、`scripts/package-linux.sh`、`scripts/desktop-beta.py`、`.github/workflows/desktop.yml`、`.github/workflows/mobile.yml`、`.github/workflows/mobile-build.yml`、`mobile/verify.py`、`mobile/prepare_android.py`、`mobile/check_release.py`、`mobile/patches/`、`crates/desktop/build.rs`、`crates/desktop/assets/`、`crates/desktop/src/taskbar.rs`
>
> **维护提示** — 依赖、Rust 版本、构建目录、图标资源或助手查找规则变化时更新
> **最后验证** — 2026-12-27（TD-202、TD-206 在 macOS ARM64 上验证 Android 完整版 54 项单元测试和 9 项发布检查。既往验证见[迭代台账](../08-progress/04-iteration-ledger.md)）

## 一、环境

Rustup 从根目录读取 `1.100.1`。工作区使用 edition 2024、resolver 3，默认包是 `twindesk-desktop`，固定 `gpui-kit = 1.0.0`。桌面扫码配对使用 `qrcode 0.14.1`（关闭默认功能）生成码点，复用现有 PNG 编码器。TD-160 使用工作区已锁定的 `jiff 1.1.1` 读取本机时间和时区。自定义文件快捷键使用 [global-hotkey 0.11.0](https://crates.io/crates/global-hotkey/0.11.0)。macOS 安装 Xcode 命令行工具；Windows 安装 MSVC C++ 工具和 Windows SDK。准备 CMake 用于编译 TLS 原生依赖 AWS-LC。数据分片使用 `base64-simd`，按运行时处理器能力选用实现，无需设置 `target-cpu=native`。Node.js 24 用于文档校验、提交说明和 macOS 打包时读取版本，不参与桌面运行。

`twindesk-files` 直接使用锁文件中的 `notify 9.0.0` 接收本机目录变化，无额外服务或驱动。无法监听时继续定时比对，见[共享文件夹](../04-modules/06-folders.md)。

macOS 上 `twindesk-files` 使用锁文件中的 [ring 0.17.14](https://crates.io/crates/ring/0.17.14)、[security-framework 3.7.0](https://crates.io/crates/security-framework/3.7.0) 和 [zeroize 1.9.2](https://crates.io/crates/zeroize/1.9.2) 保护断点缓存。单元测试使用隔离密钥。应用包的自动化用途说明同时覆盖 Finder 和按次读取浏览器当前标签。

## 二、命令

在仓库根目录执行。要使用鼠标、键盘和跨屏拖动，先按[助手说明](02-native-helper.md)构建该平台的单设备助手。

```sh
cargo check --locked --workspace
cargo build --locked
cargo run --locked
```

开发产物位于 `target/debug`，助手位于 `target/helpers`。单独复制程序时应把助手随附在程序同目录的 `helpers/` 下。覆盖目录见[环境变量](../03-config/05-environment-variables.md)。

## 三、Windows 统一安装包

在 Windows 安装 [Inno Setup 6.3 或更高版本](https://jrsoftware.org/isinfo.php) 和 [Windows 助手工具链](02-native-helper.md)。按目标执行其中一组。省略 `-Arch` 时默认跟随主机。同一工作目录请依次打包，各架构共用助手输出目录。

```powershell
rustup target add x86_64-pc-windows-msvc
.\scripts\package-windows.ps1 -Arch x64

rustup target add aarch64-pc-windows-msvc
.\scripts\package-windows.ps1 -Arch arm64
```

交互安装和升级的[默认语言](https://jrsoftware.org/inno-setup/documentation/topic_setup_languagedetectionmethod.htm)为简体中文，可在首个对话框选择 English。命令行可传 `/LANG=zhcn` 或 `/LANG=english`。安装器每次都默认选中简体中文，不继承旧版的英文记录。该选项只影响安装和卸载提示，应用界面语言另行设置，许可文件保留原文。

[TD-054](../08-progress/04-iteration-ledger.md) 在 `scripts/inno/` 固定了 Inno Setup 的[简中翻译](https://github.com/jrsoftware/issrc/blob/dc47b555e51186bc4652ca88bbba6dfc04435b43/Files/Languages/ChineseSimplified.isl)及[许可](../../scripts/inno/LICENSE.txt)。打包时 `prepare.ps1` 读取 `ISCC.exe` 同目录的 `Default.isl`，仅保留编译器支持的系统提示，并为 6.3、6.4 补齐旧提示，生成带 UTF-8 BOM 的 `target/ChineseSimplified.isl`。无需另装或在线下载语言包。修改中英文提示时，请将 `windows.iss` 和 `prepare.ps1` 也保存为带 BOM 的 UTF-8，兼容 Windows PowerShell 5.1 与较早的 Inno Setup 6。

Windows 包还包含 `helpers/TwinDesk-display.exe` 及 MttVDD 与 VddSwitch 的许可。安装助手在编译期嵌入 [VddSwitch 固定版本](https://github.com/xjfyt/VddSwitch/tree/cebc78793301a35586ca7cc3d44e200117eee493/packaging/mttvdd) 对应架构的 INF、DLL、签名目录与配置模板，来源及许可见 [NOTICE](../../NOTICE)。这些文件按原始字节保存在 `crates/display-setup/mttvdd`，无需相邻源码目录。构建要求 SDK 的 `signtool.exe`，检查 DLL 架构及 INF、DLL 与签名目录的一致性。安装 TwinDesk、静默更新、卸载均不修改显示设备。启用步骤和已有驱动的处理见[影音共享](../04-modules/08-media.md)。

脚本按 MSVC 目标编译桌面、调用 `build-helper.ps1`，在 ISCC 打包前检查桌面、手柄助手和凭据 DLL 的 PE 机器类型。可用 `-Iscc` 指定编译器路径，用 `-SourceRoot` 指向含上游固定提交的本地 Git 仓库。两个安装包都含桌面、助手、Agent、服务、凭据提供程序及许可。构建和首次安装不会启用服务。安装后见[登录与 UAC](../04-modules/05-professional.md)。

[TD-052](../08-progress/04-iteration-ledger.md) 的打包脚本另用 .NET Framework 的 `csc.exe` 将 `scripts/UpgradeServices.cs` 编译为 `target/UpgradeServices.exe`，向 ISCC 传入主程序和升级助手各自的 SHA-256。升级助手只在安装器临时目录解包，调用前核对摘要，不写入应用目录。它检查安装目录和服务归属，仅在符合条件的交互升级中临时停止和恢复原先运行的主服务。

桌面、安装器和托盘的浅色彩色图标来自 `crates/desktop/assets/`。Windows 构建由 `crates/desktop/build.rs` 调用 winresource 和 Windows SDK 的 `rc.exe`，将 `TwinDesk.ico` 按资源 ID `1` 与产品版本信息嵌入桌面程序。`build-helper.ps1` 还会复制同一文件到 `target/helpers/TwinDesk.ico` 供安装器使用。

[TD-048](../08-progress/04-iteration-ledger.md) 为 Windows 桌面进程与开始菜单快捷方式统一设置 [AppUserModelID](https://learn.microsoft.com/en-us/windows/win32/shell/appids) `org.twindesk.rust`。开始菜单和卸载列表使用 `TwinDesk.exe` 的第一组图标（索引 `0`）。主窗口和独立观看窗口通过 [WM_SETICON](https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-seticon) 设置大、小图标。可运行 `cargo test --locked -p twindesk-desktop taskbar::` 检查快捷方式与进程标识是否一致，以及 Windows 能否提取嵌入的图标。

安装自检通过后，安装器通过 [SHChangeNotify](https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shchangenotify) 通知资源管理器刷新主程序、兼容旧快捷方式的 `TwinDesk.ico` 和开始菜单链接。不会删除用户固定项或清空系统图标缓存。若仅旧的任务栏固定项仍是白纸图标，请检查它是否指向已移除的 `twindesk-desktop.exe`。确认后可取消固定该旧项，再从开始菜单将 TwinDesk 固定到任务栏。

[Inno Setup 6 的引导程序](https://jrsoftware.org/ishelp/topic_setup_setuparchitecture.htm)是 x86；内置载荷按目标编译。安装器通过 [x64os / arm64](https://jrsoftware.org/ishelp/topic_archidentifiers.htm) 限定系统并使用 64 位安装模式，ARM64 要求 Windows 11 和 .NET Framework 4.8.1。请勿以安装器外壳的 PE 机器类型判断桌面架构。

新装位置为 `%ProgramFiles%\TwinDesk\TwinDesk.exe`，程序名、发布者、开始菜单目录与快捷方式统一为 `TwinDesk`。升级保留 `TwinDesk-Rust-Professional` AppId 以沿用卸载记录，并接受该身份记录的旧目录。安装器拒绝已被其他安装占用或带 Electron 应用文件的目录。

从 Beta.6 安装包起，可在已登记且含 `TwinDesk.exe` 的原目录[保留登录服务交互升级](03-updates.md)。仅有旧文件名 `twindesk-desktop.exe` 的安装仍需先移除本安装已注册的登录服务，升级会替换旧程序并清理旧快捷方式。通过安装自检后显示「启动 TwinDesk」（英文为 Launch TwinDesk）选项，默认勾选，点击「完成」即启动应用。静默安装仅执行无界面的自检，不自动维护服务。

新登录启动项使用 `TwinDesk`。已注册的 `xjfyt.TwinDesk` 与 `TwinDesk Rust` 旧值沿用原名，以保留任务管理器的禁用状态。升级只修正指向本目录旧程序的命令，卸载只删除命令精确匹配本目录的登录项。同名项指向其他程序时不会覆盖。

## 四、macOS 应用包

默认跟随 `uname -m`，也可按目标执行其中一组。可传 `--source-root /path/to/TwinDesk` 从本地上游 3.3.5 检出读取助手源码；应用图标使用本仓库 `crates/desktop/assets/TwinDesk.icns`。

```sh
rustup target add aarch64-apple-darwin
sh scripts/package-macos.sh --arch arm64

rustup target add x86_64-apple-darwin
sh scripts/package-macos.sh --arch x64
```

桌面与助手的部署目标均为 macOS 13.0。脚本用 `lipo` 核对两者的架构，装入 `TwinDesk.app`，临时签名并验证后用 `ditto` 打包。保留 `org.twindesk.rust` 和原有独立配置。升级时先退出旧应用，移走旧的 `TwinDesk Rust.app`；若另有原版 `TwinDesk.app`，请将新版放入「应用程序」下单独的子目录。开发包未使用 Developer ID 签名和公证。

## 五、Linux 压缩包

在对应架构的 Ubuntu 24.04 主机上运行，需 Rust、Git、Python 3.11+ 及以下系统依赖。两个目标均使用 GNU libc，不交叉编译。

```sh
sudo apt-get update
sudo apt-get install build-essential cmake pkg-config git python3 \
  libx11-dev libxi-dev libxtst-dev libxext-dev libxrandr-dev libxfixes-dev libxcb1-dev \
  libxkbcommon-x11-dev libwayland-dev libfontconfig1-dev libfreetype-dev
sh scripts/package-linux.sh
```

可用 `--arch x64` 或 `--arch arm64` 约束本机架构，`--source-root ../TwinDesk` 使用本机上游源码。脚本检查桌面、单设备助手和手柄客户端的 ELF 类型、架构和执行权限，再输出 `target/installer/TwinDesk-<version>-Linux-<arch>.tar.gz`。解压到空目录，以普通用户运行 `./TwinDesk/TwinDesk`。`helpers/` 必须保留在主程序旁。

运行需要图形桌面、支持 Vulkan 的图形驱动、字体和上述库的运行时版本。精简系统请检查 `ldd TwinDesk/TwinDesk` 和 `ldd TwinDesk/helpers/macshare-linuxhelper`；中文界面可安装 `fonts-noto-cjk`。系统文件选择器需可用的桌面门户。键鼠共享优先使用 X11，Wayland 和不同发行版的兼容性待实测。

## 六、GitHub Actions 与 Beta 发布

[Desktop build](../../.github/workflows/desktop.yml) 支持手动触发。向 `rust` 推送工作区代码、根 Cargo 文件、工具链、脚本或工作流变更也会触发，纯文档改动不触发。下表对应 [GitHub 托管镜像](https://github.com/actions/runner-images#available-images) 与本地 `target/installer/` 产物。

| 运行器 | Rust 目标 | 安装产物 |
| --- | --- | --- |
| `windows-2025` | `x86_64-pc-windows-msvc` | `TwinDesk-<version>-x64.exe` |
| `windows-11-arm` | `aarch64-pc-windows-msvc` | `TwinDesk-<version>-arm64.exe` |
| `macos-15` | `aarch64-apple-darwin` | `TwinDesk-<version>-macOS-arm64.zip` |
| `macos-15-intel` | `x86_64-apple-darwin` | `TwinDesk-<version>-macOS-x64.zip` |
| `ubuntu-24.04` | `x86_64-unknown-linux-gnu` | `TwinDesk-<version>-Linux-x64.tar.gz` |
| `ubuntu-24.04-arm` | `aarch64-unknown-linux-gnu` | `TwinDesk-<version>-Linux-arm64.tar.gz` |

同分支同通道工作流串行，Beta 和正式版可并行，不取消正在运行的构建；连续推送时 GitHub 可用最新等待任务替换先前等待任务。每轮六个目标并行，按运行器、目标、工具链、构建配置与依赖隔离缓存。各自执行文档、格式、Clippy 检查和整个工作区的测试，再用 release 配置关闭 LTO 打包。Linux 另在隔离的 Xvfb 中运行剪贴板用例，覆盖长文本分片、图片、文件列表与私有标记。运行命令为 `xvfb-run -a env -u WAYLAND_DISPLAY TWINDESK_TEST_XVFB=1 cargo test --release --locked -p twindesk-clipboard x11_selection_round_trip -- --ignored`。该用例会写入测试显示服务的剪贴板，只能用于独立测试环境。打包后还会解压，在 Xvfb 和独立 D-Bus 会话中运行 [check-linux.py](../../scripts/check-linux.py)，要求助手应答、GPUI 窗口可见。成功任务的 [Actions 产物](https://github.com/xjfyt/TwinDesk/actions/workflows/desktop.yml)保留 14 天。

原生 Wayland 用例需要自行创建独立测试会话，确认 `WAYLAND_DISPLAY` 指向隔离且支持数据控制协议的合成器，切勿在日常桌面直接执行。用例会覆盖测试剪贴板。可在该会话内运行 `env -u DISPLAY TWINDESK_TEST_WAYLAND=1 cargo test --locked -p twindesk-clipboard wayland_selection_round_trip -- --ignored`。该用例未列入自动构建。

仅 `xjfyt/TwinDesk` 的 `rust` 分支自动发布。`desktop-beta.py` 用 Python 3.11+ 和 GitHub CLI 分页读取标签和发布记录。工作区使用三段正式版本。推送触发 Beta 时按这一系列选择下一个 Beta 号，已发布正式版后转到下一补丁版本。用 `TWINDESK_BUILD_VERSION` 统一各端窗口、包名和标签。本地默认使用 Cargo 版本。macOS 构建号在 CI 使用工作流运行序号，Windows 正式版安装器和程序资源的第四段为 65535，高于同系列 Beta。

正式发布需明确授权。从 `rust` 分支手动运行 Desktop build，选择 `stable`，或运行 `gh workflow run desktop.yml -R xjfyt/TwinDesk --ref rust -f channel=stable`。确认草稿对应预期提交和版本，核对六份桌面包、APK、IPA、移动源码与统一校验清单后再公开并标为最新正式版。

六个桌面目标与移动构建全部成功后，发布任务检查 EXE 文件头、ZIP 完整性、包内 Mach-O 和 ELF 架构及 Linux 可执行权限，生成 `SHA256SUMS.txt`。九份文件和校验清单全部上传草稿后，Beta 通道才公开一条 [TwinDesk Beta 预发布](https://github.com/xjfyt/TwinDesk/releases)，标签指向构建提交。根据发布说明中的完整构建链接识别 `github.run_id`：已发布则跳过，同一轮同一提交的草稿可重新上传。若只重跑失败任务而旧版本已被其他轮次使用，请检查草稿并重跑全部任务以重新分配版本。安装、启动和双机交互仍需单独验收。

TD-206　桌面与移动端统一发布流程在上传后再次读取草稿。目标提交、正式或预发布标记必须与本次构建一致。包括校验清单在内的所有文件都需上传完成，名称、字节数和 GitHub 记录的 SHA-256 必须与本地产物一致。若出现遗漏、残留文件或摘要不符，流程会停止，保留草稿供排查。通过检查后，正式版仍须复核再公开。

## 七、维护命令

文档核对、格式化、静态检查和测试分开记录。以下为命令参考，不代表已执行。

```sh
node scripts/check-docs.mjs
cargo fmt --all --check
cargo clippy --locked --workspace -- -D warnings
cargo test --locked --workspace
```

## 八、移动端构建（TD-051、TD-123、TD-128、TD-155、TD-156、TD-163、TD-167、TD-197、TD-202）

TD-197　[120 补丁](../../mobile/patches/120-tile-height.patch)引入[上游 Android 快捷方式布局修复](https://github.com/InukaAsith/TwinDesk/commit/b9ad9b63d21b6282d84ddb73c43707fbe5390edc)。每行至少留出图标、间距和两行文字的高度，随系统字体缩放。四列宽度和已保存的排列保持不变。

`mobile/prepare_android.py` 在固定上游检出中按文件名顺序应用补丁，并核对关键标记及归档字节。080 使仅含地址的二维码走双端确认流程，090 增加平板「媒体」页的本次授权和播放器控制。100 增加只读预览和系统录屏授权，110 增加独立平板随手发。所有补丁随同一份 Android 完整版和移动源码包交付。只编译 Kotlin 可运行 `./gradlew :app:compileFullReleaseKotlin`，验证未签名包使用 `./gradlew :app:assembleFullRelease`。以上命令在经准备脚本处理的临时检出的 `android/` 下执行。

[Desktop build](../../.github/workflows/desktop.yml) 同时调用[移动端构建](../../.github/workflows/mobile-build.yml)，包括推送移动工作流或 `mobile/**` 变更。若只需独立移动预发布，手动运行 [Mobile build](../../.github/workflows/mobile.yml)。两种入口均检出 [TwinDesk 3.3.5 固定提交](https://github.com/InukaAsith/TwinDesk/tree/3f1671592f6dd94fff7ad9b9904aca481a447766)，保留原生客户端和应用标识。编译与签名任务只有仓库读取权限，只有本仓库 `rust` 分支的发布任务获得写权限。

### 1、构建与源码

[准备脚本](../../mobile/prepare_android.py) 仅在固定版本的临时检出目录中调整 Gradle 发行配置，并按文件名顺序应用 [Android 补丁](../../mobile/patches/)。构建前按 Git 跟踪文件生成源码归档，逐个核对修改和新增的源码以及 Gradle 设置。归档保留原许可和上游基线记录。iOS 也从应用补丁后的目录读取共享网页资源。使用发布中的源码归档编译时无需重复打补丁。

- Android 在 Ubuntu 24.04 使用 JDK 21、Android SDK 37 和上游 Gradle Wrapper。在源码的 `android/` 执行 `./gradlew --no-daemon :app:testFullDebugUnitTest :app:assembleFullRelease`。固定版本仅提供完整版 Debug 的 JVM 单元测试，交付的 APK 仍取自 Release 变体。依赖解析失败时切换到 Google 托管的 Maven Central 镜像重试一次。用 apksigner 和 aapt 检查签名、包名、版本、无障碍输入与通知服务、短信权限声明。
- Android 仅提供一个完整包 `com.twindesk.android`。Gradle 只生成未签名的 `app-full-release-unsigned.apk`。独立的签名任务生成 `Android-full.apk` 并核对证书、应用标识、版本号和源码。
- iOS 在 macOS 26 使用 Xcode、XcodeGen。在上游根目录执行 `BUILD_NUMBER=1 bash ios/build.sh` 即可本地编译，CI 将构建号换成工作流运行序号。保留 Android 工程下的共享网页资源，不能只取 `ios/`。所得 `ios/dist/TwinDesk.ipa` 包含 Broadcast 与 Share 两项扩展，需自行签名后安装。

两端均成功后，[校验脚本](../../mobile/verify.py)检查 ZIP 完整性、资源、应用与扩展版本、构建号、标识与可执行文件，核对源码许可与构建入口。合并发布的 `SHA256SUMS.txt` 列出九份文件。手动单独发布为 `mobile-v3.3.5-build.<运行序号>`，清单只包含 APK、未签名 IPA 和移动源码。

### 2、Android 原地升级（TD-128、TD-202）

TD-202　[130 补丁](../../mobile/patches/130-install-consent.patch)在下载校验后、提交给系统安装器前分别复核自动安装开关、连接状态和候选 APK。电脑或手机已连接、正在连接或配对时，自动安装延后 10 分钟再检查。关闭开关或候选包变化会取消待重试任务。下载完成的当前版本仍可手动安装。提交前取消会放弃临时安装会话，系统已接收的请求无法保证撤回。

在已应用补丁的 `android/` 下运行 `./gradlew :app:testFullDebugUnitTest --tests com.twindesk.android.UpdateInstallTest` 检查安装决策和清理行为。系统确认界面、下载期间切换开关和真实连接变化还需在设备上验证。

Android 安装更新会[核对应用签名证书](https://developer.android.com/studio/publish/app-signing#considerations)。0.1.2 及以前的工作流随运行器生成临时调试签名，原私钥若未保留，就无法用新密钥覆盖旧安装。首次迁移前请备份需要保留的数据。证书不匹配时，需卸载旧版、安装固定签名版并重新配对和授权。以后使用同一签名和更高版本号在原安装上更新即可，个别系统可能仍要求确认敏感权限。

Android 关于页显示上游版本和独立的[构建号](https://developer.android.com/studio/publish/versioning)。检查更新时读取本仓库最新正式版中的 `Android versionCode`，只选择版本号更高且有 GitHub SHA-256 摘要的完整 APK。预发布版可从本仓库手动下载安装。不要用上游、第三方或调试包覆盖正式包。

首次发布前，维护者应在仓库外保管并离线备份专用 PKCS12 密钥库，别名为 `twindesk`，密钥和密钥库使用相同密码。只在 GitHub Actions 设置中配置以下值，不得将密钥库、密码或 Base64 文本提交或写入日志。

| 类别 | 名称 | 内容 |
|---|---|---|
| Secret | `ANDROID_KEYSTORE_BASE64` | PKCS12 文件的单行 Base64 |
| Secret | `ANDROID_KEYSTORE_PASSWORD` | 密钥库密码 |
| Variable | `ANDROID_CERT_SHA256` | 签名证书 SHA-256，64 位小写十六进制，无冒号 |

两个入口均仅按名称向复用工作流传入上述机密。只有 `xjfyt/TwinDesk` 的 `rust` 分支推送或手动构建能进入签名任务。独立运行器上的签名步骤仅用 [apksigner](https://developer.android.com/tools/apksigner) 处理同一工作流的构建结果，用完移除临时密钥库，不执行上游脚本。配置缺失或证书不一致时停止发布。其他仓库和分支仍可编译验证，不上传可发布的 Android 包。

两个工作流共用自 2025-01-01 UTC 起的秒数加 1,000,000 作为 Android 构建号。两个发布任务串行检查所有已发布版本与草稿。发现同号、版本倒退或签名变化时停止，避免旧任务后完成而发布低版本。同一运行重试上传时应复用已生成的 APK，仅重试失败任务。手动公开草稿前也要核对构建号，不晚于现有公开包时重新构建。发布说明需保留 `Android versionCode` 和 `Android certificate SHA-256` 两行。

运行 `python3 -B mobile/test_android.py` 可用模拟数据核对版本顺序和签名校验。真机验收时先安装较早的固定签名 APK，完成配对和无障碍授权，再直接安装下一构建，核对配对、设置及服务状态。

移动端安装与[手机配对](../04-modules/02-link.md)需要真机另行验证。建议在独立配置进行，不要清除在用的电脑配对。
