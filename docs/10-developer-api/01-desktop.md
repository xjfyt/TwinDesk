# 桌面命令与事件

> **对应代码** — `crates/runtime/src/lib.rs`、`crates/runtime/src/active.rs`、`crates/desktop/src/main.rs`
>
> **维护提示** — 命令、权限、取消语义或视图字段变化时更新
> **最后验证** — 2026-12-27（TD-199、TD-203、TD-205 索引状态、诊断字段和快照复核，macOS ARM64 工作区测试通过。既往验证见[迭代台账](../08-progress/04-iteration-ledger.md)）

## 一、进程内命令

`Runtime::snapshot()` 返回的 `View.settings` 为 `Arc<Preferences>`。渲染直接读取，修改时先复制底层偏好再提交 `Save`。概览关闭剪贴板和通知发送仅更改 `send_clip`、`device.send_notifications`。

TD-115　桌面后台调用 `link::usb::ports()`，本机选择端口、角色和波特率后提交 `Command::Usb`。`View.usb_opening` 表示串口正在打开或握手，此时可用 `Command::Cancel` 结束。`Event::Connected.usb` 为真时主会话不协商 UDP 和 HTTPS。USB 不写入上次 IP 字段。上次成功的串口登录记录 `last_usb`，用于阻止启动时自动按网络路径重拨。

TD-114　`Preferences.direct_only` 对应配置项 `directOnly`，旧配置默认为关闭。主连接空闲时通过 `Save` 切换并触发刷新。切换时停止旧拨号计划，清除旧候选，并丢弃旧模式的待处理握手。`View.direct_adapters` 只在本机展示链路本地 IPv4 与网卡名，复制地址时仅取地址与可选端口。`link::Event::Connected.direct` 在双方均使用链路本地 IPv4 时返回本机地址，供 `View.transport` 展示，不写入诊断摘要。

主窗口的 `Runtime::start()` 使用主配置。可另外启动一个 `Runtime::start_file_peer()`，界面通过独立的命令队列、会话代次和配对码管理它。支持文件发送、暂停、继续、取消和待机键鼠。该连接收到的媒体、设备、输入、剪贴板请求不会进入主会话。

`Command::Phone(epoch, action)` 使用独立的 `View.phone.session`。主窗口可提交 `Invite(id, addr)`、`Confirm(code)`、`Close`、`Forget`、`Send(paths)`、`Pause(on)`、`CancelFiles`、`Gallery(revision, GalleryAction)`、`Browse(revision, BrowseAction)`、`Backup(revision, BackupAction)`。两个浏览器互斥，分别核对 `View.phone.gallery.revision` 和 `View.phone.browser.revision`。`Import(selection)` 使用当前页的 8 个布尔位，所选原件和文件通过普通文件通道接收。开始邀请和结束监听都会变更代次，过期命令无效。仅主运行时接受手机操作，副连接不能发起手机邀请。`View.phone.active` 覆盖等待回拨、配对和在线阶段，应用内安装需要先关闭该连接。

`View.phone.backup.revision` 对应手动相簿任务的 `Albums`、`Previous`、`Next`、`Start(index)` 与 `Stop`。文件线程的 `Event::Done(PathBuf, Option<String>)` 在校验完成后返回本机路径和可选批次，批次仅用于匹配请求。

`Runtime::control_tablet`（TD-129、TD-130）同时校验主会话和目标实例。传入 `TabletControl::Take` 请求正向接管，传入 `TabletControl::AllowRemote` 允许平板前台遥控本机。额外运行时的 `View.tablet_ready`、`tablet_reason`、`tablet_keyboard` 表示平板接收输入的条件，`tablet_reverse` 表示本次已允许反向控制。两者均独立于触边授权。具体交互见[键鼠](../04-modules/03-input.md)。

主连接通过 `select_input_target(session, Some((&peer, peer_session, side)))` 切换，传 `None` 收回。两条连接均检查会话代次。主连接的 `View.alternate_input` 表示已让出助手，目标连接的同名字段表示已获得授权。两者均不代表对端已接受接管。恢复主连接前等待目标释放助手。拒绝、断线或会话变化会使旧授权失效。

`arm_input_edge(session, Some((&peer, peer_session, side)))` 开启当前连接的第二个触边方向，传 `None` 关闭。`View.controls.extra_available` 表示本机助手和屏幕布局支持，`View.edge_enabled` 表示已登记触边方向。目标会话结束时撤销登记。`arm_peer_shortcut` 启用快捷键互切，已有同一目标授权时可用 `arm_peer_through` 再启用快速穿屏。对应状态为 `peer_shortcut`、`peer_through`。`WatchTarget`、`AcquireTarget` 与 `input::Handoff` 只在本机线程间传递，额外连接不持有主连接的永久授权。

