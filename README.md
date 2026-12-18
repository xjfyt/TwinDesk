# TwinDesk

> **对应代码** — `crates/desktop/`、`crates/runtime/`、`scripts/build-helper.*`、`scripts/package-windows.ps1`、`scripts/package-linux.sh`、`.github/workflows/mobile.yml`
>
> **维护提示** — 派生来源、默认共享行为、平台范围、构建入口或交付状态变化时更新本文
> **最后验证** — 2026-12-18（源码与文档核对；默认行为变更待双机验收）

本项目是开源项目 [TwinDesk](https://github.com/InukaAsith/TwinDesk.git) 的 Rust 重写与衍生版本：上游版本 3.3.5，固定提交 `3f1671592f6dd94fff7ad9b9904aca481a447766`，本项目与其派生的上游部分均按 GNU GPL v3 授权，详见 [LICENSE](LICENSE) 与 [NOTICE](NOTICE)。

面向 Windows、macOS 与 Linux（实验性）的局域网桌面协作客户端。桌面端已用原生 Rust + GPUI 替换 Electron / Node.js 运行时，发现、配对、会话、键鼠、剪贴板、文件传输与共享目录均由 Rust 实现；系统级输入仍由各平台原生助手完成。

## 一、Rust 重写与设计优势

- **性能与资源占用**：不再运行 Electron / Node.js 或内嵌浏览器内核，界面与后台工作线程均编译为本机代码，目标是缩短启动时间、降低常驻内存和安装体积。与原版的量化对比仍待同机实测。
- **原生分发**：各平台随包附带对应的原生助手，无需下载或安装 Chromium / Electron。
- **高效传输通道**：连接后自动协商加密的 tdv2 键鼠通道并合并相邻指针移动；文件传输使用 fx / fx2 协议，fx2 按文件大小最多四段并行并核对分段与完整摘要，条件不足时回退流式 fx 或 WSS。
- **清晰的安全边界**：配对、会话与权限由 Rust 运行时集中管理；原生助手只执行本机构造的命令，网络元数据不会被当作系统命令或本机绝对路径。

## 二、功能概览

### 1、键鼠与跨屏协作

- 同一局域网配对后共用一套键鼠，指针移到屏幕边缘即切换控制；支持多屏布局与偏移、边缘阻力与停留时间、边角预留、按住修饰键切换，以及全屏或指定应用下不切屏。
- 支持键盘跟随、Ctrl 与 Command 互换、左右修饰键分别映射、双击返回键或摇动鼠标收回控制，以及可自定义的紧急停止组合键。
- Windows 和 macOS 普通桌面支持在键盘交还时同步本次实际切换的 Caps Lock，双方为 Windows 时还可同步 Num Lock。双方都需要支持此功能。
- 控制方向与键鼠共享由两端分别授权；Windows 普通模式遇到安全桌面会收回控制，启用[登录与 UAC](docs/04-modules/05-professional.md) 后可通过本机服务通道处理。
- 在「连接 → 额外设备」配对第三台电脑，指定屏幕方位，点「切换键鼠目标」。Windows 和 macOS 普通桌面可为两个远端选择不同方位，再点「启用触边」。如需直接互切，可点「启用触边和互切」，在任一远端按下再松开本机 `Ctrl+Shift+F12`，直接进入另一台远端。互切仅对本次连接有效，拖放时禁用。多屏时从指定方向的最外缘进入额外设备，内部接缝不会触发。返回本机后即可从另一侧切换。本机一次控制一台。第三台电脑不能反向控制本机，剪贴板仍与主设备同步。
- [手柄与蓝牙](docs/04-modules/03-input.md)可按次启用。Windows 的 XInput 手柄可控制指针，也可直通有 ViGEmBus 的 Windows 或有 uinput 权限的 Linux。两端都是 Windows 时，可在直通前分别同意振动回传。蓝牙键鼠仍依赖已配对的网络连接。

### 2、剪贴板、文件与共享目录

- 剪贴板：文本与图片双向同步，支持立即或切屏同步、可搜索与收藏的最近记录（可加密保存），以及按应用排除和系统隐私标记过滤。
- 文件共享支持进度、速度、预计剩余时间、暂停、继续、取消和同一设备重连后的断点续传。重启后请在 30 分钟内手动继续普通发送，异常退出时可尝试从最近一次有效记录恢复。Windows 和 macOS 支持跨屏拖放，也可以在资源管理器或 Finder 复制文件，等传输完成后在另一台电脑直接粘贴。支持右键菜单、Windows 的 `Ctrl+C/V` 和 Mac 的 `⌘C/V`。
- 共享文件夹：支持只读共享目录与双向同步，双向同步会合并两端内容，同名冲突保留两份文件；默认单端删除的文件可能由另一端恢复。双方可选跟随重命名和删除，旧文件移入本机恢复目录。双方支持时按 512 KiB 块复用未变数据，同步清单最多 8192 项。默认合并空目录。双方都启用跟随删除并互认后，只移除仍为空的末级目录。可选保留被同步替换的旧版本，恢复副本不会覆盖同名文件。共享清单可通过本机只读 WebDAV 在文件管理器打开。详见[剪贴板与文件传输](docs/04-modules/04-sharing.md)。
- [连接原版 Android 或 iOS](docs/04-modules/02-link.md) 时，在「附近的设备」邀请手机，由手机发起连接并核对配对码。手机使用主连接，当前只保存一个主配对。Android「复制到电脑」可在电脑手动粘贴，iOS 向电脑传文件请使用发送功能。
- 文件暂存架可暂存 64 项，稍后发送给主连接或独立配对的第三台电脑。额外连接不接收文件。
- 连上主设备后，可在剪贴板设置中启用 `Ctrl+Alt+H` 唤起最近记录。Windows 可选择「粘贴回原窗口」。

### 3、设备概览、通知与网络唤醒

- 「概览 → 任务接续」支持手动发送网页、在线文档或带时间定位的视频链接，接收方确认后才打开。
- [影音共享](docs/04-modules/08-media.md)支持按次邀请、接收和停止。画质可选自动、省流或清晰。Windows 支持复用 VddSwitch 的 MttVDD。打开「影音共享 → 检测状态」，缺少驱动时可选择安装，安装后设备会持续保留。兼容的 SudoVDA 0.2.1 另提供实验性临时屏。还可将共享窗口临时移到其他显示器，停止后尝试归位。单独选择「提供给对方应用」并经对端确认，可输出到已有的虚拟摄像头或音频设备。新功能的系统依赖、开发范围与待实测项见[优先级清单](docs/09-archive/plans/2026-12-18-desktop.md)。
- 设备概览：查看对端获准共享的系统类型、供电与电池状态、默认输出音量与静音状态，并可按授权执行音量调节/静音、锁屏、息屏、睡眠等快捷操作。
- 网络唤醒：目标电脑共享网卡地址后，可在对方「概览」保存地址并发送 Wake-on-LAN 魔术包，实际结果取决于网卡、路由器与电源设置。
- 通知转发：按应用授权，默认只同步来源。支持勿扰和双方主动开启的预览，预览可能包含验证码。macOS 发送端读取通知数据库需授予「完全磁盘访问权限」。详见[设备与通知](docs/04-modules/07-device.md)。

### 4、Windows 登录与 UAC

Windows x64 与 ARM64 安装包均内置 Full KVM 组件：

- **已登录模式**：通过随包服务、Agent 与凭据提供程序，在管理员窗口、UAC、安全选项（Ctrl+Alt+Del）和锁屏界面继续使用键鼠。
- **登录前控制**：经 Windows 管理员授权后部署机器节点，无人登录时仅接受已配对设备的键鼠输入；机器级授权独立于桌面共享开关，可随时撤销。
- **Mac Touch ID 解锁（可选）**：已登录并锁屏的 Windows 可登记支持 Touch ID 的 Mac，由 Windows 服务校验一次性挑战、凭据提供程序完成系统交互。

登录屏幕交接与 Touch ID 解锁仍待真机验收，操作步骤见 [Windows 登录与 UAC](docs/04-modules/05-professional.md)，验证进展见[迭代台账](docs/08-progress/04-iteration-ledger.md)。

### 5、界面、常驻与平台范围

- 中文 / English 界面，提供玻璃与简约两种风格，主题可跟随系统或固定浅色 / 深色，并可选多种强调色。
- 关闭窗口默认常驻菜单栏 / 系统托盘，可重新打开窗口、进入通用设置或退出；支持登录时启动与自动重连。
- 安装包、可执行文件与快捷方式、任务栏 / 程序坞、菜单栏 / 托盘及侧栏统一使用浅色 TwinDesk 图标。
- Linux 版仍在实验阶段。建议使用 X11，可同步文本、图片和 GNOME 或 KDE 文件管理器复制的文件。最近记录仅保存在内存中。X11 可单独开启[跨屏拖放](docs/04-modules/03-input.md)，拖入 Linux 的文件保存在接收目录的新子文件夹。支持 XDG 登录启动。桌面提供 StatusNotifier 托盘并注册成功时，可启用关窗最小化。尚未接入设备操作、通知、系统分享和自定义文件快捷键。

## 三、默认共享与迁移

### 1、新配置与旧配置迁移

新配置默认开启双向键鼠和文件收发。三端默认开启剪贴板文本、图片与文件同步。Windows 和 macOS 还默认开启跨屏拖放。连接后，普通文件复制就会触发传输。要单独关闭此功能，可在「文件共享 → 设置」关闭「同步系统剪贴板中的文件」。自定义文件快捷键默认关闭。

升级保留原来的文件与剪贴板开关。要在两端使用系统复制粘贴，请确认均已开启共享剪贴板、所需的收发方向和「同步系统剪贴板中的文件」。旧配置缺少该文件同步项时需要手动开启。大文件请等接收完成再粘贴，在下一次复制或断开前将所需文件粘贴到目标位置。

### 2、概览授权

新配置默认开启「概览 → 本机授权 → 共享本机系统、电源和音量」。未绑定授权且仍是旧版整套默认值的配置也会开启只读状态，详见[迁移规则](docs/04-modules/07-device.md)。概览区分等待读数、暂时不可用和对方已关闭共享。以下授权保持关闭，需在本机逐项开启：

- 允许对方调节本机音量和静音；
- 允许对方锁屏、息屏和睡眠；
- 共享本机网卡地址供对方唤醒；
- 通知的发送与接收方向及应用清单。

### 3、Windows 登录与 UAC

- 将键鼠切回本机，再在「登录与 UAC」中点击「启用已登录模式」「关闭并移除服务」或「允许登录前控制…」时，不再需要先手动断开连接。若当前已连接或正在配对，TwinDesk 会自动断开或取消配对，再向 Windows 请求管理员授权。已配对且开启自动重连时，原拨号端会在操作完成后尝试恢复连接。
- 若 Geek 等管理员窗口在前台时本机指针无法穿屏，请在运行该窗口的电脑查看「本机键鼠通道」。显示「已连接 · 登录与 UAC」表示服务通道已就绪，若 Windows 服务晚于应用启动，TwinDesk 会自动复核并在键鼠空闲后切换。仍显示「已连接 · 普通模式」时可点击「刷新」重试已授权的服务。
- 使用 **Beta.6 或更高版本的 Windows 安装包**在原目录交互升级时，保留已启用的登录服务。卸载 TwinDesk 前仍需先选择「关闭并移除服务」。[查看升级条件与例外](docs/06-build/03-updates.md)。

## 四、下载与安装（Beta）

[![桌面构建](https://github.com/xjfyt/TwinDesk-Rust/actions/workflows/desktop.yml/badge.svg?branch=rust)](https://github.com/xjfyt/TwinDesk-Rust/actions/workflows/desktop.yml)

### 1、桌面版

在 [GitHub Releases](https://github.com/xjfyt/TwinDesk-Rust/releases) 选择同一版 Beta，按每台电脑的处理器下载对应的包；实际可下载的架构以各次 Release 附件为准，并可用随附的 `SHA256SUMS.txt` 核对校验值。首版 `v0.1.0-beta.1` 使用旧名称，仅包含 Windows x64 与 Mac Apple Silicon。

| 平台 | 下载文件 |
|---|---|
| Windows · Intel / AMD 64 位 | `TwinDesk-<版本>-x64.exe` |
| Windows · ARM64 | `TwinDesk-<版本>-arm64.exe` |
| macOS 13+ · Apple Silicon | `TwinDesk-<版本>-macOS-arm64.zip` |
| macOS 13+ · Intel | `TwinDesk-<版本>-macOS-x64.zip` |
| Linux · x86_64 | `TwinDesk-<版本>-Linux-x64.tar.gz` |
| Linux · aarch64 | `TwinDesk-<版本>-Linux-arm64.tar.gz` |

Linux 包以 Ubuntu 24.04 桌面为基线。解压到空目录并保留 `helpers/`，以普通用户运行 `./TwinDesk/TwinDesk`；建议使用 X11。Wayland 优先使用合成器提供的数据控制协议，不支持时尝试 XWayland 剪贴板桥接。没有可用的 X11 服务时，仍可从「文件共享」发送文件。

Windows 新安装默认使用 `%ProgramFiles%\TwinDesk`。程序名、开始菜单快捷方式与登录启动项均为 `TwinDesk`。安装和升级向导默认简体中文，首屏可选择 English。安装完成页默认勾选「启动 TwinDesk」（英文为 Launch TwinDesk），点击完成即可打开应用。静默安装不会自动启动。升级沿用已登记的安装目录、卸载记录和已有启动项名称，保留 Windows 的启动项禁用状态。

**Windows 升级时直接运行新版安装包。** 从 `0.1.0-beta.6` 起，安装向导可在已登记的原目录内升级 `TwinDesk.exe`。即使旧应用提示先移除登录服务，也可打开下载位置，直接运行新包。在本机批准 Windows 管理员提示并确认安装。向导核对服务归属和状态后，会暂时停止正在运行的主服务，远程键鼠会短暂中断。自检通过后，向导会尝试恢复原先运行的主服务，保留配对、授权与启动类型。

新版应用也支持在「通用 → 软件更新」下载并校验后选择「安装并退出」。目标为 Beta.6 或更高版本时，主连接空闲、键鼠已切回本机就无需手动断开主连接。请先结束传输、影音共享和配对等任务，关闭额外连接。应用退出时会通知对端，重新启动后按原设置尝试重连。静默升级、回退到 Beta.6 之前的版本和卸载仍有服务限制，详见[安装与回退](docs/06-build/03-updates.md)。

Beta 供开发验收：Windows 安装包未签名，macOS 应用为临时（ad-hoc）签名且未公证。双机互通、登录屏幕交接、Touch ID 与性能实测的进展见[迭代台账](docs/08-progress/04-iteration-ledger.md)。

### 2、移动端测试包

[![移动端构建](https://github.com/xjfyt/TwinDesk-Rust/actions/workflows/mobile.yml/badge.svg?branch=rust)](https://github.com/xjfyt/TwinDesk-Rust/actions/workflows/mobile.yml)

在 [Releases](https://github.com/xjfyt/TwinDesk-Rust/releases) 选择 **TwinDesk Mobile**。移动端单独编译上游 3.3.5 原生客户端，版本号与桌面 Beta 独立。

| 系统 | 选择与安装 |
| --- | --- |
| Android 10+ | 推荐 `Android-standard.apk` 结尾的包。需要通知读取、短信或无障碍服务时，选同一轮的 `Android-full.apk`。 |
| iPhone / iPad 16+ | 下载 `iOS-unsigned.ipa` 结尾的包，自行签名后安装。 |

Android 两包同包名，使用本轮临时签名。其他轮次或上游的安装可能无法覆盖，卸载会清除本地数据。移动端仍指向上游更新渠道，请从本仓库获取测试包。参见[移动端构建说明](docs/06-build/01-local-build.md)。

[手机连接](docs/04-modules/02-link.md)使用主配对。已配对另一台电脑时，建议换用独立测试配置或其他电脑，以免需要重新配对。

## 五、从源码构建与运行

安装 rustup 与对应平台工具链；键鼠共享、跨屏拖放和自定义文件快捷键还需先构建[原生助手](docs/06-build/02-native-helper.md)。以下命令均在仓库根目录执行，依赖、SDK 与打包细节见[本地构建](docs/06-build/01-local-build.md)。

### 1、macOS

```sh
./scripts/build-helper.sh
cargo run --locked
```

### 2、Windows

```powershell
.\scripts\build-helper.ps1
cargo run --locked
.\scripts\package-windows.ps1
```

Windows 可执行文件在编译期由 `crates/desktop/build.rs` 嵌入浅色 TwinDesk 图标，打包脚本从 `crates/desktop/assets/` 读取应用图标。x64 与 ARM64 安装包均包含[登录与 UAC](docs/04-modules/05-professional.md)组件。首次安装不会自动启用服务。

### 3、Linux

按[本地构建](docs/06-build/01-local-build.md)安装系统依赖后，在目标架构主机上执行：

```sh
sh scripts/build-helper.sh
cargo run --locked
sh scripts/package-linux.sh
```

## 六、快速上手

### 1、配对

1. 确认两台电脑处于同一局域网，并在两端打开「连接」。
2. 在一端点击附近设备旁的「连接」，另一台保持等待；若广播不可达，改为输入对方的 IPv4 地址（可带 `:端口`，如 `192.168.1.8:47800`）。
3. 核对两端显示的六位配对码一致后，分别点击「数字相同」；不一致或未发起操作时点「拒绝」。

### 2、连接后的默认状态

新配置默认开启双向键鼠、双向文件收发、跨屏拖放与剪贴板同步（Linux 跨屏拖放默认关闭）。默认 Mac 在左、Windows 在右，若实际摆放不同，请在两端「鼠标」中调整对方方位；边角、修饰键与紧急停止组合键也在「鼠标」「键盘」页设置。完整操作与限制见[首次连接](docs/02-getting-started/01-first-connection.md)与[桌面操作与限制](docs/11-hosts/01-desktop/01-overview.md)。

### 3、常用操作与开关

- **剪贴板**：复制文本或图片后按立即或切屏策略同步，在对方系统直接粘贴；在「剪贴板」页可关闭发送 / 接收方向，并管理最近记录与隐私过滤。Linux 剪贴板的格式与限制见[系统剪贴板](docs/04-modules/04-sharing.md)。
- **文件与拖放**：在「文件共享」选择文件、查看进度或暂停 / 继续；Windows 与 macOS 可直接拖文件越屏，也可以直接使用系统复制粘贴。开启「使用自定义文件快捷键」后可按 `Ctrl+Alt+C` / `Ctrl+Alt+V` 发送与粘贴文件。
- **共享文件夹与通知**：在「共享文件夹」添加只读共享或双向同步目录，在「通知」页按应用授权转发；通知转发默认关闭。
- **设备状态与授权**：在「概览」查看对方系统、电源与音量状态，或逐项开启音量调节、锁屏 / 息屏 / 睡眠与网络唤醒授权；这些操作默认关闭。
- **返回与紧急停止**：控制中双击返回键（默认右 Alt，Mac 为右 Option）返回本机；紧急停止默认 Windows 为 `Ctrl+Alt+Win+Esc`、macOS 为 `Control+Option+Command+Esc`，触发后鼠标与键盘共享关闭，需重新开启。

## 七、文档、开发与许可

- [文档中心](docs/README.md)：按架构、模块、配置、构建与进度组织的完整文档入口。
- 开发约定、工程边界与提交规范见 [AGENTS.md](AGENTS.md)：主分支为 `rust`，提交说明使用中文并包含「原因、事项、关联、改动、验证」，文档改动需通过 `node scripts/check-docs.mjs`；事项进度与待验证项见[迭代台账](docs/08-progress/04-iteration-ledger.md)。
- 本项目按 [GNU GPL v3](LICENSE) 授权。协议定义、控制图标与原生助手的部分实现改写自上游 TwinDesk 3.3.5，版权归上游作者与贡献者（inukaasith、Erdoğan Yeşil 及 contributors）所有；Windows 与 macOS 原生助手还包含源自 Beamer（Kalkman Code，GPL-3.0）的适配部分，详见 [NOTICE](NOTICE) 及各助手源码声明。分发时请保留相应许可与源码声明。
