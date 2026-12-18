# 桌面命令与事件

> **对应代码** — `crates/runtime/src/lib.rs`、`crates/runtime/src/active.rs`、`crates/desktop/src/main.rs`
>
> **维护提示** — 命令、权限、取消语义或视图字段变化时更新
> **最后验证** — 2026-12-18（接口核对）

## 一、进程内命令

主窗口的 `Runtime::start()` 使用主配置。可另外启动一个 `Runtime::start_file_peer()`，界面通过独立的命令队列、会话代次和配对码管理它。支持文件发送、暂停、继续、取消和待机键鼠。该连接收到的媒体、设备、输入、剪贴板请求不会进入主会话。

主连接通过 `select_input_target(session, Some((&peer, peer_session, side)))` 切换，传 `None` 收回。两条连接均检查会话代次。主连接的 `View.alternate_input` 表示已让出助手，目标连接的同名字段表示已获得授权。两者均不代表对端已接受接管。恢复主连接前等待目标释放助手。拒绝、断线或会话变化会使旧授权失效。

`arm_input_edge(session, Some((&peer, peer_session, side)))` 开启当前连接的第二个触边方向，传 `None` 关闭。`View.controls.extra_available` 表示本机助手和屏幕布局支持，`View.edge_enabled` 表示已登记触边方向。目标会话结束时撤销登记。`WatchTarget`、`AcquireTarget` 与 `input::Handoff` 只在本机线程间传递，额外连接不持有主连接的永久授权。

`View.controls` 显示键鼠锁定、拓扑和可用操作，`View.media` 仅携带本次会话的媒体状态和最新画面。链接接续使用 `Handoff(Some(url))` 主动请求，`Handoff(None)` 清除提示。`device.handoff` 只生成待确认项。

`Runtime::submit` 只表示命令进入队列。同步失败立即返回错误，实际连接、保存、传输结果由 `View` 反馈。

| 命令 | 语义 |
|---|---|
| `Refresh`、`Connect` | 请求再次广播发现、连接指定 IPv4 地址和端口 |
| `Confirm`、`Cancel` | 确认当前展示的配对码、取消进行中的协商 |
| `Disconnect`、`Forget` | 断开当前会话、移除本地保存的配对 |
| `Save(session, Box<Preferences>)` | 校验会话代次和原授权身份，持久化后通知工作线程。目录和设备授权要求输入归属本机 |
| `Professional(operation)` | Windows 本地窗口查询、启用已登录模式、授权登录屏幕或关闭服务；更改需本机控制，运行时先断开连接或取消配对，超时撤销本次请求，`professional` 返回服务状态，`via_service` 表示实际输入通道 |
| `Act(session, action)` | 仅接受当前会话的 `Send`、`Copy`、`CopyFiles`、`PasteFiles`、`PasteTo`、`PasteIntoApp`、`PauseFiles(bool)`、`CancelFiles`、`Home`、`Recent`、`Folders`、`Input`、`Media`、`Handoff`、`Device` 和平台专用 `TouchId` / `DeclineTouchId` / `ManageTouchId` |
| `ClearHistory` | 清空本机完成记录，保留用户文件 |

## 二、状态通知

Windows 的 `Recall(id, sequence, receipt)` 仅供快捷历史面板请求在本机私有写入后取得新序号。目标窗口由本机界面保存，序号、会话、焦点或输入归属不符时不注入粘贴。

`device.status_received` 表示已收到首个设备状态帧。系统文件同步独立于显式 `paste` 令牌。运行时记录本机剪贴板序号，文件线程提交整批路径后，剪贴板线程核对序号和批次有效性再写入。暂存路径不进入 `last_received`。

`updates` 只表示快照发生变化。读取 `snapshot()` 获得当前连接、已保存的设备、本机地址、发现列表、功能开关和最近状态。`paste` 只携带本地生成的一次性标识和文件数。断开使当前动作失效。`shutdown()` 关闭命令入口，返回供退出路径等待的线程句柄。业务队列与窗口刷新分离。

`can_drag_to_peer` 表示本机允许发送拖动且已收到对方的允许拖入通知，系统助手和权限仍需就绪。`last_received` 仅保存当前会话最近一次普通文件接收成功后的本机路径，断开连接时清空。

`save_revision` 在每次保存成功或失败时递增，供窗口确认请求是否处理完毕。`sending` 与 `paused` 表示发送队列状态；`PauseFiles(true)` 暂停、`PauseFiles(false)` 继续。`CancelFiles` 作用于双向文件、粘贴、目录传输和拖放。断开和服务异常会清除会话临时状态。

`pairing_loaded` 区分配对尚未读取与本机没有配对。`stats` 提供延迟、速率和通道计数。`device`、`folders`、`recent` 分别提供设备与通知、目录操作、剪贴板历史的会话快照。`PasteIntoApp(token, directory, receipt)` 的回执仅供本机使用：整批校验成功后返回一次路径列表，取消或失败直接关闭通道。界面不通过 `last_received` 推断批次完成。

`transport` 展示连接与快速通道协商能力。`progress` 的两个槽位依次表示发送、接收方向的 `Progress` 和完成比例；窗口根据文件名、字节数、总量和速率按当前语言显示进度与剩余时间。`history` 只含确认完成记录。`PasteTo` 的目录来自本机前台查询，绑定本次粘贴令牌。`unlock` 仅向窗口提供操作提示、请求标识及可用性。会话退出后清空挑战状态。
