# TD-185 桌面入口与移动端体验对齐计划

> **状态** — DRAFT
>
> **对应代码** — `crates/desktop/src/view.rs`、`crates/desktop/src/resident/menu.rs`、`crates/runtime/src/`、`mobile/patches/`、`.github/workflows/mobile-build.yml`
>
> **维护提示** — 本文仅记录调研与建议。采纳后按功能另立[迭代事项](../../08-progress/04-iteration-ledger.md)，交付后再更新[桌面说明](../../11-hosts/01-desktop/01-overview.md)。
> **最后验证** — 2026-12-19（核对两份源码，未运行原版界面或在移动设备安装验证）

## 一、盘点范围

对照 [TwinDesk 3.3.5 源码](https://github.com/InukaAsith/TwinDesk/tree/3f1671592f6dd94fff7ad9b9904aca481a447766)与 Rust 提交 `f948d2bf`。本文中的 `shared/`、`ios/` 指上游路径。键鼠拓扑、文件和剪贴板性能另行规划。以下优先级用于后续排期，均未纳入本次开发。

上游 `shared/ui-kinds.js` 按电脑、Android、iOS 和电视切换页面，`shared/modules.js` 支持停用模块。Rust 的 `view.rs` 在 `TABS` 登记 15 项，`visible_page` 将「登录与 UAC」限制在 Windows。相比[早期盘点](2026-12-19-parity.md)，「多设备」「活动」「随手发」已有独立页面。评估时应按设备和任务检查入口、实际授权与操作结果，单看菜单数量会漏掉合并或受限的功能。

## 二、P0　避免升级与排障走错入口

| 场景与源码证据 | 建议改动 | 验收 |
|---|---|---|
| iOS 升级来源。上游 `ios/TwinDesk/Core/Updates.swift` 查询上游最新发布并比较标签与应用版本，`UI/Pages.swift` 的发布和问题入口也指向上游。当前 `mobile/patches/030-updates.patch` 仅调整 Android。移动工作流保留 3.3.5 基线，桌面正式标签使用独立版本序列。 | 优先将发布和反馈入口指向本仓库，单列原版来源与许可。在发布元数据中提供可比较的 iOS 构建号，核对 `mobile/verify.py` 验证的应用及扩展版本。元数据不足时只提供手动查看入口。 | 同为 3.3.5 时可识别本仓库更新的构建。同号、较旧、预发布、缺 IPA 或缺构建号均不提示升级。下载前提示 IPA 未签名，保留当前安装。 |
| 选择设备后诊断。上游 `shared/ui-connection-doctor.js` 按选中设备展示状态。Rust `view/diagnostics.rs` 的「主连接快照」读取主设备指标，Android 的服务状态在 `050-tablet-guide.patch` 单独处理。 | 允许从设备行进入对应诊断，分列本机权限、对端声明、当前连接和最后更新时间。平板未回报时显示未知，给出回到平板查看的路径。 | 主电脑正常、平板无障碍服务停用时能区分两者。断开重连后旧状态清空。摘要不含设备标识、文件名或消息，查看诊断不主动开权限。 |

## 三、P1　减少日常操作步骤

1. **首次使用与升级说明**。上游 `shared/ui-tour.js` 区分首次教程和版本变更。当前 `view/diagnostics.rs` 在点击「开始连接」后保存 `setup_complete`，尚未代表配对成功。建议按连接电脑、平板协作、仅传文件提供可跳过和重开的引导。中途退出后能从未完成步骤继续，已配对用户升级只看到本版差异，教程演示不建立连接。
2. **菜单栏与侧栏**。上游 `shared/traymenu.js` 按连接状态提供操作，Rust `resident/menu.rs` 的 13 个固定项目以跳转为主。先提供当前设备、失败原因、重新发现和常用页面固定，再评估模块停用。验收覆盖 macOS、Windows、Linux 和中英文，隐藏页面不改变后台授权，「返回本机」与退出始终可达，失效的快捷项不能作用于新设备。
3. **随手发**。上游 `shared/ui-drop.js` 有群发和消息附件。Rust `runtime/src/chat.rs` 与 `110-tablet-chat.patch` 提供独立文字会话。建议先做本机选中多个已授权会话后分别发送，显示逐台送达或失败。附件另走文件授权。验收时撤销一台设备权限，其他目标不重复发送，断线后不自动补发，接收内容不自动中继。

## 四、P2　分开评估需要新授权的功能

| 方向 | 代码差距 | 首个可验收范围 |
|---|---|---|
| 移动画面与 Deck | 上游 `shared/ui-mirror.js`、`ui-ios-screen.js`、`ui-deck.js` 包含镜像、应用窗口或可配置面板。Rust `tablet_preview.rs` 限制同时处理一帧，`tablet_deck.rs` 仅提供四个音量按钮。 | 分开试验 Android 画质档位、iOS 主动广播的只读接收和本机预定义按钮排序。逐次确认，失焦停止预览，旧按钮失效。应用安装、音频与远程命令不随预览开放。 |
| 通知、通话和消息 | 上游 `shared/ui-notifrules.js`、`ui-calls.js`、`ui-messages.js` 提供交互。Rust `view/notifications.rs` 已有应用筛选与预览，`runtime/src/phone.rs` 的文件会话明确关闭通话与消息。 | 先评估按应用区分横幅、仅列表和隐藏。关闭预览或演示时不泄露正文。回复、电话和短信另做授权设计，文件配对不获得这些能力。 |
| Web 与远程工具 | 上游 `shared/ui-web.js` 有独立浏览器配对和设备权限，`ui-debug.js` 可查看其他设备诊断。Rust 当前提供本机诊断摘要与网页接续。 | 先验证浏览器身份隔离和用户主动分享脱敏摘要的可行性。撤销后旧会话不可读取。远程截图、终端及系统服务另行评审。 |

## 五、验证边界

首轮以全新安装、原地升级和已配对后撤权三条路径走查。移动端分别记录 Android 完整包和自行签名的 iOS 包。桌面分别记录操作系统、构建号、对端版本与实际可见入口。未做真机验证的项仍标为待验收。