`View.controls` 显示键鼠锁定、拓扑和可用操作，`View.media` 仅携带本次会话的媒体状态和最新画面。本机可调用 `Browser::current_url()` 按次获取地址、用 `device::video_at` 设置时间。两者只改草稿。链接接续使用 `Action::Handoff(device::Handoff)`，通过 `Send(url)` 主动请求，`Dismiss(id)` 忽略单条，`ClearThrough(id)` 清除截至当前编号的待处理项。`device.handoff` 和兼容的 `rz.offer` 只生成待确认项，窗口从 `View.device.links` 读取。

`Runtime::submit` 只表示命令进入队列。同步失败立即返回错误，实际连接、保存、传输结果由 `View` 反馈。

| 命令 | 语义 |
|---|---|
| `Refresh`、`Connect` | 请求再次广播发现、连接指定 IPv4 地址和端口 |
| `Confirm`、`Cancel` | 确认当前展示的配对码、取消进行中的协商 |
| `Disconnect`、`Forget` | 断开当前会话、移除本地保存的配对 |
| `Save(session, Box<Preferences>)` | 校验会话代次和原授权身份，持久化后通知工作线程。目录和设备授权要求输入归属本机 |
| `Professional(operation)` | Windows 本地窗口查询、启用已登录模式、授权登录屏幕或关闭服务；更改需本机控制，运行时先断开连接或取消配对，超时撤销本次请求，`professional` 返回服务状态，`via_service` 表示实际输入通道 |
| `Act(session, action)` | 仅接受当前会话的 `Send`、`Copy`、`CopyFiles`、`PasteFiles`、`PasteTo`、`PasteIntoApp`、`PauseFiles(bool)`、`CancelFiles`、`Home`、`Presentation`、`Recent`、`Folders`、`Input`、`Media`、`Handoff`、`Device` 和平台专用 `TouchId` / `DeclineTouchId` / `ManageTouchId` |
| `Outbox(revision, edit)` | 主配对本机清单。按 `View.outbox.revision` 处理添加、移除、重试和确认清除。编辑完成前 `busy()` 为真。批量移除使用 `RemoveFiles(mask)`，低位对应清单第一项，越界则整批拒绝。发送另走 `Act(session, Send(paths))` |
| `ClearHistory` | 清空本机完成记录，保留用户文件 |

## 二、状态通知

TD-162 的 `View.chat` 是主会话的临时消息快照。普通桌面在既有 `device.hello` 或 Linux 的 `notify.hello` 声明 `tdChat: 1`。普通电脑仅在当前主会话接受 `Action::Chat`，按会话代数和双方本次授权标识复核。`td.chat.ready` 表示开关，`td.chat.text` 承载有界文字，`td.chat.ack` 只确认接收。拥堵时仅重试最新控制状态和累计回执。不得在诊断或持久历史中写入消息正文。

TD-154 的 `View.recent_received` 是本次主连接最近接收文件的本机绝对路径快照，最多 12 项。仅由完成事件生成。不要写入持久历史、日志或网络消息。操作前重新检查会话、接收权限和文件状态。

TD-175 的 `Preferences.clip_targets` 持久化为 `clipTargets`，未设置时沿用旧版策略。选定目标后按主设备、平板各自过滤自动发送，变更时重置剪贴板观察起点。保存成功后通过容量为 1 的通知队列唤醒平板，读取最新设置。

TD-177 的 `View.tablet_active` 包含等待连接的监听，`tablet_connected` 仅在认证成功后置位。两个移动入口在主状态锁内检查另一条连接是否已认证且设备标识不同。两份身份、会话与收发队列分别管理。

TD-171 的 `Preferences.tablet_sharing` 是平板协作的本机限制，持久化为 `tabletSharing`，默认各方向沿用主设置。平板监督线程仅按两者交集生成生效设置。在线变更通过本地 `Request::Save` 送到本次平板工作线程，不重建键鼠或借用主设备的策略。平板剪贴板只将 `peer_accepts` 和 `peer_images` 两个策略字段同步到自己的最近记录视图，不转移正文或记录。桌面总开关变化仍按既有会话失效规则处理。

TD-167 在独立平板连接用 `td.chat.hello` 交换版本 1，另建 `chat::Room`。握手拥堵时先重试能力应答，再发授权状态。桌面路由核对主连接代数、平板进程内通道和本次平板会话，不能仅靠从 1 开始的计数区分设备。平板连接没有本地复制入口。`Runtime::tablet_chat_badge` 只读取活动标志和未读数。

