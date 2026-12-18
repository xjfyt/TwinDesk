# 迭代条目台账

> **维护提示** — 立项、交付范围、验证证据和发布状态变化时同步
> **最后验证** — 2026-12-18（TD-044 至 TD-054 构建与轻量验证，待多机实测）

## 一、事项

同一事项内各提交沿用相同编号。实现、验证与发行分别记录。

| 编号 | 事项 | 当前状态 | 计划与证据 |
|---|---|---|---|
| TD-001 | 双平台一对一桌面共享 | 已有 Beta，开发中 | [实施计划](../09-archive/plans/2026-12-17-desktop.md) · [模块](../04-modules/01-overview.md) · [验收矩阵](../05-maintenance/01-coding-standards.md) |
| TD-002 | Windows 登录与 UAC | 已登录模式已接线，后续并入 TD-005 | [实施计划](../09-archive/plans/2026-12-17-professional.md) · [通道与权限](../04-modules/05-professional.md) · [安装包](../06-build/01-local-build.md) |
| TD-003 | 公开构建与开箱共享 | 已公开，首轮两端打包成功 | [首次运行](https://github.com/xjfyt/TwinDesk-Rust/actions/runs/50022379682) · [默认配置](../03-config/05-environment-variables.md) |
| TD-004 | 一对一共享补齐与稳定性复查 | 开发中，待双机验收 | [连接](../04-modules/02-link.md) · [键鼠与拖放](../04-modules/03-input.md) · [剪贴板与传输](../04-modules/04-sharing.md) |
| TD-005 | 六项桌面增强与 Windows 统一安装包 | 双端打包通过，待真机验收 | [常驻与界面](../11-hosts/01-desktop/01-overview.md) · [快速通道](../04-modules/02-link.md) · [文件协作](../04-modules/04-sharing.md) · [登录与 UAC](../04-modules/05-professional.md) |
| TD-006 | 断点撤销复查与双平台 Beta 自动发布 | 已发布并核验下载包 | [构建说明](../06-build/01-local-build.md) · [v0.1.0-beta.1](https://github.com/xjfyt/TwinDesk-Rust/releases/tag/v0.1.0-beta.1) |
| TD-007 | 桌面协作、设置还原与四架构 Beta | 已接入桌面，待四目标构建与双机验收 | [优先级与范围](../09-archive/plans/2026-12-17-desktop-next.md) · [研发摘要](01-changelog.md) · [验收矩阵](../05-maintenance/01-coding-standards.md) |
| TD-008 | Linux 双架构构建 | 已接入 x64 与 ARM64 构建，待六目标 CI 和实机验收 | [本地打包](../06-build/01-local-build.md) · [原生助手](../06-build/02-native-helper.md) · [平台范围](../11-hosts/01-desktop/01-overview.md) |
| TD-009 | 浅色图标、默认共享与 UAC 交互修复 | 已实现并通过本机 Windows 构建与测试，待安装包与双机验收 | [研发摘要](01-changelog.md) · [登录与 UAC](../04-modules/05-professional.md) · [设备](../04-modules/07-device.md) |
| TD-010 | 安装体验、管理员窗口与系统剪贴板互通 | 已实现并通过本机格式、文档、静态检查与测试，待安装包和双机验收 | [研发摘要](01-changelog.md) · [剪贴板与传输](../04-modules/04-sharing.md) · [键鼠与跨屏拖放](../04-modules/03-input.md) · [本地构建](../06-build/01-local-build.md) |
| TD-011 | 键鼠锁定、逐屏映射与外设 | 普通桌面已接入，蓝牙实验性，手柄映射指针 | [键鼠与外设](../04-modules/03-input.md) |
| TD-012 | 文件恢复、目录同步与挂载 | 正常退出断点、双方协商删除、只读 WebDAV 已接入 | [文件传输](../04-modules/04-sharing.md) · [共享目录](../04-modules/06-folders.md) |
| TD-013 | 影音与桌面观看 | 已接入邀请、独立观看与音视频助手，平台能力不同 | [影音共享](../04-modules/08-media.md) |
| TD-014 | 恢复、性能和安装 | 低频重拨、JPEG、诊断与 Windows 安装入口已接入 | [连接](../04-modules/02-link.md) · [安装与回退](../06-build/03-updates.md) |
| TD-015 | 多设备文件协作与接续 | 额外发送连接、文件暂存架、快捷历史、通知与链接已接入 | [任务接续](../04-modules/07-device.md) · [优先级清单](../09-archive/plans/2026-12-18-desktop.md) |
| TD-016 | 文件恢复、目录增量与版本 | 活动断点、Windows 缓存保护、块复用与恢复副本已接入 | [断点](../04-modules/04-sharing.md) · [目录](../04-modules/06-folders.md) |
| TD-017 | 摄像头和麦克风输出 | 独立授权使用已有虚拟设备，需会议应用实测 | [平台差异](../04-modules/08-media.md) |
| TD-018 | 外设直通与输入互斥 | 手柄单向直通、蓝牙角色重试和输入助手互斥已接入 | [输入](../04-modules/03-input.md) |
| TD-019 | 第三台电脑键鼠 | 手动选择方位与单向控制目标，断开撤销 | [连接](../04-modules/02-link.md) · [接口](../10-developer-api/01-desktop.md) |
| TD-020 | 更新与安装恢复 | 可选自动下载，Windows 安装自检和程序文件恢复待实测 | [更新](../06-build/03-updates.md) |
| TD-021 | 输入、传输与影音性能 | 输入独立排队、按需唤醒、断点后台合并、协商二进制分片和独立解码 | [会话](../04-modules/02-link.md) · [传输](../04-modules/04-sharing.md) |
| TD-022 | 目录与只读挂载 | 合并空目录、协商 8192 项、批量写索引，修正分段请求断开 | [目录](../04-modules/06-folders.md) |
| TD-023 | 第三台电脑触边 | 单屏普通桌面按方位切换，助手独占交接，断线撤销 | [输入](../04-modules/03-input.md) · [接口](../10-developer-api/01-desktop.md) |
| TD-024 | 影音画质与窗口 | 自适应画质、丢帧与确认统计，Windows 可移到已有扩展屏 | [影音](../04-modules/08-media.md) |
| TD-025 | 手柄振动 | Windows 双方按次同意回传，限制强度、频率与有效期 | [输入](../04-modules/03-input.md) |
| TD-026 | 空目录删除与改名 | 按双方授权和互认基线移除空末级目录 | [同步](../04-modules/06-folders.md) |
| TD-027 | 多屏切换第三台电脑 | 过滤内部接缝，交接前复核布局，控制中布局变化时释放 | [键鼠](../04-modules/03-input.md) |
| TD-028 | Linux 系统剪贴板 | X11 文本、图片、文件和会话历史，已加隔离显示测试入口 | [剪贴板](../04-modules/04-sharing.md) · [构建](../06-build/01-local-build.md) |
| TD-029 | 虚拟扩展屏与移窗归位 | 选择已有活动虚拟屏，复核身份，支持临时移入和立即归位 | [影音](../04-modules/08-media.md) |
| TD-030 | Linux 托盘与登录启动 | 注册托盘后可关窗最小化，支持当前用户 XDG 启动项 | [常驻](../11-hosts/01-desktop/01-overview.md) |
| TD-031 | Windows 临时屏 | 接入空闲 SudoVDA 0.2.1，不更改驱动设置，默认看门狗开启时拒绝创建 | [影音](../04-modules/08-media.md) |
| TD-032 | 两台远端直接互切 | 普通桌面逐次授权本机快捷键，释放旧目标后切换 | [输入](../04-modules/03-input.md) |
| TD-033 | 原生 Wayland 剪贴板 | 数据控制协议、X11 回退、事件唤醒及来源不明时的隐私限制 | [共享](../04-modules/04-sharing.md) |
| TD-034 | Linux X11 拖放 | 可选发送和被控接收，整批校验后保存到新目录 | [输入](../04-modules/03-input.md) · [助手](../06-build/02-native-helper.md) |
| TD-035 | Windows 持久虚拟屏 | 识别 VddSwitch 的 MttVDD，按系统架构打包，用户可单独确认安装 | [影音](../04-modules/08-media.md) · [打包](../06-build/01-local-build.md) |
| TD-036 | 原版手机兼容 | Android 与 iOS 发现及邀请回拨，安卓平铺文件清单支持本机手动粘贴 | [连接](../04-modules/02-link.md) |
| TD-037 | 键盘交接与布局 | Windows 和 macOS 回传锁定键状态，减少布局读取，补充 Wayland 显示几何 | [输入](../04-modules/03-input.md) |
| TD-038 | 图片兼容与内存 | Mac JPEG 和格式回退、照片方向修正及发送缓冲复用 | [剪贴板](../04-modules/04-sharing.md) |
| TD-039 | Windows 发送源身份 | 清单、接收确认和完成帧前检查卷及文件编号，拒绝同时间戳替换文件 | [文件传输](../04-modules/04-sharing.md) |
| TD-040 | 文件部分失败与整批取消 | 普通发送跳过单项失败，粘贴失败撤销整批授权，处理晚到取消和界面队列满 | [文件传输](../04-modules/04-sharing.md) |
| TD-041 | 紧急停止与修饰键 | 切回主连接或助手故障仍保持紧急停止，按当前路由的完整状态补松修饰键 | [键鼠](../04-modules/03-input.md) |
| TD-042 | 影音邀请与首帧 | 隔离旧窗口和回调，取消过时枚举，首帧前提示等待并限制观看页接管 | [影音](../04-modules/08-media.md) |
| TD-043 | 剪贴板空闲与大图处理 | Windows 通知唤醒，按余量发送分片，合并后台加密保存 | [剪贴板](../04-modules/04-sharing.md) |
| TD-044 | Windows 本机穿屏 | 避免隐藏指针时的诊断日志中断服务通道，兼容旧助手 | [键鼠](../04-modules/03-input.md) |
| TD-045 | 登录与 UAC 状态 | 按助手应答显示实际通道，空闲时重试已授权服务，去掉重复横幅 | [登录与 UAC](../04-modules/05-professional.md) |
| TD-046 | 升级与服务维护重连 | 暂停连接后恢复，记录上次认证的拨号方向，保留主动断开语义 | [连接](../04-modules/02-link.md) |
| TD-047 | 概览只读状态 | 迁移旧版未绑定的默认配置，区分暂时无效和明确关闭 | [概览](../04-modules/07-device.md) |
| TD-048 | Windows 任务栏图标 | 统一程序与快捷方式的应用标识，使用内嵌图标并定向通知外壳 | [安装](../06-build/01-local-build.md) |
| TD-049 | 冲突文件验收 | 同步改名期间重新采样，停止后严格复核两端内容 | [目录](../04-modules/06-folders.md) |
| TD-050 | Windows 键鼠诊断 | 同屏区分服务进程、助手接通状态与网络传输，提示上次中断阶段 | [登录与 UAC](../04-modules/05-professional.md) |
| TD-051 | 移动端独立构建 | 从固定上游源码打包 Android 两个变体和 iOS 未签名 IPA，单独发布源码与校验清单 | [构建](../06-build/01-local-build.md) |
| TD-052 | Windows 保留登录服务升级 | Beta.6 起支持已登记原目录的交互升级。按原运行状态暂停和恢复主服务，保留授权与配对。待实际安装验收 | [安装与回退](../06-build/03-updates.md) · [登录与 UAC](../04-modules/05-professional.md) |
| TD-053 | 管理员窗口前台穿屏 | 自动复核服务迟启动，空闲时检查助手，串行处理 UAC 桌面切换时的状态重放 | [登录与 UAC](../04-modules/05-professional.md) |
| TD-054 | Windows 安装中文化 | 默认简体中文，保留英文和命令行选项，适配多个 Inno Setup 6 版本 | [打包](../06-build/01-local-build.md) |

## 二、当前证据与差距

TD-053 在已安装的 Beta.5 上发现系统服务运行而应用仍显示未运行，手动刷新后从普通模式切换到服务通道。新版在 Windows 通过桌面、输入和运行时 113 项测试及严格 Clippy，固定上游服务的临时副本应用补丁后编译通过。已验证状态变化、空闲响应超时和重试次数，实际 Geek 前台穿屏与 UAC 桌面切换待双机验收。

TD-054 使用 Inno Setup 6.3、6.4、6.5、6.7 的默认语言文件核对消息键、中文编码和 17 组自定义双语提示。本机未运行安装向导。

[Beta.4](https://github.com/xjfyt/TwinDesk-Rust/releases/tag/v0.1.0-beta.4) 对应 `ac24100`，包含至 TD-039 的改动。TD-040 至 TD-050 随 [Beta.5](https://github.com/xjfyt/TwinDesk-Rust/releases/tag/v0.1.0-beta.5) 发布，提交 `9f21f4a`，[六个目标与发布任务](https://github.com/xjfyt/TwinDesk-Rust/actions/runs/50253113618)全部通过。

TD-052 随 [Beta.6](https://github.com/xjfyt/TwinDesk-Rust/releases/tag/v0.1.0-beta.6) 发布，提交 `15a3565`。在 Windows 通过更新模块 9 项测试、严格 Clippy 和安装助手编译。只读检查识别了原目录的运行中主服务和已停止的节点，拒绝错误路径。模拟主服务暂停、恢复、重复恢复、禁止启动和节点忙等状态。实际停服、覆盖安装、异常恢复及双机重连待验证。

TD-051 的 [Mobile 3.3.5 Build 2](https://github.com/xjfyt/TwinDesk-Rust/releases/tag/mobile-v3.3.5-build.2) 对应 `6e5c13c`。[Actions](https://github.com/xjfyt/TwinDesk-Rust/actions/runs/50251097245) 编译并校验 Android 标准版、完整版与 iOS 未签名 IPA，同时发布了移动端源码包和摘要清单。未做真机安装和跨设备验收。

TD-050 在 Windows 已安装的 Beta.4 上核对了网络键鼠可用、服务已运行和本机服务通道未接通可以同时出现，旧版刷新不恢复通道。新版以模拟助手验证状态与文案，未在已安装版本替换程序、切换服务或实际测试管理员窗口穿屏。

TD-044 至 TD-049 在 Windows x64 工作区 209 项测试通过，1 项手动计时默认跳过，严格 Clippy、格式检查与桌面调试构建通过。模拟了服务日志混入穿屏事件、配置应答、停止与重试，使用临时身份和本机回环验证两端分别进入服务维护后恢复，以及监听端关闭通知。测试还覆盖旧配置迁移和从 Windows 主程序提取 16 至 256 像素的七种图标。目录同步测试遇到一次列举后文件被改名的错误，修正取样并复核最终两份文件内容。Windows 服务助手按固定版本源码和补丁单独编译通过。

本机缺少 Inno Setup 编译器。未实际安装、修改服务、运行 Geek 或跨机验证，也未执行 macOS 构建。旧版监听端首次升级时仍可能需要手动重连一次，旧任务栏固定项若指向已移除的可执行文件，可能需要重新固定。

TD-040 至 TD-043 在 Windows x64 工作区执行单元测试，195 项通过，1 项手动计时默认跳过。严格 Clippy 和桌面调试构建通过。使用临时目录、合成数据和模拟助手验证单文件提前失败、紧急停止、重复邀请、图片分片、加密保存与关闭清理。Windows 监听器只测启动与退出，未触发真实复制。Linux x64、ARM64 的剪贴板、文件与拖放模块通过交叉目标严格 Clippy。未验证 macOS 构建、实际设备、跨机吞吐和长时间资源占用。

TD-039 在 [Windows ARM64 构建](https://github.com/xjfyt/TwinDesk-Rust/actions/runs/50234308808/job/154931720352) 发现重连后发送替换文件的问题。Windows x64 用相同时间戳和长度的替换文件复现，修复前失败，修复后文件模块 37 项测试及严格 Clippy 通过。

TD-035 至 TD-038 在 Windows x64 执行工作区单测，180 项通过，1 项手动计时默认跳过。格式、严格 Clippy 和桌面及安装助手调试构建通过。两种架构的 MttVDD 均已核对 PE 架构及签名目录中的 INF 和 DLL，临时目录测试确认配置保留。已编译和模拟影音助手，未实际安装或启停驱动。手机连接用原版报文和本机回环验证，键盘使用模拟助手，另测 JPEG 方向和图片分片重试。Linux 两个架构的剪贴板、文件和拖放模块通过交叉目标严格 Clippy。构建成功也仍需实机验收。

TD-030 至 TD-034 在 Windows x64 验证，工作区 164 项单测通过，1 项手动性能计时默认跳过。严格 Clippy、格式及桌面调试构建通过。模拟输入覆盖快捷键授权、释放和拖放互斥。Windows 影音助手已编译，模拟请求和屏幕目标检查通过，未调用驱动。未改变当前桌面与启动项。

Linux x64、ARM64 的剪贴板、文件和拖放模块含测试代码通过交叉目标严格 Clippy。托盘和 XDG 启动项做了隔离检查。已在固定版本助手源码副本试跑 X11 补丁。Windows 环境缺少 Linux 交叉 C 编译器，未完成 Linux 整包构建，也未执行 Linux 专用单测、真实托盘、合成器、拖放、macOS 或多机验证。

TD-026 至 TD-029 在 Windows x64 执行工作区测试，155 项通过，1 项手动性能计时默认跳过。严格 Clippy、格式与桌面调试构建通过。文件模块覆盖互认、旧端、离线改名、目录替换与扫描后新增内容。模拟助手覆盖错位多屏、内缝、负坐标与布局变化。Windows 影音助手独立编译和只读枚举通过，当前环境检测到一块活动显示器，没有虚拟屏。

Linux x64 和 ARM64 的剪贴板及文件模块含测试代码通过交叉目标 Clippy。隔离 Xvfb 用例已加入 Linux 构建流程，本轮未执行。尚未验收实际窗口移动、真实热插拔、Linux 桌面、macOS、跨机和硬件表现。

TD-021 至 TD-025 在 Windows x64 执行 `cargo test --workspace --locked --offline --quiet`，145 项通过。严格 Clippy、格式检查与 Windows 桌面调试构建通过。模拟助手验证第三台切换、返回和撤销。Windows x64 手柄助手和影音助手独立编译通过。WebDAV 分段请求新增用例修复前复现中止，修复后与原有回环用例均通过。32 次连续目录变更在测试中只发布一次索引。

默认跳过的编解码计时在独立 Release 测试工程中运行，使用相同的 `binary.rs` 和合成数据。本次 256 KiB 图片分片的 JSON 与二进制载荷分别为 349610 和 262200 字节。各项中位耗时如下，具体方法见[会话](../04-modules/02-link.md)。

| 消息与原始数据大小 | JSON 编解码 | 二进制编解码 |
|---|---:|---:|
| 图片 256 KiB | 405.60 µs | 150.37 µs |
| 视频 128 KiB | 163.36 µs | 98.89 µs |
| 目录 64 KiB | 69.79 µs | 42.56 µs |
| 声音 3840 B | 3.32 µs | 1.60 µs |

本轮没有做端到端测试、安装升级、硬件振动、macOS 或 Linux 编译验证。跨机吞吐、输入延时、空闲功耗和内存趋势仍需实测。

TD-016 至 TD-020 在 Windows x64 运行 `cargo test --workspace --locked --offline --quiet`，129 项通过。严格 Clippy、文档检查、Windows x64 手柄助手和 Windows 影音助手独立编译通过。临时目录模拟活动记录恢复，验证受保护前缀跨块读取和损坏拒绝。未实际强杀或断电，未编译 Inno 安装器，未验收跨机、第三方虚拟设备、macOS 或 Linux。

TD-011 至 TD-015 在 Windows x64 整合工作区运行 `cargo test --workspace --locked --quiet`，117 项通过。`cargo clippy --workspace --all-targets --locked -- -D warnings` 通过。输入模块覆盖锁定、映射与蓝牙分帧，媒体模块检查邀请和停止，额外连接在临时目录中验证了拒收和消息隔离。Windows 媒体助手独立编译通过。未安装、未触发发行，未验证其他平台构建与双机设备效果。

2026-12-17，macOS ARM64，Rust 1.100.1。工作区编译检查、`cargo fmt --all --check` 和 `cargo clippy --locked --workspace -- -D warnings` 通过。代码包含八个 crate 和两端助手构建入口。

TD-002 增加 Windows 专属第六页与已登录模式服务通道。TD-003 的 `ab721222` 已由 GitHub Actions 在 Windows x64 和 macOS ARM64 编译、打包并上传两个产物。此结论只覆盖该次运行，不代表已安装、启动或通过真机验收。

TD-004 在 macOS ARM64 运行 `cargo test --locked -p twindesk-core --test parity`，5 项通过，含多屏偏移与返回、剪贴板时序、分块、取消与路径约束。另运行 `cargo test --locked -p twindesk-files -p twindesk-clipboard --lib --tests`，文件队列的协商暂停与旧版续发回归通过，Windows 位图测试只在 Windows 执行。文件粘贴可用按钮或本机系统快捷键，目标是已选接收目录。

TD-004 的 `c2db0157` 已通过[双平台构建](https://github.com/xjfyt/TwinDesk-Rust/actions/runs/50031152009)，其中 Windows 仍为旧包名。此记录不覆盖 TD-005。

TD-005 在 macOS ARM64 通过工作区检查、全目标 Clippy 及 34 项测试（核心 5、文件 9、输入 9、会话 9、运行时 2）。回环测试以临时身份配对，实际经过 TLS 和双向 fx2，核对分段与完整摘要；另用本机 UDP 验证移动与按键顺序及可靠副本去重。生物识别测试覆盖拒绝登记和服务失联时的状态清理，未调用指纹硬件。

本机用上游固定提交执行 `CARGO_PROFILE_RELEASE_LTO=false sh scripts/package-macos.sh --source-root ../TwinDesk`，生成 Apple Silicon ZIP，`plutil` 和临时签名校验通过。Windows 目标的输入、会话、文件和运行时使用跳过 AWS-LC 原生构建的配置完成 Rust 交叉静态检查；已核对固定源码的七处替换。

TD-006 在 macOS ARM64 通过格式检查、工作区全目标 Clippy 和 35 项自动测试。文件模块新增连续撤销与恢复后新任务的回归。Windows 四个模块沿用上述交叉静态检查。工作流通过 actionlint 1.7.12，版本分配覆盖空标签与多位序号。

`a6d5498e` 的 [Desktop build #3](https://github.com/xjfyt/TwinDesk-Rust/actions/runs/50038042037) 完成版本分配、双平台编译测试、打包和预发布。Windows x64 通过 34 项，Inno Setup 6.7.1 打包桌面、普通助手、Agent、服务与 `TwinDeskUnlock.dll`；上游 `Ble.cs:803` 的异步关闭提示 CS4014，当前桌面未接入蓝牙通道。macOS ARM64 通过 35 项。已从预发布重新下载两个包并核对 `SHA256SUMS.txt`；Mac ZIP 解压后的应用及助手通过 `codesign --verify --deep --strict`。尚未安装或运行预发布包。

TD-007 在 macOS ARM64 通过 `cargo check --locked --workspace`、格式、全目标 Clippy 和 84 项测试（剪贴板 7、核心 5、桌面 12、文件 16、输入 13、运行时 12、会话 19）。覆盖旧配置迁移、重新配对撤销授权、整批文件粘贴回执及单文件损坏时不发回执。工作流通过 actionlint 1.7.12。Windows x64 / ARM64 的五个业务模块用跳过 AWS-LC 原生构建的配置做过交叉静态检查，未验证完整桌面与安装器。

使用临时副本启用 GPUI Kit 驱动，在独立配置中打开 Mac 首次引导和十个页面并截图，核对文件与剪贴板页面；切换英语、简约风格和紫色后回读配置成功。另以 760 × 520 浅色中文复核连接、通用、键盘、鼠标、剪贴板和文件共享。未做已连接状态、Windows 或全尺寸逐项验收。

本机以 `0.1.0-beta.2` 作为打包验证版本，分别构建并解压 Intel 和 Apple Silicon 两个 Mac ZIP。核对 `TwinDesk.app` 的名称、可执行文件和版本，`lipo` 确认桌面与助手的架构一致，临时签名通过 `codesign --verify --deep --strict`。此版本号不代表远端已经发布。

TD-008：工作流通过 actionlint 1.7.12。以模拟包验证六份 SHA-256、缺包和错误 ELF 架构拒绝。macOS ARM64 通过全目标 Clippy 和 85 项测试。对两个 Linux 目标做 Rust 交叉静态检查，跳过 AWS-LC 原生编译，不代表链接、运行通过。

Linux ARM64（Debian 12 容器）原生编译桌面及固定版本的单设备助手，全目标 Clippy 和工作区 77 项测试通过，含 Linux 广播、键盘布局数字回执和未接入的消息不影响文件会话。调试版和解压后的 release 版均以普通用户在 Xvfb 中打开 1060 × 720 的 GPUI 窗口。另核实独立配置加锁，助手返回 `ready`、`ping`、禁用捕获的 `kvmConfig`、`info` 和 `keyLayout` 成功响应。已用 `0.1.0-beta.3` 作为本地验证版本打包 tar.gz，非可执行和带 setuid 权限的测试助手均被包校验拒绝。正式版本号以 GitHub 发布记录为准。

TD-009、TD-010 于 2026-12-18 在 Windows x64 使用 Rust 1.100.1 复核。`cargo fmt --all --check`、`cargo clippy --workspace --locked -- -D warnings`、`cargo build --locked -p twindesk-desktop` 和 `git diff --check` 通过。`node scripts/check-docs.mjs` 检查 28 页，0 个错误。`cargo test --workspace --locked --quiet` 通过 99 项（剪贴板 12、核心 5、桌面 11、文件 17、输入 16、运行时 18、会话 20）。用例覆盖位图方向和透明度、宽字符路径、系统文件清单与目录层级、撤回和暂存清理、已关闭设置、状态握手、服务操作前置条件、管理员窗口事件与助手重启。

Windows 调试版产品名为 TwinDesk。ICO、ICNS、托盘 PNG 与上游固定提交的浅色资源散列一致。未在本机运行安装器、跨设备测试或性能对比。需在两端核对新装与升级、管理员应用与 UAC、资源管理器和 Finder 文件粘贴、微信及钉钉复制图片。六个目标的打包结果以相应 Actions 记录为准。

## 三、待验证

两端助手权限、互连、系统文件落点、输入恢复、Windows 安全桌面、性能和窗口逐页对照均待记录。后续验收按具体提交附证据。

## 四、仍未覆盖的能力

| 方向 | 当前边界 | 后续工作 |
|---|---|---|
| 文件协作 | 系统分享、应用粘贴、活动断点、块级增量、归档和只读挂载 | 第三方应用与系统客户端实测、断电恢复、其他平台缓存保护 |
| 日常常驻 | 菜单栏、托盘、登录启动和关窗后台 | 实机权限、签名、升级回退与原版视觉对照 |
| 输入与大文件性能 | tdv2、fx/fx2、移动合并、输入法与手势 | 原版互通、双机性能与长稳测量 |
| Windows 登录 | 统一包、已登录服务、仅键鼠的登录节点、Mac Touch ID 锁屏解锁 | 实机验证注销与交接、取消登记及恢复；手机和多设备另列 |
| Linux 桌面 | X11 键鼠和可选拖放、Wayland 与 X11 剪贴板、托盘、登录启动、文件与目录共享 | Wayland 桌面兼容性、向指定应用拖入、剪贴板历史加密保存、系统分享、设备与通知 |
| 扩展共享 | 第三台电脑单向控制、影音与窗口观看、已有虚拟设备输出 | 全互联、外设实测、Windows 驱动实测、原版手机实机互通、移动端独立配对及多设备并发 |
