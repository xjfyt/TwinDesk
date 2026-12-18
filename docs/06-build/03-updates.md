# TwinDesk Beta 更新与回退

> **对应代码** — `crates/desktop/src/updates.rs`、`crates/desktop/src/updates/release.rs`、`crates/desktop/src/updates/transfer.rs`、`crates/runtime/src/settings.rs`、`scripts/desktop-beta.py`
>
> **维护提示** — 变更发布仓库、版本规则、包名、下载限制或签名方式时同步更新本文
> **最后验证** — 2026-12-18（TD-020，核对下载与安装自检逻辑，未实测覆盖安装）

## 一、检查与下载

在「通用 → 软件更新」查看当前版本，点击「检查更新」。本机 `settings.json` 的 `autoUpdate` 默认关闭。开启后立即检查，之后每次启动时和运行期间每 12 小时检查一次。关闭开关会取消自动检查，手动下载可单独取消。另有默认关闭的 `autoDownload`。启用后自动检查发现匹配的新版就会下载并校验，关闭任一开关取消后台自动下载，手动任务独立控制。不会自动运行安装包。自动检查只读取公开发布信息，不发送配对信息、剪贴板或用户文件。

1. 发现适用的新版本后，点击「后台下载」。可离开设置页继续工作，返回查看进度。「取消」可中止检查或下载；退出应用也会中止任务。
2. 核验通过后，点击「打开下载位置」，在系统下载目录的 `TwinDesk` 子目录中定位安装包。Windows 可选择「安装并退出」，其他平台按下文手动替换。
3. 如需回退，点击「下载旧版」，获取低于本机版本的最近可用包。如未列出目标版本，可从 [GitHub 发布记录](https://github.com/xjfyt/TwinDesk-Rust/releases) 选择，并与**同一条发布**的 `SHA256SUMS.txt` 核对。

## 二、手动安装或回退

当前 Beta 尚无发行签名和公证。SHA-256 可检查文件是否与清单一致，不能证明发布者身份。确认仓库、版本和架构后再手动安装。升级前保留可用的旧版包；回退只替换程序，不会恢复旧配置。

- **Windows**：若启用了[登录与 UAC](../04-modules/05-professional.md)，先在本机关闭并移除服务。断开主连接并关闭额外连接，选择「安装并退出」。应用在后台重新校验文件，校验和启动期间保持只读文件句柄，启动系统向导成功后才退出。取消系统提示会保留安装包。安装完成页可重新启动，登录服务需要本机按需启用。也可从通知区域退出再手动运行安装包。若升级后实际使用中才出现异常，请手动重新安装旧版。
- **macOS**：从菜单栏退出 TwinDesk，解压所选 ZIP，仅替换同一项目的旧应用。若「应用程序」内已有原版 `TwinDesk.app`，请将本项目放入单独子目录。旧版名为 `TwinDesk Rust.app`，升级或回退时请移走被替换的版本。重新启动，核对版本和系统授权。
- **Linux**：退出程序，把对应架构的 tar.gz 解压到新目录。保留 `helpers/`，运行 `./TwinDesk/TwinDesk`。回退时切换整个程序目录。

从浏览器自行下载时，可用 PowerShell 的 `Get-FileHash -Algorithm SHA256 "文件路径"`、macOS 的 `shasum -a 256 "文件路径"` 或 Linux 的 `sha256sum "文件路径"` 核对清单中同名文件的摘要。

### 1、Windows 覆盖安装自检

已登记的安装目录包含旧版主程序时，安装器先备份清单内程序文件至新建的 `.twindesk-upgrade` 并核对摘要。已有同名目录时停止覆盖。写入后先核对主程序 SHA-256，再用 [ExecAsOriginalUser](https://jrsoftware.org/inno-setup/documentation/topic_isxfunc_execasoriginaluser.htm) 启动 `--check-install`，核对应用版本、七个组件的 PE 文件头（含虚拟显示驱动安装助手）和隐藏窗口初始化。静默安装略过窗口检查。探测过程不加载用户配置，不连接设备，不启动助手。

升级中止或自检失败时，安装器会在[退出事件](https://jrsoftware.org/inno-setup/documentation/topic_scriptevents.htm)尝试按摘要恢复旧文件。自检失败不自动启动应用，安装完成路径返回错误码 11。恢复失败请保留备份并重新安装旧版。此机制不恢复注册表、快捷方式、卸载元数据或用户配置，不覆盖断电、强杀安装器或日后运行崩溃。首次安装没有旧版可恢复。

## 三、发布匹配与下载边界

[移动端构建](01-local-build.md)使用独立的 `mobile-v` 标签，桌面端检查更新和回退时都会跳过。

读取 [GitHub Releases 列表](https://api.github.com/repos/xjfyt/TwinDesk-Rust/releases?per_page=30) 的前 30 条，仅接受非草稿的预发布 `v主.次.修订-beta.正整数`。按四段数字比较，当前版本取 `TWINDESK_BUILD_VERSION`，本地构建回退到 Cargo 包版本。只匹配当前应用的编译目标：

| 平台 | 包名 |
| --- | --- |
| Windows x64 | `TwinDesk-<version>-x64.exe` |
| Windows ARM64 | `TwinDesk-<version>-arm64.exe` |
| macOS Apple Silicon | `TwinDesk-<version>-macOS-arm64.zip` |
| macOS Intel | `TwinDesk-<version>-macOS-x64.zip` |
| Linux x64 | `TwinDesk-<version>-Linux-x64.tar.gz` |
| Linux ARM64 | `TwinDesk-<version>-Linux-arm64.tar.gz` |

仅 `0.1.0-beta.1` 兼容 `TwinDesk-Rust-` 旧前缀。缺少匹配包或清单时不提供该版本下载。下载地址由固定仓库 `https://github.com/xjfyt/TwinDesk-Rust/releases/download/`、规范标签及本机生成的文件名组成，不采用发布内容中的链接或路径。仅安装包和清单允许一次 HTTPS 跳转，目标限于 `release-assets.githubusercontent.com` 或 `objects.githubusercontent.com`。

检查限时 30 秒，下载含清单限时 10 分钟，单次建立请求至收到响应头、等待读取下一帧均限时 20 秒。发布列表上限 4 MiB，清单 64 KiB，安装包 512 MiB。下载写入同目录随机 `.part` 临时文件，按发布大小和清单中唯一同名 SHA-256 核验；GitHub 提供包摘要时还要求它与清单一致。核验成功后才保留正式文件，不覆盖已有文件。

## 四、失败与重试

网络超时或连接中断时检查网络后重试；GitHub 限流时稍后重试。同名文件大小、摘要均吻合时直接复用，否则先移走该文件。出现大小、摘要不符或资源失效时，重新检查更新以刷新发布信息；仍有异常时停止安装。取消、下载失败或核验失败会清理本次临时文件，重试从头下载。

在仓库根目录执行以下离线语义测试，覆盖版本与架构选择、旧包回退、清单匹配、跳转限制、取消和临时文件处理。在线核对时，首次读取清单超时，重试后成功匹配 `TwinDesk-Rust-0.1.0-beta.1-macOS-arm64.zip` 的清单记录。六种包的实际下载、升级与回退需分别在目标系统验收。

```sh
cargo test --locked --offline -p twindesk-desktop updates::
```