TD-163 的 `tablet_preview::View::request` 返回操作和页面持有的发送端。提交 `Action::TabletPreview` 后，页面销毁或失焦释放发送端，运行时停止预览。仅接受当前请求的递增序号帧。队列拥堵时合并等待发送的确认，撤回无法入队则结束独立连接。TD-164 的 `Action::TabletDeck` 只用于本机允许或撤回，`deck.run` 不携带可执行命令。两者均在平板获得键鼠前清理。

TD-155 的 `Action::TabletPlayback` 只提交给独立平板会话。`tablet_playback::View::action` 捕获当前请求标识和修订号，控制指令须与对端最新状态和支持的操作匹配。`phone.playback.state` 只接受有界元数据，关闭和超时后旧响应无效。

TD-156 的 `phone.pairing_address` 仅供本机展示当前手机文件邀请，进入核码或连接成功时清空。独立平板从自己的视图读取身份和端口，不能回退到主监听。

文件选择时固定目标。主设备和独立手机各自校验会话，额外电脑还通过更新队列的实例身份识别新建运行时。TD-179 和 TD-180 在桌面用 `secondary_pc` 保存仅发送文件的电脑。待交接或活动输入授权都阻止切换角色。额外目标同时校验工作线程、会话与角色变更代次，四个接收方均不得重新路由失效的发送请求。TD-181 的 `SavedFile` 来自本地完成校验并保存的文件，不从远端路径或历史重建。发送时再次检查本地文件身份。TD-199 的 `folders.index_blocked` 表示同步索引尚未保存，双向同步等待恢复。双方仍授权时，`Folders(SyncNow)` 可提前重试写入，成功后重新比对，保留只读挂载。`Media(Audio(codec))` 按当前会话能力切换发送编码，默认 PCM。

`Action::Presentation(minutes)` 在主连接接受 15、30 或 60，0 表示提前结束。用 `View.presentation_until` 读取本机单调时钟截止点。不会修改保存的偏好，重连时不继承。

`Recent(SendSelection(ids))` 在当前会话的历史中按顺序重新查找 1 至 20 条不同的非临时文字。按换行合并后走单次发送，过期、超限或重复编号拒绝整批。`View.recent.image_progress` 提供当前图片的收发方向及进度。

`Recent(SendText(text))` 仅向同时声明接收、队列和只入历史的对端发送文字。原版 `clip.queue` 接收受本机开关限制，只产生临时条目。大于 128 KiB 的离线文字队列和手机目录清单在构建完整 JSON 树之前逐项检查字段、条数和长度，无法使用的列表会被丢弃。

`Recent(Merge(ids))` 只合并当前会话历史里的 2 至 20 条不同文本记录，按所给顺序写入带私有标记的本机剪贴板。

Windows 的 `Recall(id, sequence, receipt)` 仅供快捷历史面板请求在本机私有写入后取得新序号。目标窗口由本机界面保存，序号、会话、焦点或输入归属不符时不注入粘贴。

`device.status_received` 表示已收到首个设备状态帧。系统文件同步独立于显式 `paste` 令牌。运行时记录本机剪贴板序号，文件线程提交整批路径后，剪贴板线程核对序号和批次有效性再写入。暂存路径不进入 `last_received`。

`updates` 只表示快照发生变化。读取 `snapshot()` 获得当前连接、已保存的设备、本机地址、发现列表、功能开关和最近状态。`paste` 只携带本地生成的一次性标识和文件数。断开使当前动作失效。`shutdown()` 关闭命令入口，返回供退出路径等待的线程句柄。业务队列与窗口刷新分离。

`can_drag_to_peer` 表示本机允许发送拖动且已收到对方的允许拖入通知，系统助手和权限仍需就绪。`last_received` 仅保存当前会话最近一次普通文件接收成功后的本机路径，断开连接时清空。

`save_revision` 在每次保存成功或失败时递增，供窗口确认请求是否处理完毕。`sending` 与 `paused` 表示发送队列状态；`PauseFiles(true)` 暂停、`PauseFiles(false)` 继续。`CancelFiles` 作用于双向文件、粘贴、目录传输和拖放。断开和服务异常会清除会话临时状态。

`pairing_loaded` 区分配对尚未读取与本机没有配对。`stats` 提供延迟、速率和通道计数。`device`、`folders`、`recent` 分别提供设备与通知、目录操作、剪贴板历史的会话快照。`PasteIntoApp(token, directory, receipt)` 的回执仅供本机使用：整批校验成功后返回一次路径列表，取消或失败直接关闭通道。界面不通过 `last_received` 推断批次完成。

