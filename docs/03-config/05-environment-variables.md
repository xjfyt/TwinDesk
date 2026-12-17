# 环境变量与数据目录

> **对应代码** — `crates/runtime/src/settings.rs`、`crates/runtime/src/lib.rs`、`crates/session/src/discovery.rs`
>
> **维护提示** — 环境变量、存储位置、默认值和接收权限变化时更新
> **最后验证** — 2026-12-17（源码核对）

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

默认目录为 macOS `~/Library/Application Support/TwinDesk-Rust`、Windows `%LOCALAPPDATA%\TwinDesk-Rust`。`desktop.lock` 防止重复打开同一配置。`settings.json` 通过同目录临时文件落盘后替换。配置损坏会提示错误，不自动打开权限。

新配置默认开启双向鼠标控制、键盘跟随、文件发送、接收与跨屏拖放，仅在认证后启动共享。文件接收位置默认在「下载」目录下的 `TwinDesk`，找不到下载目录时回退到用户主目录的 `TwinDesk`。两者都不可用时，先关闭文件接收，待用户选择绝对路径。剪贴板默认关闭。

已保存的开关优先。「连接 → 一键开启」只启用上述共享方向，不重置目录、屏幕位置、速度、键位或剪贴板策略。删除配对与清空用户收到的文件是独立操作。

「文件共享 → 设置 → 使用系统文件快捷键」对应 `fileShortcuts`，默认关闭。快捷键依赖剪贴板和相应文件方向；[使用方法](../04-modules/04-sharing.md)。

`keepRunning`、`gestures`、`inputSource`、`saveHistory` 默认开启，`touchId` 默认关闭。`transfers.json` 保存最近 50 条完成记录，关闭记录时删除。Mac 的 `touch-id.json` 只记录已登记的设备与密钥标识，随附助手把硬件密钥封装保存在应用支持目录的 `TwinDesk-Rust/unlock/`。

登录时启动由系统管理，默认不注册。macOS 13+ 使用已打包应用的 `SMAppService`；Windows 使用当前账户的 `Run` 项，以 `--login` 启动并在托盘就绪后隐藏窗口。可在「通用」撤销，若系统阻止则按页面提示处理。

Windows [登录与 UAC](../04-modules/05-professional.md) 的服务状态来自系统。设置了 `TWINDESK_HELPER` 或 `TWINDESK_PROFILE` 时仅使用普通模式。服务自身的系统目录为 `%ProgramData%\TwinDesk`，与上游同名服务共用。
