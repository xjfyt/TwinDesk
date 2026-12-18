//! Translate only UI copy. Device names, paths and clipboard entries are
//! user data, even when their text happens to match a menu item.
use std::cell::Cell;

thread_local! {
    static ENGLISH: Cell<bool> = const { Cell::new(false) };
}

pub fn set(language: u8) {
    ENGLISH.set(language == 1);
    gpui_kit::component::set_locale(if language == 1 { "en" } else { "zh-CN" });
}

pub fn tr(text: &'static str) -> &'static str {
    if ENGLISH.get() {
        english(text).unwrap_or(text)
    } else {
        text
    }
}

pub fn age(seconds: u64) -> String {
    match (ENGLISH.get(), seconds) {
        (_, 0..60) => tr("刚刚").into(),
        (true, 60..3600) => format!("{} min ago", seconds / 60),
        (true, 3600..86400) => format!("{} h ago", seconds / 3600),
        (true, _) => format!("{} d ago", seconds / 86400),
        (_, 60..3600) => format!("{} 分钟前", seconds / 60),
        (_, 3600..86400) => format!("{} 小时前", seconds / 3600),
        _ => format!("{} 天前", seconds / 86400),
    }
}

pub fn label(text: impl Into<gpui_kit::SharedString>) -> gpui_kit::SharedString {
    let text = text.into();
    if ENGLISH.get()
        && let Some(translated) = english(&text)
    {
        return translated.into();
    }
    text
}

// The transport description consists only of locally generated channel names.
pub fn transport(text: &str) -> String {
    if !ENGLISH.get() {
        return text.to_owned();
    }
    text.replace("局域网", "LAN")
        .replace("直连", "Direct")
        .replace("加密二进制", "Encrypted binary")
        .replace("加密 WSS", "Encrypted WSS")
        .replace("已协商 ", "Negotiated ")
}

// Translate the status envelope only. Paths and names are literal, including
// any punctuation or Chinese phrases that resemble other status messages.
pub fn status(text: &str) -> String {
    if !ENGLISH.get() {
        return text.to_owned();
    }
    if let Some(path) = text.strip_prefix("已接收：") {
        return format!("Received: {path}");
    }
    if let Some(path) = text.strip_prefix("已保存到 ") {
        return format!("Saved to {path}");
    }
    if let Some(path) = text.strip_prefix("已移入恢复目录：") {
        return format!("Moved to recovery folder: {path}");
    }
    if let Some(path) = text.strip_prefix("上次发送已暂停，等待继续：") {
        return format!("Paused transfer. Resume to send {path}");
    }
    if let Some(n) = text
        .strip_prefix("正在同步 · 待移入恢复目录 ")
        .and_then(|s| s.strip_suffix(" 个文件"))
    {
        return format!("Syncing · Files to archive: {n}");
    }
    if let Some(path) = text
        .strip_prefix("已为 ")
        .and_then(|s| s.strip_suffix(" 保留冲突副本"))
    {
        return format!("Kept a conflict copy of {path}");
    }
    if let Some(n) = text
        .strip_prefix("正在同步 · 待接收 ")
        .and_then(|s| s.strip_suffix(" 个文件"))
    {
        return format!("Syncing · Files to receive: {n}");
    }
    if let Some(n) = text.strip_suffix(" 个文件未同步，请检查名称、容量或权限，稍后自动重试")
    {
        return format!(
            "Files not synced: {n}. Check names, space and permissions. Retrying later."
        );
    }
    english(text).unwrap_or(text).to_owned()
}

fn english(text: &str) -> Option<&'static str> {
    Some(match text {
        "影音共享" => "Media sharing",
        "优先应用" => "Priority apps",
        "发送通知预览" => "Send notification previews",
        "显示对方的通知预览" => "Show incoming notification previews",
        "只接收优先应用" => "Receive priority apps only",
        "勿扰 · 仅在这里显示" => "Do not disturb · Show only in TwinDesk",
        "设为优先" => "Mark as priority",
        "取消优先" => "Remove priority",
        "允许接收链接" => "Allow incoming links",
        "任务接续" => "Continue on another device",
        "发送链接" => "Send link",
        "链接已发送" => "Link sent",
        "粘贴网页、在线文档或带进度的视频链接" => {
            "Paste a link to a page, document or video with a timestamp"
        }
        "请让对方开启「允许接收链接」。" => {
            "Ask the other computer to enable incoming links."
        }
        "请使用有效的 HTTP 或 HTTPS 链接" => "Enter a valid HTTP or HTTPS link",
        "在浏览器打开" => "Open in browser",
        "忽略" => "Dismiss",
        "文件暂存架" => "File shelf",
        "拖到这里暂存，发送时读取原文件。退出后清空列表。" => {
            "Drop files here to stage them. Files are read when sent. The list clears on quit."
        }
        "添加文件" => "Add files",
        "添加文件夹" => "Add folder",
        "全部发送" => "Send all",
        "暂存架最多放入 64 项" => "The shelf holds up to 64 items",
        "本次连接允许从另一侧触边" => "Use a second edge for this session",
        "启用触边" => "Enable edge",
        "关闭触边" => "Disable edge",
        "已保存拖放文件，见接收目录中的 TwinDesk-Drag 文件夹" => {
            "Dropped files saved in a new TwinDesk-Drag subfolder of your receiving folder."
        }
        "跨屏拖放仅支持 X11。Wayland 下请使用文件发送或剪贴板。" => {
            "Cross-screen drag and drop requires X11. On Wayland, use file transfer or the clipboard."
        }
        "开启共享鼠标和发送文件后，可从 X11 文件管理器拖到对方，也可由对方拖回。" => {
            "Enable mouse sharing and file sending to drag files from an X11 file manager to your peer. The peer can also drag them back while controlling this computer."
        }
        "接收需允许对方控制、开启接收文件并设置目录。对方拖入后松开鼠标，文件保存在接收目录的新子目录中。暂不支持从远端拖回本机。" => {
            "Allow peer control, enable file receiving and choose a folder. Files dropped here by the peer are saved in a new subfolder. Dragging files back while controlling the peer is unavailable."
        }
        "Ctrl+Shift+F12 互切两台远端" => "Ctrl+Shift+F12 to switch between peers",
        "关闭互切" => "Disable shortcut",
        "启用互切" => "Enable shortcut",
        "启用触边和互切" => "Enable edge and shortcut",
        "三台电脑都要开启键盘共享。控制任一远端时，按下并松开组合键即可切到另一台。拖放期间不可用。" => {
            "Enable keyboard sharing on all three computers. While controlling a peer, press and release the shortcut to switch to the other peer. Unavailable during drag and drop."
        }
        "按下并松开 Ctrl+Shift+F12 可直接控制主设备。" => {
            "Press and release Ctrl+Shift+F12 to control the primary peer directly."
        }
        "从指定方向的最外侧屏幕边缘进入额外电脑，屏幕接缝不会触发。回到本机后可从原方向进入主设备。" => {
            "Cross the outermost edge on the selected side to reach the additional computer. Seams between displays do not trigger a switch. Return here to cross to the primary peer."
        }
        "触边需要普通模式、两个不同方位和主设备的控制权限。请关闭蓝牙、手柄和逐屏映射，也可手动切换键鼠目标。" => {
            "Use standard mode and two different sides. The primary peer must allow control. Disable Bluetooth, gamepad and custom mappings, or switch the input target manually."
        }
        "触边接管超时，请检查对方是否允许控制" => {
            "Switch timed out. Check the peer's control permissions."
        }
        "额外设备触边不可用，请检查屏幕位置和连接" => {
            "Check the connection and screen positions to enable the second edge."
        }
        "额外设备" => "Additional device",
        "自动下载并校验新版，安装前询问" => {
            "Download and verify updates automatically. Ask before installing."
        }
        "切回主连接" => "Return to primary",
        "键鼠目标" => "Input target",
        "额外电脑的位置" => "Additional computer position",
        "当前键鼠目标" => "Current input target",
        "立即接管" => "Take control",
        "仅允许从本机控制额外电脑" => "Control the additional computer from here only",
        "切换键鼠目标" => "Switch input target",
        "请连接主设备，开启鼠标和控制对方，停止手柄直通、解除锁定后再切换。" => {
            "Connect the primary peer, enable mouse control, stop gamepad sharing, and unlock switching."
        }
        "添加电脑" => "Add computer",
        "独立配对第三台电脑，可发送暂存文件或切换键鼠控制目标。剪贴板仍与主连接同步。" => {
            "Send shelf items or switch input to an independently paired computer. Clipboard stays on the main connection."
        }
        "关闭连接" => "Close connection",
        "配对码一致" => "Codes match",
        "发送暂存架" => "Send shelf",
        "额外连接仅支持发送文件和切换键鼠目标" => {
            "This connection supports file sending and input switching only"
        }
        "键鼠已切换到其他连接" => "Input is assigned to another connection",
        "桌面进程" => "Desktop process",
        "CPU（单核为 100%）" => "CPU (100% per core)",
        "当前工作集" => "Working set",
        "峰值工作集" => "Peak working set",
        "优先使用原生 Wayland 剪贴板，不支持时尝试 X11。" => {
            "Uses native Wayland clipboard when available, with X11 fallback."
        }
        "支持 GNOME 或 KDE 文件管理器的复制操作。剪切的文件不会自动发送。" => {
            "Copy files in a GNOME or KDE file manager. Cut files are never sent automatically."
        }
        "按 X11 窗口类名排除。原生 Wayland 无法识别来源，有排除项时只接收不发送。" => {
            "Exclude X11 window classes. Native Wayland cannot identify the source and only receives when exclusions are set."
        }
        "未连接系统剪贴板，其他共享功能仍可使用" => {
            "System clipboard unavailable. Other sharing features are still available."
        }
        "已连接原生 Wayland 剪贴板" => "Native Wayland clipboard connected",
        "已连接 X11 剪贴板" => "X11 clipboard connected",
        "系统剪贴板已断开，请重新连接设备" => {
            "Clipboard disconnected. Reconnect the device."
        }
        "Ctrl+Alt+H 打开最近记录" => "Open recent items with Ctrl+Alt+H",
        "粘贴回原窗口" => "Paste back",
        "目标或剪贴板已变化，请重新打开最近记录" => {
            "The destination or clipboard changed. Reopen recent items."
        }
        "已停止自动粘贴，请核对剪贴板后手动粘贴" => {
            "Automatic paste stopped. Check the clipboard and paste manually."
        }
        "剪贴板或连接已改变，请重新选择记录" => {
            "Clipboard or connection changed. Select the item again."
        }
        "当前传输结束后将发送剪贴板文件" => {
            "Clipboard files will be sent after the current transfer."
        }
        "剪贴板文件排队超时，请重新复制" => {
            "Clipboard files timed out in the queue. Copy them again."
        }
        "返回剪贴板设置" => "Back to Clipboard",
        "Ctrl+Alt+H 已被占用，请使用剪贴板页面。" => {
            "Ctrl+Alt+H is in use. Open Clipboard from the sidebar."
        }
        "安装并退出" => "Install and quit",
        "确认来源后启动安装向导" => "Check the source before launching setup",
        "正在校验…" => "Verifying…",
        "此旧版安装包需要先移除登录服务" => {
            "Remove the sign-in service before installing this older build"
        }
        "请等待登录与 UAC 操作完成" => "Wait for the sign-in and UAC operation to finish",
        "在安装向导中确认后，向导会暂时停止本机正在运行的登录服务，更新后自动恢复。" => {
            "With your confirmation, setup will temporarily stop the running sign-in service on this PC and restart it after the update."
        }
        "请先结束活动任务、取回键鼠并关闭额外连接，旧版安装包还需断开主连接" => {
            "Finish active tasks, return input here and close extra connections. Older installers require disconnecting first."
        }
        "安装时会暂时断开主连接，两端重新启动后按原设置自动重连。" => {
            "Setup interrupts the main connection. Reconnection follows your settings once both apps are running."
        }
        "安装包已改变，请重新下载" => "The installer changed. Download it again.",
        "未启动安装向导，已保留下载文件" => {
            "Setup did not start. Your download is still available."
        }
        " · 等待确认" => " · Waiting for confirmation",
        " 秒" => "s",
        " 分" => "m",
        " 小时" => "h",
        "剩余约" => "ETA",
        "已发送" => "Sent",
        "已接收" => "Received",
        "最近接收：" => "Last received: ",
        "图片 · " => "Image · ",
        "已复制诊断摘要" => "Diagnostics copied",
        "正在连接对方设备" => "Connecting…",
        "已忘记配对设备" => "Device forgotten",
        "已有连接或配对正在进行" => "A connection or pairing is already in progress",
        "连接已断开" | "已断开连接" => "Disconnected",
        "已取消配对" | "配对已取消" => "Pairing cancelled",
        "对方响应超时" => "Peer timed out",
        "发现服务不可用，请手动输入 IP 地址或检查 UDP 端口" => {
            "Discovery unavailable. Enter an IP address or check the UDP port."
        }
        "无法保存设置，请检查目录和权限" => {
            "Cannot save settings. Check the folder and permissions."
        }
        "设备已切换，请重新更改设置" => "Device changed. Apply your settings again.",
        "请先连接配对设备" => "Connect to the paired device first.",
        "请选择子目录，不能共享整个磁盘" => "Select a folder, not the entire drive.",
        "共享目录与同步目录不能重叠" => "Shared and sync folders cannot overlap.",
        "本次连接已暂停共享、下载和同步" => {
            "Sharing, downloads and sync are paused for this connection."
        }
        "正在比对两端文件…" => "Comparing files on both computers…",
        "等待对方选择同步目录" => "Waiting for the peer to select a sync folder",
        "正在读取对方的共享目录…" => "Reading the shared folder…",
        "文件接收已关闭" => "Receiving files is off",
        "请等待当前文件接收完成" => "Wait for the current download to finish.",
        "共享列表已改变，请刷新" => {
            "The shared list has changed. Refresh it to continue."
        }
        "正在下载到所选目录…" => "Downloading to the selected folder…",
        "已停止本机只读访问" => "Local read-only access stopped.",
        "请先刷新共享目录" => "Refresh the shared folder first.",
        "已启动本机只读访问，正在请求系统打开共享目录" => {
            "Read-only access is ready. Asking the system to open the shared folder."
        }
        "已向系统提供只读文件" => "Read-only file provided to the system.",
        "正在校验系统请求的共享文件…" => {
            "Verifying the file requested by the system…"
        }
        "无法启动系统 WebDAV 客户端，请改用下载" => {
            "Could not open the WebDAV client. Try Download."
        }
        "无法载入上次文件传输，请检查配置目录" => {
            "Could not restore the previous transfer. Check the profile folder."
        }
        "无法保存文件传输断点，请检查配置目录空间" => {
            "Could not save transfer progress. Check available space."
        }
        "对方暂时无法读取同步目录" => "The peer cannot read its sync folder.",
        "对方暂时无法读取共享目录，或目录超过限制" => {
            "The shared folder is unreadable or exceeds the limits."
        }
        "本轮比对完成 · 将自动检查更改" => {
            "Comparison complete · Checking for changes automatically"
        }
        "下载中止：文件已变化、连接超时或目录不可写" => {
            "Download stopped. File changed, connection timed out or folder is read-only."
        }
        "对方未及时确认，请检查对方状态" => {
            "No confirmation. Check the other computer."
        }
        "等待对方系统助手确认…" => "Waiting for the peer’s helper…",
        "对方系统助手已提交操作" => "The peer’s helper submitted the action.",
        "未执行：请检查对方的授权、输出设备或稍后重试" => {
            "Action failed. Check permissions and audio output or try again later."
        }
        "无法请求系统横幅，可在下方查看新通知。" => {
            "Banner unavailable. See new notifications below."
        }
        "无法读取通知中心。请检查「系统设置 → 隐私与安全性 → 完全磁盘访问权限」并重新连接。" => {
            "Cannot read Notification Center. Check System Settings → Privacy & Security → Full Disk Access, then reconnect."
        }
        "无法读取 Windows 通知列表，请检查当前用户权限并重新连接。" => {
            "Cannot read Windows notifications. Check user permissions and reconnect."
        }
        "已达应用上限，请先取消部分授权。" => {
            "App limit reached. Remove an app before adding another."
        }
        "最多可以添加 64 个应用" => "Add up to 64 apps.",
        "离开本机时按住指定键。双方共享键盘且助手支持时，从本机边缘返回也需要按住它。" => {
            "Hold the selected key to leave this screen. With keyboard sharing and compatible helpers, hold it to return at the edge too."
        }
        "鼠标共享开启时，双击直接切到对方屏幕中央，再次双击返回。手动切换不受触边限制。" => {
            "With mouse sharing on, double-tap to jump to the center of the other screen. Double-tap again to return. Edge restrictions do not apply."
        }
        "双方开启键盘共享后，双击只切换键盘。关闭鼠标共享后仍可使用，控制方向沿用「鼠标」设置。" => {
            "Enable keyboard sharing on both computers. Double-tap to switch only the keyboard. Mouse direction settings apply even with mouse sharing off."
        }
        "登录与 UAC 服务被控时，普通桌面仍使用 Ctrl+Alt+Win+Esc。紧急停止后请关闭鼠标和键盘共享，再按需开启。" => {
            "When controlled via the sign-in service, the regular desktop still uses Ctrl+Alt+Win+Esc. After an emergency stop, turn mouse and keyboard sharing off and back on."
        }
        "请先开启共享剪贴板。" => "Enable clipboard sharing first.",
        "仅在连接后、键鼠位于本机且允许对应的文件和剪贴板方向时生效。收到文件后才注册粘贴快捷键。" => {
            "Requires a connection, local input and matching file and clipboard permissions. Paste activates only when files are offered."
        }
        "点按组合键后，按住至少两个修饰键并按字母、数字、F1–F12、空格或 Esc。单按 Esc 取消。" => {
            "Click a shortcut, hold at least two modifiers and press a letter, digit, F1–F12, Space or Esc. Press Esc alone to cancel."
        }
        "请按至少两个修饰键和一个字母、数字、F1–F12、空格或 Esc" => {
            "Use two or more modifiers with a letter, digit, F1–F12, Space or Esc."
        }
        "该组合已用于另一项快捷键，请换一个" => {
            "This shortcut is taken. Choose another."
        }
        "文件快捷键无效或重复，请在「键盘」中重新设置。" => {
            "Invalid or duplicate file shortcuts. Change them in Keyboard."
        }
        "无法初始化系统快捷键，请使用文件剪贴板按钮。" => {
            "Shortcuts unavailable. Use the file clipboard buttons."
        }
        "系统未能释放文件快捷键，请退出后重试。" => {
            "Could not release the shortcuts. Restart TwinDesk and retry."
        }
        "无法注册「共享所选文件」快捷键，请在「键盘」中更换组合。" => {
            "Share shortcut unavailable. Choose another in Keyboard."
        }
        "无法注册「粘贴对方文件」快捷键，请在「键盘」中更换组合。" => {
            "Paste shortcut unavailable. Choose another in Keyboard."
        }
        "对方尚未允许拖入，请检查对方的鼠标控制、接收文件和跨屏拖放设置。" => {
            "Check the peer’s mouse control, file receiving and drag-and-drop permissions."
        }
        "对方控制本机时，可以选中本机文件并拖回对方屏幕。" => {
            "The peer can drag files back to its screen while controlling this computer."
        }
        "对方已允许拖入。按住文件拖过屏幕边缘，在目标文件夹松开。" => {
            "Drag files across the screen edge and release in the destination folder."
        }
        "无法读取系统根证书" => "Cannot read system root certificates.",
        "无法初始化 TLS" => "Cannot initialize TLS.",
        "GitHub 安全连接失败，请检查系统时间和证书" => {
            "Secure connection to GitHub failed. Check system time and certificates."
        }
        "安装包下载地址不受信任" => "Untrusted download address.",
        "GitHub 限制了访问，请稍后重试" => "GitHub limited access. Retry later.",
        "发布文件已失效，请重新检查更新" => {
            "Package no longer available. Check for updates again."
        }
        "GitHub 返回异常状态，请稍后重试" => {
            "Unexpected response from GitHub. Retry later."
        }
        "下载中断，请重试" => "Download interrupted. Retry.",
        "响应超出大小限制" => "Response exceeds the size limit.",
        "安装包大小或 SHA-256 不符，已丢弃下载文件" => {
            "Size or SHA-256 mismatch. Download discarded."
        }
        "暂不支持本机平台" => "Unsupported platform.",
        "无法启动更新任务" | "无法启动更新任务，请重试" => {
            "Could not start the update. Retry."
        }
        "更新任务中断，请重试" => "Update interrupted. Retry.",
        "无法识别本机 Beta 版本，请查看发布记录" => {
            "Unknown local Beta version. Check the releases page."
        }
        "GitHub 发布信息格式有误" => "Invalid GitHub release data.",
        "近期发布中没有找到 Beta 版本" => "No recent Beta releases found.",
        "校验清单格式有误" => "Invalid checksum file.",
        "校验清单中的 SHA-256 无效或重复" => "Invalid or duplicate SHA-256 checksum.",
        "校验清单缺少对应的安装包" => "No checksum for this package.",
        "GitHub 摘要与校验清单不一致，请重新检查更新" => {
            "GitHub digest differs from the checksum file. Check for updates again."
        }
        "前台应用、剪贴板或连接已改变，未自动粘贴" => {
            "Paste stopped. The app, clipboard or connection changed."
        }
        "请在 3 秒内切到需要粘贴文件的应用" => {
            "Switch to the target app within 3 seconds."
        }
        "粘贴请求已过期，请重新复制" => "Paste expired. Copy the files again.",
        "未找到可粘贴的前台应用，请切到目标窗口后重试" => {
            "Switch to the target window and retry."
        }
        "无法为粘贴新建接收文件夹" => {
            "Could not create a receive folder for this paste."
        }
        "未及时确认全部文件，已停止自动粘贴。请检查接收文件夹。" => {
            "Paste stopped before all files were verified. Check the receive folder."
        }
        "请先处理上一次系统分享，再重新选择文件" => {
            "Finish the previous share, then select the files again."
        }
        "有系统分享待确认。请连接设备并开启发送文件，2 分钟内有效。" => {
            "Share pending. Connect and enable file sending within 2 minutes."
        }
        "系统分享已过期，请重新选择文件" | "请求过期或连接已改变，请重新选择文件" => {
            "Share expired or connection changed. Select the files again."
        }
        "这条记录已失效" => "This item is no longer available.",
        "无法解锁或读取加密记录，原文件未覆盖。本次新增记录仅在内存中保留。" => {
            "Cannot read encrypted history. The original file is intact. New items stay in memory."
        }
        "无法更新加密记录，磁盘上的内容可能仍是旧版本。" => {
            "Cannot save encrypted history. The copy on disk may be out of date."
        }
        "未能删除旧的加密记录，请检查配置目录权限。" => {
            "Cannot delete old history. Check profile folder permissions."
        }
        "收藏已占满容量，本条未记录" => "Favorites fill the history. Item skipped.",
        "最多可收藏 50 条记录" => "Save up to 50 favorites.",
        "已清空未收藏的记录" => "Cleared all except favorites.",
        "请输入应用名称或标识符，不要使用路径或通配符" => {
            "Enter an app name or ID without paths or wildcards."
        }
        "最多可排除 30 个应用" => "Exclude up to 30 apps.",
        "概览" | "设备概览" => "Overview",
        "连接" => "Connect",
        "鼠标" => "Mouse",
        "键盘" => "Keyboard",
        "登录与 UAC" => "Sign-in & UAC",
        "剪贴板" => "Clipboard",
        "文件共享" => "File sharing",
        "共享文件夹" | "共享目录" => "Shared folders",
        "文件夹同步" => "Folder sync",
        "通知" | "通知同步" => "Notifications",
        "网络诊断" | "诊断" | "诊断与权限" | "权限与诊断" => "Diagnostics",
        "通用" => "General",
        "设置" => "Settings",
        "启用" => "Enable",
        "关闭" => "Off",
        "显示 TwinDesk" => "Show TwinDesk",
        "通用设置…" => "General Settings…",
        "退出 TwinDesk" => "Quit TwinDesk",
        "请从打包的 TwinDesk.app 中设置登录启动。" => {
            "Set launch at login from the packaged TwinDesk.app."
        }
        "窗口风格" => "Window style",
        "玻璃" => "Glass",
        "简约" => "Simple",
        "连接时让对方共享网卡地址，在这里保存。断开后可向本地网络广播唤醒包。需对方硬件和系统已开启网络唤醒。" => {
            "Save the peer’s adapter addresses while connected. Wake-on-LAN must be enabled on the other computer."
        }
        "只读共享允许对方浏览和下载。双方都选择同步目录后，文件会自动互传，同名冲突保留两份。默认从另一端恢复单端删除的文件。" => {
            "Read-only sharing permits browsing and downloads. Choosing sync folders on both computers merges files, keeps both conflicting versions and restores one-sided deletions."
        }
        "请在「文件共享」设置中开启发送以共享目录、开启接收以下载。双向同步需要同时开启两项。" => {
            "In File sharing, enable sending to share folders or receiving to download. Sync requires both directions."
        }
        "启动时和每 12 小时检查 Beta 更新" => {
            "Check for Beta updates at startup and every 12 hours"
        }
        "自动下载默认关闭。安装包保存在下载目录的 TwinDesk 文件夹中，仍需本机确认安装。" => {
            "Automatic downloads are off by default. Packages in Downloads/TwinDesk require local installation approval."
        }
        "安装与回退" => "Install & roll back",
        "更多版本和发布说明" => "Versions and release notes",
        "查看 GitHub 发布记录" => "GitHub releases",
        "当前安装包未经发行签名和公证。SHA-256 仅核对文件完整性，请确认来源后再安装。" => {
            "These packages lack distribution signing and notarization. SHA-256 verifies integrity only. Check the source before installing."
        }
        "安装向导启动后 TwinDesk 将退出。安装结束时可重新启动。需要回退时请下载上一个版本并安装。" => {
            "TwinDesk quits when setup starts. You can relaunch after installation. To roll back, download and install the previous release."
        }
        "升级或回退前，请退出 TwinDesk，解压所选版本的 ZIP，将应用拖入「应用程序」并替换原版本。" => {
            "Quit TwinDesk, unzip the chosen version and replace the previous app in Applications."
        }
        "打开下载位置" => "Show download",
        "退出 TwinDesk，将所选版本的 tar.gz 解压到新目录，运行其中的 TwinDesk/TwinDesk。请保留 helpers 子目录。" => {
            "Quit TwinDesk, extract the selected tar.gz into a new directory and run TwinDesk/TwinDesk. Keep the helpers subdirectory."
        }
        "选择文件和文件夹发送，或拖到下方的发送区域。" => {
            "Choose files and folders or drag them into the send area below."
        }
        "双向键鼠与文件收发" => "Two-way input and file transfers",
        "未安装 · 键鼠不可用" => "Not installed · input sharing unavailable",
        "后台菜单不可用，关闭窗口将退出应用" => {
            "No tray menu available. Closing the window quits the app."
        }
        "左 Super" => "Left Super",
        "右 Super" => "Right Super",
        "恢复紧急停止键" => "Reset emergency shortcut",
        "检查失败" => "Check failed",
        "重试检查" => "Retry check",
        "重试下载" => "Retry download",
        "下载旧版" => "Download older version",
        "手动回退至" => "Roll back to",
        "后台下载" => "Download",
        "正在下载并核验" => "Downloading and verifying",
        "正在检查 GitHub 发布记录…" => "Checking GitHub releases…",
        "取消中…" => "Cancelling…",
        "已取消" => "Cancelled",
        "无法连接 GitHub，请检查网络后重试" => {
            "Cannot reach GitHub. Check your network and retry."
        }
        "请求超时，请检查网络后重试" => {
            "Request timed out. Check your network and retry."
        }
        "无法写入下载目录，请检查权限和磁盘空间" => {
            "Cannot write to Downloads. Check permissions and free space."
        }
        "下载目录已有同名文件，请先移走该文件再重试" => {
            "Move the existing file out of Downloads before retrying."
        }
        "请先在对方电脑上选择要发送的应用。系统横幅受通知权限与勿扰设置影响。" => {
            "Select apps on the sending computer first. System permissions and Do Not Disturb affect banners."
        }
        "正在监听。应用收到新通知后会出现在下面，勾选才会向对方提供应用标识。" => {
            "Apps appear below when they receive a notification. Select an app to share its ID."
        }
        "取消" => "Cancel",
        "刷新" => "Refresh",
        "移除" => "Remove",
        "复制" => "Copy",
        "重置" => "Reset",
        "选择…" => "Choose…",
        "更改…" => "Change…",
        "保存" => "Save",
        "接收" => "Receive",
        "发送" => "Send",
        "本机" => "This device",
        "对方" => "Peer",
        "已连接" => "Connected",
        "未连接" => "Not connected",
        "正在检查" => "Checking",
        "状态未知" => "Unknown",
        "已安装，未运行" => "Installed, not running",
        "服务已安装，当前未运行" => "Service installed, not running",
        "已登录模式正在运行" => "Running after sign-in",
        "已启用登录屏幕和 UAC" => "Sign-in screen and UAC enabled",
        "已开启" => "On",
        "已关闭" => "Off",
        "等待连接" => "Waiting for a connection",
        "请核对配对码" => "Check the pairing code",
        "配对码" => "Pairing code",
        "请核对两台电脑上的六位数字，相同才在两端确认。" => {
            "Confirm on both computers only if the six digits match."
        }
        "配对后对方可使用键鼠控制本机。" => {
            "The paired device can control this mouse and keyboard."
        }
        "配对后对方可使用鼠标控制本机。" => {
            "The paired device can control this mouse."
        }
        "配对后对方可控制本机，包括管理员窗口和 UAC 提示。" => {
            "The peer can control this PC, including administrator windows and UAC prompts."
        }
        "配对后对方可发送文件到本机接收目录。" => {
            "The peer can send files to your receive folder."
        }
        "拒绝" => "Decline",
        "数字相同" => "Codes match",
        "这台电脑" => "This computer",
        "复制本机连接地址" => "Copy address",
        "按地址连接" => "Connect by address",
        "对方的 IP 地址或 IP:端口" | "输入 IP 地址或 IP:端口" => {
            "IP address or IP:port"
        }
        "查找中…" => "Searching…",
        "附近的设备" | "附近设备" => "Nearby devices",
        "请在同一网络中的另一台电脑上打开 TwinDesk。" => {
            "Open TwinDesk on another computer on this network."
        }
        "接受邀请" => "Accept invitation",
        "键鼠在本机" => "Input is local",
        "正在控制对方" => "Controlling peer",
        "由对方控制" => "Controlled by peer",
        "断开连接" | "断开" => "Disconnect",
        "当前连接" => "Connection",
        "附近" => "Nearby",
        "重新连接" | "重连" => "Reconnect",
        "确认移除" => "Confirm removal",
        "忘记设备" => "Forget device",
        "已配对" => "Paired",
        "双向键鼠、文件收发与跨屏拖放" => "Two-way input, files and drag & drop",
        "选择接收目录…" => "Choose receive folder…",
        "一键开启" => "Enable all",
        "原生助手" => "System helper",
        "已安装" => "Installed",
        "未安装" => "Missing",
        "未安装 · 键鼠与跨屏拖放不可用" => {
            "Missing · Input and drag & drop unavailable"
        }
        "将指针移出屏幕边缘，切换到另一台电脑。" => {
            "Move past the screen edge to switch computers."
        }
        "在指针所在的电脑上输入。" => "Type on the computer under the pointer.",
        "在一台电脑上复制，在另一台电脑上粘贴。" => {
            "Copy on one computer and paste on the other."
        }
        "在两台电脑间拖放文件，或选择文件和文件夹发送。" => {
            "Drag across the edge or choose files and folders to send."
        }
        "共享鼠标" | "鼠标共享" => "Share mouse",
        "共享键盘" => "Share keyboard",
        "共享剪贴板" => "Share clipboard",
        "共享" => "Sharing",
        "使用本机控制对方" => "Control the other computer",
        "允许对方控制本机" => "Allow the other computer to control this one",
        "返回本机" => "Return here",
        "当前状态" => "Status",
        "屏幕" => "Displays",
        "对方电脑的位置" => "Peer position",
        "拖动灰色屏幕或点按方位，设置对方电脑的位置。" => {
            "Drag the gray screen or select a side to position the other computer."
        }
        "操作手感" => "Motion",
        "更多" => "More",
        "右侧" => "Right",
        "左侧" => "Left",
        "左右均可" => "Either",
        "上方" => "Above",
        "下方" => "Below",
        "默认" => "Default",
        "归零" => "Reset",
        "边缘阻力" => "Edge resistance",
        "无" => "None",
        "轻" => "Light",
        "强" => "Strong",
        "本机指针速度" | "指针速度" => "Pointer speed",
        "本机滚动速度" | "滚动速度" => "Scroll speed",
        "反转滚动方向" => "Reverse scrolling",
        "全屏时停留在本机" => "Stay here in full screen",
        "操作本机鼠标时收回控制权" => "Reclaim control on local mouse movement",
        "双击返回本机" => "Double-tap to return",
        "返回键位置" => "Key position",
        "前往开启" => "Enable…",
        "打开鼠标设置" => "Open mouse settings",
        "跨系统时交换 Ctrl 与 Command" | "交换 Ctrl 与 Command" => {
            "Swap Ctrl and Command"
        }
        "键盘切换" => "Keyboard switching",
        "修饰键" => "Modifiers",
        "共享本机剪贴板" => "Share this clipboard",
        "接收对方的剪贴板" => "Receive clipboard",
        "同步时机" => "Sync",
        "切换电脑时" => "On switch",
        "立即同步" => "Instant",
        "同步图片" => "Sync images",
        "写入本机剪贴板" => "Copy to clipboard",
        "选项" => "Options",
        "复制文本" => "Copy text",
        "最近" => "Recent",
        "收藏" => "Favorite",
        "清空" => "Clear",
        "发送与接收" => "Send & receive",
        "连接后即可发送文件" => "Connect to send files",
        "请开启发送文件" => "Enable file sending",
        "将文件或文件夹拖到这里发送" => "Drop files or folders here to send",
        "可一次发送多个项目" => "You can send multiple items",
        "发送文件" => "Send files",
        "选择文件…" => "Choose files…",
        "选择文件夹…" => "Choose folder…",
        "文件剪贴板" => "File clipboard",
        "复制给对方" => "Copy to peer",
        "发送已暂停" => "Sending paused",
        "正在双向传输" => "Sending and receiving",
        "正在接收" => "Receiving",
        "正在发送" => "Sending",
        "暂无传输" => "No transfers",
        "传输状态" => "Transfer status",
        "暂停发送" => "Pause",
        "继续发送" => "Resume",
        "取消全部传输" => "Cancel all",
        "在文件夹中显示" => "Show in folder",
        "同步系统剪贴板中的文件" => "Sync files on the system clipboard",
        "两端开启后，复制文件会自动传输到对方的接收目录。传完后用系统粘贴，支持右键菜单。" => {
            "Enable on both computers to transfer copied files automatically to the receiving folder. Once complete, paste as usual, including from the context menu."
        }
        "使用自定义文件快捷键" => "Use custom file shortcuts",
        "在电脑间拖动文件" => "Drag files between computers",
        "快捷键" => "Shortcuts",
        "传输" => "Transfers",
        "接收对方的文件" => "Receive files",
        "尚未选择" => "Not selected",
        "保存到" => "Save to",
        "登录时启动 TwinDesk" => "Launch TwinDesk at login",
        "关闭窗口后继续运行" => "Keep running when the window closes",
        "从任务栏通知区域打开窗口或退出 TwinDesk。" => {
            "Reopen or quit TwinDesk from the system tray."
        }
        "从菜单栏打开窗口或退出 TwinDesk。" => {
            "Reopen or quit TwinDesk from the menu bar."
        }
        "本机名称" => "Computer name",
        "启动与窗口" => "Startup & window",
        "跨屏输入" => "Cross-screen input",
        "共享触控板手势" => "Share trackpad gestures",
        "切换对方的输入法" => "Switch input source on the peer",
        "保留最近的传输记录" => "Keep recent transfers",
        "本机最多保留 50 条已完成的收发记录。关闭后清空记录，已接收的文件会保留。" => {
            "Keep up to 50 completed transfers. Disabling clears the list, not the files."
        }
        "用 Touch ID 解锁已配对的电脑" => "Unlock the paired computer with Touch ID",
        "确认登记…" => "Confirm enrollment…",
        "解锁…" => "Unlock…",
        "生物识别" => "Biometrics",
        "关于" => "About",
        "最近传输" => "Recent transfers",
        "清空记录" => "Clear history",
        "文件发送或接收完成后，记录会显示在这里。" => {
            "Completed transfers appear here."
        }
        "收起" => "Show less",
        "查看全部" => "Show all",
        "系统" | "跟随系统" => "System",
        "外观" => "Appearance",
        "主题色" | "强调色" => "Accent color",
        "浅色" => "Light",
        "深色" => "Dark",
        "语言" | "界面语言" => "Language",
        "自动重新连接" => "Reconnect automatically",
        "软件更新" => "Software update",
        "检查更新" => "Check for updates",
        "系统集成" => "System integration",
        "系统权限" => "Permissions",
        "首次使用" => "Getting started",
        "开始连接" => "Connect",
        "打开设置" => "Open settings",
        "辅助功能" => "Accessibility",
        "输入监控" => "Input monitoring",
        "已允许" => "Allowed",
        "未授权" => "Not granted",
        "网络" => "Network",
        "本机地址" => "Local addresses",
        "正在监听" => "Listening",
        "未就绪" => "Not ready",
        "连接诊断" => "Connection diagnostics",
        "往返延迟" => "Round-trip time",
        "发送速率" => "Upload rate",
        "接收速率" => "Download rate",
        "累计发送" => "Sent",
        "累计接收" => "Received",
        "复制诊断摘要" => "Copy diagnostics",
        "未配对" => "Not paired",
        "连接后显示" => "Available when connected",
        "请先连接另一台电脑" => "Connect another computer first",
        "选择" => "Choose",
        "输入要复制的文本" | "要复制的文本" => "Text to copy",
        "无网络连接" => "No network connection",
        "取消正在进行的连接或配对" => {
            "Cancel the current connection or pairing attempt"
        }
        "正在查找电脑…" => "Looking for computers…",
        "在上方选择一台电脑，或按地址连接。" => {
            "Select a computer above or connect by address."
        }
        "在「附近」选择一台电脑进行配对。" => "Choose a nearby computer to pair.",
        "在这里查看来自另一台电脑的通知。" => {
            "See notifications from your other computer."
        }
        "选择要与已配对电脑共享的文件夹。" => {
            "Choose folders to share with the paired computer."
        }
        "主题" => "Theme",
        "跟随系统时，外观随这台电脑的深浅色设置切换。" => {
            "System follows this computer’s appearance."
        }
        "蓝色" => "Blue",
        "靛蓝" => "Indigo",
        "紫色" => "Purple",
        "洋红" => "Magenta",
        "粉色" => "Pink",
        "红色" => "Red",
        "珊瑚色" => "Coral",
        "橙色" => "Orange",
        "绿色" => "Green",
        "青色" => "Teal",
        "天蓝" => "Sky",
        "棕色" => "Brown",
        "灰色" => "Gray",
        "左 Ctrl" | "左 Control" => "Left Ctrl",
        "右 Ctrl" | "右 Control" => "Right Ctrl",
        "左 Win" => "Left Win",
        "右 Win" => "Right Win",
        "左 Alt" => "Left Alt",
        "右 Alt" => "Right Alt",
        "左 Shift" => "Left Shift",
        "右 Shift" => "Right Shift",
        "左 Command" => "Left Cmd",
        "右 Command" => "Right Cmd",
        "左 Option" => "Left Option",
        "右 Option" => "Right Option",
        "垂直偏移（向下为正）" => "Vertical offset (+ down)",
        "水平偏移（向右为正）" => "Horizontal offset (+ right)",
        "请安装原生助手，并在系统设置中授予输入控制权限。" => {
            "Install the helper and allow input control in system settings."
        }
        "请开启共享鼠标，或在「键盘」页选择仅切换键盘。" => {
            "Enable mouse sharing or select keyboard-only switching in Keyboard."
        }
        "添加应用" => "Add app",
        "指定应用中停留在本机" => "Stay here in these apps",
        "当前台应用与列表中的文件名相同时，触边不切屏。" => {
            "Disable edge switching when a listed app is in front."
        }
        "添加应用…" => "Add app…",
        "推住边缘" => "Push against edge",
        "无阻力时立即切换" => "Switch immediately with no resistance",
        "立即" => "Now",
        "切换冷却" => "Switch cooldown",
        "1 秒" => "1 s",
        "按住键跨屏" => "Hold to cross",
        "两端预留边角" => "Reserve corners",
        "反转垂直滚动" => "Reverse vertical scrolling",
        "水平滚动" => "Horizontal scrolling",
        "跟随垂直" => "Match vertical",
        "正常" => "Normal",
        "反转" => "Reverse",
        "左右摇动鼠标或触控板返回本机" => "Shake the mouse or trackpad to return",
        "摇动力度" => "Shake strength",
        "双击切屏与紧急停止" => "Double-tap & emergency stop",
        "键盘设置" => "Keyboard settings",
        "触边切换" => "Edge switching",
        "停留本机" => "Stay here",
        "使用对方的鼠标或触控板时" => "When using the other mouse or trackpad",
        "收回控制" => "Reclaim control",
        "共享所选文件" => "Share selected files",
        "粘贴对方文件" => "Paste files from peer",
        "紧急停止" => "Emergency stop",
        "按下组合键…" => "Press keys…",
        "点按后录入新的组合键" => "Click to record a shortcut",
        "接收对方键盘输入时生效。单独指定的键优先于交换规则。" => {
            "Applies to incoming keystrokes. Individual mappings override swaps."
        }
        "对方的修饰键" => "Peer modifier",
        "左键映射" => "Left key",
        "右键映射" => "Right key",
        "恢复全部修饰键" => "Reset modifiers",
        "双击返回键" => "Double-tap key",
        "在本机双击时" => "Double-tap here",
        "不切换" => "Stay here",
        "切到对方" => "Switch",
        "仅切键盘" => "Keyboard only",
        "正在控制对方或被对方控制时，双击均可收回键鼠。" => {
            "Double-tap to reclaim input in either direction."
        }
        "紧急停止会中断控制。要恢复，请关闭鼠标和键盘共享后再开启。" => {
            "Emergency stop interrupts control. Turn mouse and keyboard sharing off and on to resume."
        }
        "恢复文件快捷键与紧急停止键" => "Reset file and emergency shortcuts",
        "输入法跟随键盘" => "Follow keyboard input source",
        "文件快捷键" => "File shortcuts",
        "刚刚" => "Just now",
        "仅复制到本机" => "Copy locally only",
        "取消收藏" => "Unfavorite",
        "删除" => "Delete",
        "搜索最近记录" => "Search recent items",
        "仅收藏" => "Favorites",
        "清空所有未收藏的记录" => "Clear all except favorites",
        "连接后可查看最近记录。" => "Connect to see recent items.",
        "没有匹配的记录。" => "No matching items.",
        "最近记录已关闭。" => "Recent items are disabled.",
        "已暂停记录，剪贴板仍可同步。" => {
            "History paused. Clipboard sync is still available."
        }
        "同步过的文本和图片会显示在这里。" => "Synced text and images appear here.",
        "点按记录仅复制到本机。清空时保留收藏。" => {
            "Click to copy locally. Clearing keeps favorites."
        }
        "应用" => "Apply",
        "按剪贴板所有者的程序名排除，多个名称用逗号分隔。" => {
            "Enter clipboard owner app names, separated by commas."
        }
        "按复制时的前台应用名称或包标识符排除，多个名称用逗号分隔。" => {
            "Enter foreground app names or bundle IDs, separated by commas."
        }
        "排除这些应用" => "Excluded apps",
        "排除的内容不发送、不记录。系统标记为私密的内容始终跳过。" => {
            "Excluded content is never sent or recorded. Private system items are always skipped."
        }
        "加密保存最近记录" => "Save encrypted history",
        "使用本机账户保护，关闭后删除已保存的记录。" => {
            "Protected by your local account. Turning this off deletes saved history."
        }
        "仅保留在内存中，断开连接后清除。" => {
            "Held in memory only until you disconnect."
        }
        "最大发送文本" => "Largest text item",
        "最近记录" => "Recent items",
        "10 条" => "10",
        "20 条" => "20",
        "50 条" => "50",
        "100 条" => "100",
        "暂停记录" => "Pause history",
        "继续同步，暂停期间不添加记录。" => {
            "Continue syncing without adding new items."
        }
        "重复复制时移至顶部" => "Move duplicates to the top",
        "包括截图，单张最多 10 MB。" => "Includes screenshots, up to 10 MB each.",
        "请先开启右上角的共享剪贴板。" => {
            "Enable clipboard sharing at the top right."
        }
        "连接后即可共享剪贴板。" => "Connect to share your clipboard.",
        "隐私与记录" => "Privacy & history",
        "启用双向同步" => "Enable two-way sync",
        "共享此目录" => "Share this folder",
        "下载到此处" => "Download here",
        "连接已改变，请重新操作" => "Connection changed. Try again.",
        "无法打开系统选择器" => "Cannot open the file picker",
        "双向同步" => "Two-way sync",
        "只读共享" => "Read-only sharing",
        "跟随重命名和删除" => "Sync renames and deletions",
        "查看恢复目录" => "Show recovery folder",
        "还没有归档文件" => "No archived files yet.",
        "两端已开启。旧名和已删除文件会移入恢复目录，本地修改优先保留。" => {
            "Enabled on both devices. Old names and deleted files move to recovery. Local edits take priority."
        }
        "两端都开启才生效。旧文件移入恢复目录，可手动移回来。" => {
            "Enable on both devices. You can restore archived files from the recovery folder."
        }
        "系统只读访问" => "Read-only system access",
        "需要系统支持 WebDAV，刷新或断开后停止。" => {
            "Requires WebDAV. Refreshing or disconnecting ends access."
        }
        "停止访问" => "Stop access",
        "重新打开" => "Reopen",
        "在系统中打开" => "Open in file manager",
        "未选择目录" => "No folder selected",
        "停止同步" => "Stop syncing",
        "取消共享" => "Stop sharing",
        "本机目录" => "Local folders",
        "连接配对设备后再选择目录。离线更改将在重连后比对。" => {
            "Connect before choosing folders. Offline changes are compared on reconnect."
        }
        "等待对方支持共享文件夹" => "Waiting for folder sharing support",
        "恢复" => "Resume",
        "全部暂停" => "Pause all",
        "对方尚未共享目录。" => "No folder shared yet.",
        "上一级" => "Up",
        "文件夹" => "Folder",
        "打开" => "Open",
        "下载…" => "Download…",
        "没有可浏览的项目" => "No items to browse",
        "上一页" => "Previous",
        "下一页" => "Next",
        "对方共享的目录" => "Shared with you",
        "发送本机的新通知" => "Send new notifications",
        "接收对方的新通知" => "Receive new notifications",
        "双方都选中同一应用后才同步。双方开启预览后，标题和正文可能含验证码，最多显示 180 个字符。" => {
            "Select the same app on both devices. If both enable previews, up to 180 characters of notification text may include verification codes."
        }
        "连接要授权的电脑后即可开启同步。" => {
            "Connect to the computer you want to authorize."
        }
        "等待对方桌面响应。登录节点和旧版不支持通知同步。" => {
            "Waiting for a compatible desktop. Sign-in nodes and older versions cannot sync notifications."
        }
        "将键鼠切回本机后才能更改授权。" => {
            "Return input to this computer to change permissions."
        }
        "连接后开始监听。" => "Listening starts when connected.",
        "未安装系统助手，无法读取通知。" => {
            "Install the helper to read notifications."
        }
        "系统助手尚未确认通知访问权限。" => {
            "Waiting for the helper to confirm notification access."
        }
        "正在监听。请在对方电脑上开启接收。" => {
            "Listening. Enable receiving on the other computer."
        }
        "发送时，系统助手需要完全磁盘访问权限来只读查询通知中心。仅接收无需此权限。" => {
            "Sending requires Full Disk Access for the helper to read Notification Center. Receiving does not require this permission."
        }
        "发送时，系统助手只读查询当前用户的 Windows 通知列表。" => {
            "The helper reads only the current user’s Windows notifications when sending."
        }
        "本机发送" => "Send from here",
        "本机接收" => "Receive here",
        "本次连接" => "This session",
        "有新通知" => "New notification",
        "最近通知" => "Recent notifications",
        "对方已接收" => "Accepted",
        "待对方允许" => "Awaiting approval",
        "充电中" => "Charging",
        "外接电源" => "Plugged in",
        "电池供电" => "On battery",
        "电源未知" => "Power unknown",
        "静音" => "Mute",
        "音量不可用" => "Volume unavailable",
        "读取本机状态…" => "Reading status…",
        "连接设置" => "Connection settings",
        "已连接 · 对方已关闭状态共享" => "Connected · Peer status sharing is off",
        "已连接 · 暂时无法读取对方状态" => {
            "Connected · Peer status temporarily unavailable"
        }
        "等待桌面响应 · 登录节点和旧版不支持" => {
            "Waiting for a compatible desktop"
        }
        "操作对方电脑" => "Control peer",
        "共享本机系统、电源和音量" => "Share system, power and volume",
        "允许对方调节本机音量和静音" => "Allow volume and mute controls",
        "允许对方锁屏、息屏和睡眠" => "Allow lock, display off and sleep",
        "本机授权" => "Local permissions",
        "本机助手尚未就绪，音量和快捷操作可能不可用。" => {
            "The helper is not ready. Volume and quick controls may be unavailable."
        }
        "请先将键鼠切回本机。" => "Return input to this computer first.",
        "共享本机网卡地址供对方唤醒" => "Share adapter addresses for Wake-on-LAN",
        "已保存对方网卡地址" => "Peer addresses saved",
        "尚未保存唤醒地址" => "No wake address saved",
        "更新地址" => "Update addresses",
        "保存地址" => "Save addresses",
        "唤醒" => "Wake",
        "正在发送…" => "Sending…",
        "已发送广播，等待设备上线。" => "Broadcast sent. Waiting for the device.",
        "无法发送广播，请检查本机网络。" => {
            "Could not broadcast. Check your network."
        }
        "本机未找到可共享的活动网卡。" => "No active adapter to share.",
        "网络唤醒" => "Wake-on-LAN",
        "音量" => "Volume",
        "取消静音" => "Unmute",
        "屏幕与电源" => "Display & power",
        "息屏" => "Display off",
        "锁屏" => "Lock",
        "睡眠" => "Sleep",
        "再次点击确认操作。睡眠可能中断连接。" => {
            "Click again to confirm. Sleep may disconnect the session."
        }
        "不可用的操作需要对方授权并启动系统助手。" => {
            "Unavailable controls require permission and the peer’s helper."
        }
        "请先在「剪贴板」开启共享，并允许相应的文件和剪贴板方向。" => {
            "Enable clipboard sharing and the matching file and clipboard directions."
        }
        "两端都开启系统文件同步后，直接复制文件，传输完成后在另一台电脑粘贴。手动发送可用「复制给对方」。" => {
            "With file sync on both computers, copy files and paste on the other computer once transferred. Copy to peer also works manually."
        }
        "要直接复制粘贴，请在两端的「文件共享 → 设置」开启「同步系统剪贴板中的文件」。也可手动复制给对方。" => {
            "Enable file clipboard sync under File sharing → Settings on both computers to copy and paste directly. You can also copy to the peer manually."
        }
        "仅在键鼠位于本机时生效，需开启共享剪贴板和相应的文件与剪贴板方向。" => {
            "Requires local input, clipboard sharing and the matching file and clipboard directions."
        }
        "跨屏拖放已关闭，仍可在「发送与接收」中选择文件。" => {
            "Drag and drop is off. You can still choose files under Send & receive."
        }
        "请开启共享鼠标，并至少选择一个控制方向。" => {
            "Enable mouse sharing in at least one direction."
        }
        "拖到对方需开启发送文件。" => {
            "Enable file sending to drag files to the other computer."
        }
        "跨屏拖放需要安装原生助手。" => {
            "Install the helper for cross-screen drag and drop."
        }
        "连接后，按住文件拖过屏幕边缘即可发送。" => {
            "Once connected, drag files past the screen edge to send."
        }
        "请先选择接收文件夹，再开启文件接收" => "Choose a receive folder first",
        "关闭并移除服务" => "Remove service",
        "启用已登录模式" => "Enable after sign-in",
        "已连接 · 登录与 UAC" => "Connected · Sign-in & UAC",
        "已连接 · 普通模式" => "Connected · Standard",
        "键鼠正由额外设备使用" => "Input is assigned to another device",
        "已紧急停止，请关闭后重新开启共享" => {
            "Emergency stop · Turn sharing off and back on"
        }
        "未开启键鼠共享或控制方向" => "Enable input sharing and a control direction",
        "未安装键鼠助手" => "Input helper not installed",
        "正在连接键鼠助手…" => "Connecting to the input helper…",
        "启用需在本机批准。获准控制本机的配对电脑也能操作管理员提示。" => {
            "Approve on this PC. A paired computer with control access can also respond to administrator prompts."
        }
        "普通键鼠可用。点击刷新可在键鼠回到本机后重试服务通道。" => {
            "Standard input is available. Refresh to retry the service when control returns to this PC."
        }
        "更改模式会取消正在进行的配对。" => {
            "Changing modes cancels pairing in progress."
        }
        "更改模式会暂时断开，完成后将尝试自动重连。" => {
            "Changing modes temporarily disconnects the session. TwinDesk will try to reconnect afterwards."
        }
        "更改模式会断开连接。自动重连已关闭，请在完成后手动连接。" => {
            "Changing modes disconnects the session. Auto-reconnect is off, so reconnect manually afterwards."
        }
        "等待设备连接" => "Waiting for a device",
        "普通模式" => "Standard mode",
        "撤销登录屏幕授权" => "Revoke sign-in access",
        "允许登录前控制…" => "Allow before sign-in…",
        "本机键鼠通道" => "Local input path",
        "上次服务连接未完成初始化" => {
            "The last service connection did not finish starting."
        }
        "上次服务通道在接通后中断" => {
            "The last service connection was interrupted after setup."
        }
        "登录与 UAC 服务" => "Sign-in & UAC service",
        "重启或注销后的登录屏幕" => "Sign-in screen after restart or sign-out",
        "本机配对设备" => "Paired device",
        "登录屏幕节点正在运行。" => "Sign-in node is running.",
        "已连接 · 正在读取对方状态…" => "Connected · Reading peer status…",
        "请先刷新登录与 UAC 服务状态" => "Refresh Sign-in & UAC status first.",
        "断开连接超时，未更改服务，请重试" => {
            "Disconnect timed out. Service unchanged. Try again."
        }
        "断开连接失败，未更改服务，请重试" => {
            "Could not disconnect. Service unchanged. Try again."
        }
        "上次远程操作遇到管理员窗口，键鼠已交还本机。请检查本机的登录与 UAC 通道。" => {
            "An elevated window blocked the last remote action. Control returned to this PC. Check the local Sign-in & UAC connection."
        }
        "已回到本机，请在管理员提示或锁屏界面使用本机键鼠" => {
            "Control returned. Use local input for the administrator prompt or lock screen."
        }
        "键鼠助手已重新启动，已收回控制" => {
            "Input helper restarted. Control returned."
        }
        "已接收对方的剪贴板文件，可直接粘贴" => "Files received. Paste as usual.",
        "已复制，等待对方接收剪贴板文件" => {
            "Copied. Waiting for the peer to receive files."
        }
        "正在接收对方的剪贴板文件…" => "Receiving clipboard files…",
        "剪贴板文件接收失败" => "Could not receive clipboard files.",
        "正在断开当前连接…" => "Disconnecting the current session…",
        "请在本机确认 Windows 管理员提示…" => {
            "Confirm the Windows administrator prompt on this computer…"
        }
        "请先配对，开启键鼠共享并允许对方控制本机" => {
            "Pair a device, enable keyboard and mouse sharing and allow this computer to be controlled first."
        }
        "请先断开连接或取消配对，再更改登录与 UAC 设置" => {
            "Disconnect or cancel pairing before changing Sign-in & UAC settings."
        }
        "允许配对的 Mac 用 Touch ID 解锁" => "Allow Touch ID unlock from the paired Mac",
        "仅支持局域网内已启用生物识别的兼容主机。先在对方的登录设置中添加此 Mac。" => {
            "Add this Mac in the peer’s sign-in settings. Requires a compatible host on the local network."
        }
        "移除登记…" => "Remove enrollment…",
        "添加 Mac…" => "Add Mac…",
        "锁屏解锁" => "Unlock",
        _ => return None,
    })
}