`transport` 展示连接与快速通道协商能力。`progress` 的两个槽位依次表示发送、接收方向的 `Progress` 和完成比例；窗口根据文件名、字节数、总量和速率按当前语言显示进度与剩余时间。暂停发送或 `Progress::waiting()` 为真时忽略旧速率和预计剩余时间。`history` 只含确认完成记录。`PasteTo` 的目录来自本机前台查询，绑定本次粘贴令牌。`unlock` 仅向窗口提供操作提示、请求标识及可用性。会话退出后清空挑战状态。

## 三、主连接诊断（TD-068、TD-093、TD-203）

TD-203　`Stats.heartbeat_pressure` 是本次心跳观测的档位，`Stats::input_pressure()` 从同期 `input_peak` 计算队列档位。`pressure` 仍为调速器实际使用的综合档位，逐步恢复期间可能高于两项观测值。三个值只在本机传递。界面先检查 `sampled_at`，满 5 秒未更新便将数值标记为上次读数。

`View.stats` 每秒最多更新一次。心跳按本机单调时间计时，`rtt_p50_ms`、`rtt_p95_ms` 取近 60 秒内至多 60 个有效样本的最近秩分位数。`input_peak` 表示本次采样间隔的键鼠发送队列峰值，`input_peak_60s` 保留近一分钟的最高读数，包含界面繁忙时跳过推送的间隔。断开即重置。心跳只代表连接往返耗时，无法测量按键到画面变化的完整延迟。

`jitter_ms` 是相邻心跳往返耗时差绝对值的平滑结果。`pending_ms` 是最早一条未收到回复的心跳已等待的毫秒数，没有待答心跳时为 `None`。`pressure` 由传输层提供，0 表示未限速或尚未测得，1 表示波动，2 表示拥塞。`pressure_secs` 记录本次会话处于波动或拥塞状态的累计秒数，不能据此推算具体文件的传输时长。

TD-113　`View.stats.udp_p50_ms`、`udp_p95_ms` 和 `udp_samples` 来自本端发出的键鼠 UDP 探测及匹配的认证回包。保留最近一分钟内至多 60 个样本，移动期间探测更频繁，统计可能覆盖不足一分钟。乱序回包分别计入，重复回包不重复计入。无有效样本时分位数为空。独立于 WSS 心跳，未新增网络探测。`moves_merged` 表示本机在本次连接的 UDP 接收阶段并入前一步的位移条数，不含助手合并，不能据此推算丢包。诊断摘要仅复制聚合值。

「诊断」顶部按优先级展示一项观察结果。离线时检查监听、配对和发现状态。有新样本时优先显示心跳延迟、本机排队、两者并存或仍在限速的状态。未触发限速时，先看近一分钟队列峰值是否达到 48/64，再看活跃键鼠 UDP 通道的波动（至少 20 个样本且 P95 比 P50 高至少 50 ms）、最近心跳有效时的持续延迟（至少 5 个样本，P50 达到 80 ms）和波动（至少 20 个样本，P95 比 P50 高至少 50 ms），最后检查键鼠与文件通道回退。界面中的排查阈值只影响提示，传输层独立决定何时降速和恢复。

「复制诊断摘要」在点击时重新核对当前页面、连接代数、在线状态与本机控制权限。摘要读取最新快照，仅包含构建版本、操作系统和架构、诊断分类、布尔状态、地址数量、通道代号与数值指标。不会复制地址、设备名称、文件路径、原始错误、剪贴板正文或凭证。复制后适用本机的剪贴板同步设置。

**TD-205　同一帧复用设备状态**　连接页、多设备页和文件页在渲染本帧时为每个额外设备读取一次快照，共享方向与设备卡片借用相同的视图。平板占用键鼠位置时，额外电脑使用仅传文件的位置。配对、传输和诊断摘要操作仍在用户点击后核对实时会话与权限。

**TD-192　按设备读取快照**。主电脑、额外电脑、平板和仅传文件的电脑各自使用所属运行时的 `View.stats`。手机文件连接持续消费独立的 `link::Event::Stats`，只写入 `View.phone.stats`，关闭该连接时清空。主连接重置不清空手机读数。`Stats.sampled_at` 是采样时记录的本机单调时钟，缺失表示尚未采样。设备行复制前复核当前角色、会话和输入归属。额外设备还要匹配工作线程和位置修订号。摘要只读白名单状态和数值。

`View.controls.reported_input` 只描述收到的接收能力。缺少声明保留 `Unknown`，明确关闭、暂停或拒绝键盘会收窄显示范围。平板以本机适配器的 `tablet_reason`、`tablet_ready`、`tablet_keyboard_reported` 和 `tablet_keyboard` 区分能力与旧版兼容默认值。这些诊断字段不授予控制权，不增加对外消息。
