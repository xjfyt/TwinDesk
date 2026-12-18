# TwinDesk Beta 更新与回退

> **对应代码** — `crates/desktop/src/updates.rs`、`crates/desktop/src/updates/release.rs`、`crates/desktop/src/updates/transfer.rs`、`crates/desktop/src/updates/install.rs`、`crates/desktop/src/updates/probe.rs`、`crates/runtime/src/settings.rs`、`scripts/windows.iss`、`scripts/UpgradeServices.cs`、`scripts/desktop-beta.py`
>
> **维护提示** — 变更发布仓库、版本规则、包名、下载限制、签名方式或 Windows 服务维护流程时同步更新本文
> **最后验证** — 2026-12-18（TD-052，核对应用内安装条件与安装器流程，未实测覆盖安装或服务恢复）

## 一、检查与下载

在「通用 → 软件更新」查看当前版本，点击「检查更新」。本机 `settings.json` 的 `autoUpdate` 默认关闭。开启后立即检查，之后每次启动时和运行期间每 12 小时检查一次。关闭开关会取消自动检查，手动下载可单独取消。另有默认关闭的 `autoDownload`。启用后自动检查发现匹配的新版就会下载并校验，关闭任一开关取消后台自动下载，手动任务独立控制。不会自动运行安装包。自动检查只读取公开发布信息，不发送配对信息、剪贴板或用户文件。

1. 发现适用的新版本后，点击「后台下载」。可离开设置页继续工作，返回查看进度。「取消」可中止检查或下载；退出应用也会中止任务。
2. 核验通过后，点击「打开下载位置」，在系统下载目录的 `TwinDesk` 子目录中定位安装包。Windows 可选择「安装并退出」，其他平台按下文手动替换。
3. 如需回退，点击「下载旧版」，获取低于本机版本的最近可用包。如未列出目标版本，可从 [GitHub 发布记录](https://github.com/xjfyt/TwinDesk-Rust/releases) 选择，并与**同一条发布**的 `SHA256SUMS.txt` 核对。

## 二、手动安装或回退

当前 Beta 尚无发行签名和公证。SHA-256 可检查文件是否与清单一致，不能证明发布者身份。确认仓库、版本和架构后再手动安装。升级前保留可用的旧版包；回退只替换程序，不会恢复旧配置。

- **Windows** 可直接运行对应架构的新安装包。若旧应用提示先关闭登录服务，请点击「打开下载位置」，直接运行 Beta.6 或更高版本的安装包，按下文完成本机确认。
- **macOS**：从菜单栏退出 TwinDesk，解压所选 ZIP，仅替换同一项目的旧应用。若「应用程序」内已有原版 `TwinDesk.app`，请将本项目放入单独子目录。旧版名为 `TwinDesk Rust.app`，升级或回退时请移走被替换的版本。重新启动，核对版本和系统授权。
- **Linux**：退出程序，把对应架构的 tar.gz 解压到新目录。保留 `helpers/`，运行 `./TwinDesk/TwinDesk`。回退时切换整个程序目录。

从浏览器自行下载时，可用 PowerShell 的 `Get-FileHash -Algorithm SHA256 "文件路径"`、macOS 的 `shasum -a 256 "文件路径"` 或 Linux 的 `sha256sum "文件路径"` 核对清单中同名文件的摘要。

### 1、Windows 保留登录服务升级

[TD-052](../08-progress/04-iteration-ledger.md) 从 **`0.1.0-beta.6` 安装包**起支持保留[登录与 UAC](../04-modules/05-professional.md)服务升级。即使当前安装的是更早版本，只要卸载记录指向本次安装目录、目录内已有 `TwinDesk.exe`，也可以使用新版交互式安装向导。

1. 保存工作，确认能在本机操作。运行安装包，批准 Windows 管理员提示并在向导中确认安装。服务暂停期间远程键鼠会短暂中断，不能依赖远程控制来完成后续操作。
2. 安装器检查主服务 `TwinDeskFullKvm` 与登录节点 `TwinDeskFullKvmNode` 的注册路径和状态。确认属于本次安装且状态允许维护时，自动暂时停止正在运行的主服务。确认主服务、登录节点均已停止并且相关文件已释放后再替换文件。服务注册、授权、配对与启动类型保持不变。
3. 自检成功后，安装器尝试重新启动升级前正在运行的主服务。原本停止的服务保持停止。主服务根据登录状态和原有授权管理节点，安装器不直接启动节点。安装完成后打开 TwinDesk，进入「登录与 UAC」检查服务状态和实际键鼠通道。

**应用内安装**按目标安装包版本判断。目标为 Beta.6 或更高版本时，新版应用允许在主连接空闲、键鼠已切回本机时直接点「安装并退出」。无需先手动断开主连接。请先关闭额外连接，完成或取消配对、解锁请求和影音邀请，停止影音共享，等文件传输、目录同步与服务管理操作结束。暂停中的传输或同步也会阻止安装。

应用会重新核对安装包摘要，在校验和启动期间保持只读文件句柄，启动向导成功后才退出。取消管理员提示会保留下载文件。安装器仍会独立核验服务归属和状态。应用正常退出时会通知对端，双方恢复运行后由原拨号端按[自动重连设置](../04-modules/02-link.md)尝试恢复。若关闭了自动重连，请手动连接。

| 情形 | 处理方式 |
|---|---|
| 目标安装包早于 Beta.6，或旧目录只有 `twindesk-desktop.exe` | 若本安装已注册登录服务，先在旧应用内「关闭并移除服务」，确认移除后退出应用再运行安装包。需要时在安装完成后重新启用。应用内启动 Beta.6 之前的安装包还需先断开主连接。 |
| 静默升级或卸载 | 不自动暂停服务。先移除本安装的登录服务，或在升级时改用新版交互式向导。 |
| 刚登录 Windows，登录节点尚在运行 | 安装器不会强行停止节点。等待它自行退出，再重试安装。 |
| 服务归属不明、状态异常或停止超时 | 不强制停止或删除服务。请在本机登录，等待服务管理操作结束，按向导提示重试。其他应用的同名服务不由本安装包管理。 |
| 程序文件已就绪，但主服务未恢复运行 | 按提示重新启动 Windows，到「登录与 UAC」核对服务和通道状态。 |

### 2、Windows 覆盖安装自检与失败恢复

已登记的安装目录包含旧版主程序时，安装器先备份清单内程序文件至新建的 `.twindesk-upgrade` 并核对摘要。已有同名目录时停止覆盖。写入后先核对主程序 SHA-256，再用 [ExecAsOriginalUser](https://jrsoftware.org/inno-setup/documentation/topic_isxfunc_execasoriginaluser.htm) 启动 `--check-install`，核对应用版本、七个组件的 PE 文件头（含虚拟显示驱动安装助手）和隐藏窗口初始化。静默安装略过窗口检查。探测过程不加载用户配置，不连接设备，不启动助手。

升级取消、中止或自检失败时，安装器会在[退出事件](https://jrsoftware.org/inno-setup/documentation/topic_scriptevents.htm)尝试按摘要恢复已备份的旧文件。若本次升级暂停了主服务，只有旧程序文件完整时才尝试恢复运行。无法完整恢复文件时不启动服务，请保留备份，按向导提示修复安装。自检失败不自动启动桌面应用，安装完成路径返回错误码 11。

程序文件恢复不包括注册表、快捷方式、卸载元数据或用户配置，不能保证处理断电或强行终止安装器的情况。首次安装没有旧版本可恢复。若自检通过后实际使用中才出现异常，请按目标安装包版本的限制手动回退。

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
