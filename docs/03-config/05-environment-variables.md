# 环境变量与数据目录

> **对应代码** — `crates/runtime/src/settings.rs`、`crates/runtime/src/lib.rs`、`crates/session/src/discovery.rs`
>
> **维护提示** — 环境变量、存储位置、默认值和接收权限变化时更新
> **最后验证** — 2026-12-18（源码核对）

## 一、启动参数

启动前在当前进程环境配置，默认值适用于局域网一对一连接。

| 名称 | 默认 | 用途 |
|---|---|---|
| `TWINDESK_PROFILE` | 系统本地数据目录下的 `TwinDesk-Rust` | 绝对路径，隔离身份、配对和设置 |
| `TWINDESK_NAME` | 主机名 | 对外广播的显示名称 |
| `TWINDESK_PORT` | `47800` | WSS 监听端口，手工拨号未填写端口时使用 47800 |
| `TWINDESK_DISCOVERY_PORT` | `47801` | UDP 广播、发现和响应，两端须一致 |
| `TWINDESK_HELPER` | 可执行文件同级 `helpers/`，开发构建回退到 `target/helpers/` | 本地助手的绝对路径 |

## 二、持久化

默认目录为 macOS `~/Library/Application Support/TwinDesk-Rust`、Windows `%LOCALAPPDATA%\TwinDesk-Rust`、Linux `$XDG_DATA_HOME/TwinDesk-Rust`（通常是 `~/.local/share/TwinDesk-Rust`）。`desktop.lock` 防止重复打开同一配置。`settings.json` 通过同目录临时文件落盘后替换。配置损坏会提示错误，不自动打开权限。

新配置默认开启双向鼠标控制、键盘跟随、文件收发、跨屏拖放、双向剪贴板与图片同步，以及系统剪贴板文件同步，仅在认证后启动共享。Windows 和 macOS 可通过系统快捷键或右键菜单复制粘贴文件。Linux 支持原生 Wayland 或 X11 剪贴板和文件管理器复制。跨屏拖放仅限 X11，默认关闭，需单独开启。Linux 暂不提供自定义文件快捷键。文件接收位置默认在「下载」目录下的 `TwinDesk`，找不到下载目录时回退到用户主目录的 `TwinDesk`。两者都不可用时，先关闭文件接收，待用户选择绝对路径。

新增 `historyShortcut`、`device.sendPreview`、`device.receivePreview`、`device.quiet`、`device.priorityOnly` 和 `device.receiveLinks`，缺省均关闭。`autoDownload` 默认关闭，仅在 `autoUpdate` 开启后自动下载新版。`companionSide` 保存额外电脑方位，默认右侧。额外连接使用 `file-peer/` 独立身份与配对记录，只在本机点击「添加电脑」时启动，不继承主连接的授权。暂存架只在内存保留本机路径，退出清空。

新配置的 `device.shareStatus`（共享本机系统、电源和音量状态）默认开启，对方可在「概览」查看只读状态；`allowAudio`、`allowPower`、`shareWake`、通知发送与接收仍默认关闭，查看状态不会授予操作权限。

升级保留所有显式开关。新配置的 `fileClipboard` 默认为开启，已有配置缺少该项时默认关闭，避免在升级后自动发送普通文件复制。可在两端「文件共享 → 设置」手动开启。

已保存的开关优先。「连接 → 一键开启」只启用双向键鼠、文件收发与支持的跨屏拖放，不重置目录、屏幕位置、速度、键位或剪贴板策略。删除配对与清空用户收到的文件是独立操作。

`theme` 默认跟随系统（0），也可选浅色（1）、深色（2）。`simpleStyle` 默认关闭，使用玻璃风格；`accent` 默认跟随系统（13），0–12 为固定颜色。`language` 默认简体中文（0），英语为 1。`setupComplete` 记录首次引导是否已完成。

`autoReconnect` 默认开启，仅使用已配对设备的凭据。`autoUpdate` 默认关闭，开启后在启动及每 12 小时[检查 Beta](../06-build/03-updates.md)，由用户选择下载。`recent` 默认在内存保留 20 条已同步内容，`recent.save` 默认关闭；[加密保留与清理规则](../04-modules/04-sharing.md)。

`sharingPeer` 将 `folders` 和 `device` 的本机授权绑定到配对身份。默认不授予目录访问、远程操作或通知转发；`device.shareStatus` 仅共享只读状态。重新确认配对、遗忘或更换设备会清除目录、远程操作与通知授权，并保留本机只读状态开关。

「文件共享 → 设置 → 使用自定义文件快捷键」对应 `fileShortcuts`，默认关闭。快捷键依赖剪贴板和相应文件方向；它是显式入口，系统复制粘贴文件不依赖此开关。使用方法见[剪贴板和文件传输](../04-modules/04-sharing.md)。

`keepRunning`、`gestures`、`inputSource`、`saveHistory` 默认开启，`touchId` 默认关闭。`transfers.json` 保存最近 50 条完成记录，关闭记录时删除。Mac 的 `touch-id.json` 只记录已登记的设备与密钥标识，随附助手把硬件密钥封装保存在应用支持目录的 `TwinDesk-Rust/unlock/`。

登录时启动由系统管理，默认不注册。macOS 13+ 使用已打包应用的 `SMAppService`；Windows 使用当前账户 `Run` 项中的 `TwinDesk` 值，以 `--login` 启动并在托盘就绪后隐藏窗口，升级已有启动项沿用旧值名。可在「通用」撤销，若系统阻止则按页面提示处理。

Windows [登录与 UAC](../04-modules/05-professional.md) 的服务状态来自系统。设置了 `TWINDESK_HELPER` 或 `TWINDESK_PROFILE` 时仅使用普通模式。服务自身的系统目录为 `%ProgramData%\TwinDesk`，与上游同名服务共用。
