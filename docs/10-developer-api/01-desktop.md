# 桌面命令与事件

> **对应代码** — `crates/runtime/src/lib.rs`、`crates/runtime/src/active.rs`、`crates/desktop/src/main.rs`
>
> **维护提示** — 命令、权限、取消语义或视图字段变化时更新
> **最后验证** — 2026-12-17（接口核对）

## 一、进程内命令

`Runtime::submit` 只表示命令进入队列。同步失败立即返回错误，实际连接、保存、传输结果由 `View` 反馈。

| 命令 | 语义 |
|---|---|
| `Refresh`、`Connect` | 请求再次广播发现、连接指定 IPv4 地址和端口 |
| `Confirm`、`Cancel` | 确认当前展示的配对码、取消进行中的协商 |
| `Disconnect`、`Forget` | 断开当前会话、移除本地保存的配对 |
| `Save` | 验证并保存完整设置，通知受影响的工作线程 |
| `Professional(operation)` | Windows 本地窗口查询、启用已登录模式、授权登录屏幕或关闭服务；更改时需断开设备，`professional` 返回服务状态，`via_service` 表示实际输入通道 |
| `Act(session, action)` | 仅接受当前会话的 `Send`、`Copy`、`CopyFiles`、`PasteFiles`、`PasteTo`、`PauseFiles(bool)`、`CancelFiles`、`Home` 和平台专用 `TouchId` / `DeclineTouchId` / `ManageTouchId` |
| `ClearHistory` | 清空本机完成记录，保留用户文件 |

## 二、状态通知

`updates` 只表示快照发生变化。读取 `snapshot()` 获得当前连接、已保存的设备、本机地址、发现列表、功能开关和最近状态。`paste` 只携带本地生成的一次性标识和文件数。断开使当前动作失效。`shutdown()` 关闭命令入口，返回供退出路径等待的线程句柄。业务队列与窗口刷新分离。

`can_drag_to_peer` 表示本机允许发送拖动且已收到对方的允许拖入通知，系统助手和权限仍需就绪。`last_received` 仅保存当前会话最近一次普通文件接收成功后的本机路径，断开连接时清空。

`save_revision` 在每次保存成功或失败时递增，供窗口确认请求是否处理完毕。`sending` 与 `paused` 表示发送队列状态；`PauseFiles(true)` 暂停、`PauseFiles(false)` 继续。`CancelFiles` 作用于双向文件、粘贴和拖放。断开和服务异常会清除会话临时状态。

`transport` 展示连接与快速通道协商能力。`progress` 的两个槽位依次表示发送、接收方向的进度文字与完成比例，`history` 只含确认完成记录。`PasteTo` 的目录来自本机前台查询，绑定本次粘贴令牌。`unlock` 仅向窗口提供操作提示、请求标识及可用性。会话退出后清空挑战状态。
