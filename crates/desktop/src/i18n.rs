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
    text.replace("USB 串口直连", "USB serial")
        .replace("链路本地直连", "Link-local")
        .replace("局域网", "LAN")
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
    if let Some(n) = text
        .strip_prefix("已发送 ")
        .and_then(|s| s.strip_suffix(" 个文件"))
    {
        return format!("Files sent: {n}");
    }
    if let Some((index, name)) = text
        .strip_prefix("等待对方接收（")
        .and_then(|s| s.split_once("）："))
    {
        return format!("Waiting for the peer ({index}): {name}");
    }
    if let Some((total, failed)) = text
        .strip_prefix("本批 ")
        .and_then(|s| s.strip_suffix(" 个发送失败"))
        .and_then(|s| s.split_once(" 个文件，"))
    {
        return format!("Files: {total} · Failed: {failed}");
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

pub(crate) fn english(text: &str) -> Option<&'static str> {
    Some(match text {
        "两端都需开启共享剪贴板和文件同步，改完后请重新复制。" => {
            "Turn on clipboard sharing and file clipboard sync on both computers, then copy again."
        }
        "连接主电脑后再复制文件。" => {
            "Connect to the primary computer before copying files."
        }
        "在 Finder 按 ⌘C 复制本地文件后自动发送。" => {
            "Press ⌘C in Finder to copy local files and send them automatically."
        }
        "在资源管理器按 Ctrl+C 复制本地文件后自动发送。" => {
            "Press Ctrl+C in File Explorer to copy local files and send them automatically."
        }
        "尚不清楚对方是否自动发送文件，请在对方检查文件同步设置。" => {
            "Automatic sending is unconfirmed. Check file clipboard settings on the other computer."
        }
        "等本次文件写入本机剪贴板，再到 Finder 的目标文件夹按 ⌘V。" => {
            "Wait for these files to reach this clipboard, then press ⌘V in the destination folder in Finder."
        }
        "等本次文件写入本机剪贴板，再到资源管理器的目标文件夹按 Ctrl+V。" => {
            "Wait for these files to reach this clipboard, then press Ctrl+V in the destination folder in File Explorer."
        }
        "等本次文件写入本机剪贴板，再到目标文件夹粘贴。" => {
            "Wait for these files to reach this clipboard, then paste in the destination folder."
        }
        "上次已写入本机剪贴板。当前内容可能已变，请核对后再粘贴。" => {
            "The last copy reached this clipboard. Its contents may have changed. Check before pasting."
        }
        "文件剪贴板最近动态" => "Last file clipboard event",
        "手动复制与粘贴" => "Manual copy and paste",
        "剪贴板设置" => "Clipboard settings",
        "已取消写入系统文件剪贴板" => {
            "Writing files to the system clipboard was cancelled."
        }
        "正在写入系统文件剪贴板…" => "Writing files to the system clipboard…",
        "无法写入系统剪贴板" => "Could not write to the system clipboard.",
        "等待剪贴板文件超时" => "Timed out waiting for clipboard files.",
        "正在整理剪贴板文件…" => "Preparing clipboard files…",
        "无法准备剪贴板文件" => "Could not prepare clipboard files.",
        "复制已中断" => "Copy interrupted.",
        "文件清单过大，请分批复制" => {
            "The file list is too large. Copy fewer files at a time."
        }
        "已复制，等待对方粘贴" => "Copied. Waiting for the other computer to paste.",
        "对方的剪贴板文件已不可用" => {
            "The other computer’s clipboard files are no longer available."
        }
        "对方的文件清单已更换，请重新粘贴" => {
            "The file list changed on the other computer. Paste again."
        }
        "正在等待前面的剪贴板文件" => "Waiting for earlier clipboard files.",
        "粘贴目录不可用，请重新选择" => {
            "The destination folder is unavailable. Choose another folder."
        }
        "等待对方发送剪贴板文件" => {
            "Waiting for the other computer to send clipboard files."
        }
        "请先开启对应的文件与剪贴板权限并选择接收目录" => {
            "Allow file and clipboard sharing in this direction and choose a receiving folder."
        }
        "正在传输其他文件，请稍后再复制" => {
            "Other files are transferring. Copy again later."
        }
        "剪贴板文件已排队，正在等待发送" => "Clipboard files queued for sending.",
        "无法启动剪贴板文件读取任务" => "Could not start reading clipboard files.",
        "文件读取任务已中断" => "File reading was interrupted.",
        "对方已停止接收此批文件" => "The other computer stopped receiving this batch.",
        "文件传输中断，保存结果未知，请检查接收端" => {
            "Transfer interrupted. Check the other computer to see if the files were saved."
        }
        "文件传输已中断或被对方取消" => {
            "The transfer was interrupted or canceled by the other computer."
        }
        "对方未能接收全部剪贴板文件，请重新复制" => {
            "The other computer could not receive all clipboard files. Copy again."
        }
        "文件已传输，等待对方确认整批接收" => {
            "Files transferred. Waiting for the other computer to confirm the batch."
        }
        "对方接收失败，已停止发送此批文件" => {
            "The other computer could not receive this batch. Sending stopped."
        }
        "文件已传输，未收到对方的整批确认" => {
            "Files transferred. No batch confirmation received."
        }
        "已取消文件发送" => "File sending canceled.",
        "需要本机绝对路径" => "An absolute local path is required.",
        "无法读取所选文件" => "Could not read the selected file.",
        "文件名无效" => "Invalid file name.",
        "文件路径过长或目录层级过深" => {
            "The file path is too long or the folder is nested too deeply."
        }
        "无法访问所选文件" => "Could not access the selected file.",
        "所选目录已更改" => "The selected folder changed.",
        "无法打开所选目录" => "Could not open the selected folder.",
        "无法读取目录内容" => "Could not read the folder contents.",
        "选择的文件和目录过多" => "Too many files and folders selected.",
        "每批最多发送 10000 个文件" => "Send up to 10,000 files at a time.",
        "单个文件不能超过 16 TiB" => "Each file must be 16 TiB or smaller.",
        "无法确认源文件身份，请重新选择文件" => {
            "Could not verify the source file. Select it again."
        }
        "选择的文件过多" => "Too many files selected.",
        "没有可发送的普通文件，空目录和链接会被跳过" => {
            "No regular files to send. Empty folders and links are skipped."
        }
        "主设备方位" => "Primary position",
        "方位以本机为中心。选择另一台设备所在的方位会交换位置。" => {
            "Positions are relative to this computer. Choose an occupied side to swap the two devices."
        }
        "本次连接尚未启用额外触边" => "Edge switching to the extra computer is off",
        "已允许触边进入额外电脑" => "Edge switching to the extra computer is allowed",
        "请先切换到普通桌面助手再控制平板。" => {
            "Switch to the standard desktop helper before controlling the tablet."
        }
        "请先结束演示再控制平板。" => {
            "End the presentation before controlling the tablet."
        }
        "从对方屏幕左侧慢推返回本机" => {
            "Move slowly past the left edge of the other screen to return"
        }
        "从对方屏幕右侧慢推返回本机" => {
            "Move slowly past the right edge of the other screen to return"
        }
        "从对方屏幕上方慢推返回本机" => {
            "Move slowly past the top edge of the other screen to return"
        }
        "从对方屏幕下方慢推返回本机" => {
            "Move slowly past the bottom edge of the other screen to return"
        }
        "暂存架发给" => "Send shelf items to",
        "拖到这里发送给这台设备" => "Drop here to send to this device",
        "接收设备" => "Recipients",
        "请选择接收设备，可多选。单项发送和全部发送使用相同的选择。" => {
            "Select one or more recipients for individual items or the entire shelf."
        }
        "目标设备正在接收本机文件，请等当前发送结束。" => {
            "Wait for the current send to finish before sending more shelf items."
        }
        "接收设备选择已改变，请核对后再发送" => {
            "The selected recipients changed. Review them before sending."
        }
        "暂存架内容已改变，请核对后再发送" => {
            "The shelf changed. Review the items before sending."
        }
        "请核对接收端和下方传输状态，再点「继续发送」处理剩余项目。" => {
            "Check the receiving device and the status below, then click Resume to send the remaining items."
        }
        "进度暂时没有变化，请检查两端连接和发送方是否暂停。无需重复添加文件。" => {
            "No progress yet. Check both connections and whether the sender paused. No need to add the files again."
        }
        "等待保存确认超时，请检查接收端。继续时将跳过该文件，发送剩余项目" => {
            "Save confirmation timed out. Check the receiving device. Resume to skip this file and send the remaining items."
        }
        "暂停" => "Pause",
        "继续" => "Resume",
        "取消传输" => "Cancel transfer",
        "已复制到本机剪贴板" => "Copied to the local clipboard.",
        "发到最近" => "Send to Recent",
        "「发到最近」仅发送这条文字，不改写双方剪贴板。" => {
            "Send to Recent shares this text without changing either clipboard."
        }
        "连接、权限或记录已改变，请重新选择" => {
            "The connection, permissions or recent items changed. Select again."
        }
        "保留期限" => "Keep for",
        "不限" => "No limit",
        "1 天" => "1 day",
        "7 天" => "7 days",
        "30 天" => "30 days",
        "365 天" => "365 days",
        "缩短期限会清除过期的普通记录，收藏除外。离线时在下次连接后清理。" => {
            "Shorter limits delete older items except favorites. If offline, items are removed on the next connection."
        }
        "调整方位" => "Arrange",
        "完成" => "Done",
        "选择额外电脑" => "Select extra computer",
        "控制主设备" => "Control primary",
        "图中显示整体方位。已指定的屏幕边缘优先。" => {
            "The map shows the overall layout. Custom display edges take precedence."
        }
        "拖动设备或点按方位即可保存。" => {
            "Drag a device or click a side. Changes are saved immediately."
        }
        "本次最近接收" => "Recently received this session",
        "接收的文件已移动或无法访问，请在本机核对。" => {
            "The received file has moved or is unavailable. Check the local copy."
        }
        "正在检查本机文件…" => "Checking the local file…",
        "已在暂存架" => "On shelf",
        "显示完整路径" => "Show full paths",
        "隐藏完整路径" => "Hide full paths",
        "文件已接收" => "File received.",
        "手机或平板" => "Phone or tablet",
        "平板屏幕预览" => "Tablet screen preview",
        "平板 Deck · 本机音量" => "Tablet Deck · Computer volume",
        "平板正在播放" => "Tablet playback",
        "扫码配对" => "Pair with a QR code",
        "收起二维码" => "Hide QR code",
        "显示二维码" => "Show QR code",
        "手机或平板将作为主设备。已有电脑主连接时，请在「多设备」中单独邀请。" => {
            "Pair a phone or tablet as your primary device. Use Multiple Devices to invite one alongside a computer."
        }
        "仅限已邀请的手机连接文件通道，不会替换主设备。" => {
            "Only the invited phone can join this file channel. Your primary connection stays in place."
        }
        "仅限已邀请的 Android 平板连接，不会替换主设备。" => {
            "Only the invited Android tablet can join. Your primary connection stays in place."
        }
        "在同一局域网内，用手机或平板的 TwinDesk 扫码。" => {
            "Scan in TwinDesk on a phone or tablet on the same local network."
        }
        "首次配对请核对两端六位数字，完全相同后再分别确认。若未显示数字，请取消并改用附近设备。" => {
            "For initial pairing, compare all six digits and confirm on both devices. If the code is missing, cancel and use Nearby."
        }
        "二维码只包含设备名称、标识和局域网地址。请勿公开分享。" => {
            "This QR code contains only your device name, ID and local address. Keep it private."
        }
        "无法生成二维码，请改用附近设备。" => {
            "Could not create the QR code. Use Nearby instead."
        }
        "共享方向" => "Sharing directions",
        "设备" => "Device",
        "键鼠" => "Input",
        "文件" => "Files",
        "平板" => "Tablet",
        "需切换" => "Switch first",
        "需授权" => "Ask first",
        "等待中" => "Waiting",
        "仅鼠标" => "Mouse only",
        "仅键盘" => "Keys only",
        "使用中" => "In use",
        "仅手动" => "Manual only",
        "已暂停" => "Paused",
        "平板已允许鼠标和键盘。" => {
            "Mouse and keyboard access is enabled on the tablet."
        }
        "平板已允许鼠标。要打字，请在平板的「键盘」页打开共享。" => {
            "Mouse access is enabled. Turn on sharing under Keyboard on the tablet to type."
        }
        "请在平板的「光标」页打开共享，允许这台电脑使用鼠标和键盘。" => {
            "On the tablet, open Cursor and allow this computer to share its mouse and keyboard."
        }
        "请在平板「光标」页选择「受限」或「自动」，并为 TwinDesk 启用无障碍服务。" => {
            "Under Cursor on the tablet, choose Limited or Auto and enable TwinDesk in Accessibility."
        }
        "正在等待平板屏幕信息，请解锁平板并打开 TwinDesk。" => {
            "Waiting for display details. Unlock the tablet and open TwinDesk."
        }
        "请在 Android 系统无障碍设置中开启 TwinDesk，再打开平板的「光标」共享。" => {
            "Enable TwinDesk in Android Accessibility settings, then turn on Cursor sharing on the tablet."
        }
        "正在等待平板报告控制权限…" => "Waiting for tablet permissions…",
        "平板连接或控制权限已改变，请返回本机后重试。" => {
            "Tablet connection or permissions changed. Return here and try again."
        }
        "请先在鼠标设置中允许对方控制本机。" => {
            "Allow control of this computer in Mouse settings first."
        }
        "请选择已连接的平板" => "Select a connected tablet.",
        "平板尚未允许键鼠控制，请检查平板上的光标与无障碍设置。" => {
            "Check Cursor and Accessibility settings on your tablet to enable control."
        }
        "请先在「鼠标」中开启共享鼠标和允许对方控制本机。" => {
            "In Mouse settings, enable sharing and allow control of this computer."
        }
        "请解除键鼠锁定、停止手柄直通并使用普通桌面助手。" => {
            "Unlock input, stop gamepad passthrough and use the regular desktop helper."
        }
        "电脑控制平板" => "Computer controls tablet",
        "控制平板" => "Control tablet",
        "平板控制本机" => "Tablet controls this computer",
        "允许后请在 30 秒内打开平板的「遥控 → 触控板与键盘」。退出遥控页即收回授权。" => {
            "Open Remote → Touchpad and keyboard on the tablet within 30 seconds of granting access. Leaving Remote revokes it."
        }
        "允许本次控制" => "Allow once",
        "平板正在控制本机" => "Tablet is controlling this computer",
        "等待平板打开「遥控 → 触控板与键盘」…" => {
            "Waiting for Remote → Touchpad and keyboard on the tablet…"
        }
        "键鼠授权与当前设备不匹配，请重新选择目标" => {
            "Input permission does not match the device. Select the target again."
        }
        "平板控制超时，请打开 Android 的遥控页后重新允许" => {
            "Tablet access timed out. Open Remote on Android and allow control again."
        }
        "平板接管超时，请检查 Android 的无障碍服务和光标设置" => {
            "Could not take control. Check Accessibility and Cursor settings on Android."
        }
        "键鼠接管超时，请检查对方是否允许控制" => {
            "Control timed out. Check permissions on the other device."
        }
        "本机暂时无法接受平板控制，请检查键鼠权限和锁定状态" => {
            "This computer cannot accept tablet input. Check input permissions and locks."
        }
        "控制平板前，请在平板上打开「光标」共享。" => {
            "Turn on Cursor sharing on the tablet before taking control."
        }
        "USB 平板协作" => "Tablet sharing over USB",
        "额外电脑" => "Additional computer",
        "可切换键鼠目标、发送暂存文件。剪贴板仍与主设备同步。" => {
            "Switch input or send shelf items. The clipboard stays with the primary device."
        }
        "取消邀请" => "Cancel invitation",
        "在平板上打开 TwinDesk，首次配对请核对「· Tablet」邀请和配对码。若已连接另一台电脑，请先释放键鼠，等文件传完，再到平板「连接」页选择本机。" => {
            "Open TwinDesk on the tablet. Check the “· Tablet” invitation and codes when pairing. If another computer is connected, release input, finish transfers, then select this computer on the tablet’s Connection page."
        }
        "本次连接尚未启用平板触边" => "Tablet edge off for this session",
        "记住触边" => "Remember edge",
        "取消记住" => "Stop remembering",
        "记住这台平板的触边选择" => "Remember edge switching for this tablet",
        "重连后自动恢复触边。不会授权平板反控本机。" => {
            "Restores edge switching on reconnect. Remote control still requires approval."
        }
        "下次连接同一主设备和平板时自动启用，不记住互切或反控。" => {
            "Enable for this computer and tablet on reconnect. Shortcuts and remote control stay off."
        }
        "触边已开启 · 从本机左侧进入平板" => "Edge on · Move left to the tablet",
        "触边已开启 · 从本机右侧进入平板" => "Edge on · Move right to the tablet",
        "触边已开启 · 从本机上方进入平板" => "Edge on · Move up to the tablet",
        "触边已开启 · 从本机下方进入平板" => "Edge on · Move down to the tablet",
        "点「控制平板」可立即使用。想通过屏幕边缘来回移动，请点「启用触边」。" => {
            "Choose Control tablet to start now, or enable edge switching to move between screens."
        }
        "平板方位" => "Tablet position",
        "两台设备方位相同" => "Both devices are on the same side",
        "两台设备的相对位置" => "Relative positions",
        "两台设备方位相同，分开后可设置触边。" => {
            "Choose different sides for the two devices to enable edge switching."
        }
        "从指定侧的屏幕外缘进入额外设备。屏幕接缝不会触发切换。" => {
            "Cross the outer edge on the selected side. Seams between displays do not trigger a switch."
        }
        "要使用互切和快速穿屏，请先开启键盘共享。" => {
            "Enable keyboard sharing to use shortcuts and quick crossing."
        }
        "按 Ctrl+Shift+F12 或 Ctrl+Shift+鼠标中键，全部松开后切换。拖放或按住其他键时不可用。" => {
            "Press and release Ctrl+Shift+F12 or Ctrl+Shift+middle click to switch. Unavailable while dragging or holding other keys."
        }
        "Android 有线连接" => "Android over USB",
        "普通 USB 数据线即可。电脑需安装 adb，平板需打开 TwinDesk 并授权这台电脑进行 USB 调试。" => {
            "Use a USB data cable. Install adb on this computer, open TwinDesk on the tablet and authorize USB debugging for this computer."
        }
        "查找 USB 平板" => "Find USB tablet",
        "未发现已授权的 USB 平板。请解锁平板，确认 USB 调试授权后重新查找。" => {
            "No authorized USB tablet found. Unlock it and approve USB debugging, then try again."
        }
        "通过 USB 连接" => "Connect via USB",
        "平板设备或连接路径已改变，请重新连接" => {
            "The tablet or connection route changed. Please reconnect."
        }
        "无法确认 USB 转发，请检查数据线并重新查找 USB 平板" => {
            "USB forwarding could not be verified. Check the cable and scan for USB tablets again."
        }
        "CDC 原生" => "Native CDC",
        "等待已配对平板通过 USB 连接" => "Waiting for the paired tablet over USB",
        "USB 连接超时，请打开已配对平板上的 TwinDesk" => {
            "USB timed out. Open TwinDesk on the paired tablet."
        }
        "USB · 加密 WSS" => "USB · Encrypted WSS",
        "未找到 adb，请安装 Android SDK Platform-Tools" => {
            "adb not found. Install Android SDK Platform-Tools."
        }
        "无法读取 USB 设备，请检查 adb 和 USB 调试授权" => {
            "Cannot list USB devices. Check adb and USB debugging authorization."
        }
        "USB 设备已断开或已更换，请重新扫描" => {
            "USB device disconnected or changed. Scan again."
        }
        "平板连接参数无效" => "Invalid tablet connection settings.",
        "无法创建 USB 转发，请检查数据线并更新 adb" => {
            "Cannot forward over USB. Check the cable and update adb."
        }
        "请先在平板打开 TwinDesk 后重试" => "Open TwinDesk on the tablet, then retry.",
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
        "手机与平板" => "Phones & tablets",
        "连接到本机" => "Connect here",
        "平板协作" => "Tablet sharing",
        "忘记平板配对" => "Forget tablet",
        "仅传文件" => "Files only",
        "手动添加电脑" => "Add manually",
        "已选择平板，键鼠在本机" => "Tablet selected, input is local",
        "正在控制平板" => "Controlling tablet",
        "仅允许从本机控制平板" => "Control this tablet from this computer only",
        "请先移除原平板" => "Forget the other tablet first",
        "等待平板连接" => "Waiting for tablet",
        "已重新发送邀请，等待对方连接" => {
            "Invitation resent. Waiting for connection."
        }
        "未能重发，请确认设备仍在同一局域网" => {
            "Could not resend. Check that both devices are on the same LAN."
        }
        "平板邀请已超时" => "Tablet invitation expired",
        "主连接或共享权限已改变，请重新邀请平板" => {
            "Main session or sharing permissions changed. Invite the tablet again."
        }
        "平板或主连接已改变，请刷新后重试" => {
            "Tablet or main connection changed. Refresh and try again."
        }
        "请先移除原平板配对" => "Forget the previous tablet pairing first",
        "无法更新平板配对，请关闭平板连接后重试" => {
            "Close the tablet connection and try again."
        }
        "平板连接已关闭" => "Tablet connection closed",
        "重新邀请" => "Invite again",
        "多设备" => "Devices",
        "定时勿扰" => "Quiet hours",
        "按本机时间暂停横幅，已允许的通知仍会出现在最近通知中。" => {
            "Pause banners on a local schedule. Allowed notifications still appear in Recent."
        }
        "手动勿扰已开启，时段结束后仍会静音。" => {
            "Manual Do Not Disturb stays on after quiet hours end."
        }
        "当前在勿扰时段内" => "Quiet hours active",
        "当前不在勿扰时段内" => "Outside quiet hours",
        "队列繁忙，部分新通知未同步。" => {
            "The queue was busy. Some new notifications weren’t synced."
        }
        "无法确认本地时间或时段，已暂停横幅。" => {
            "Local time or schedule unavailable. Banners are paused."
        }
        "开始时间" => "Start time",
        "结束时间" => "End time",
        "保存时段" => "Save schedule",
        "次日" => "Next day",
        "请用 24 小时制填写时间，例如 22:00。" => {
            "Enter a 24-hour time such as 22:00."
        }
        "开始和结束时间不能相同。全天静音请使用上方的勿扰开关。" => {
            "Choose different start and end times. For all-day silence, turn on Do Not Disturb above."
        }
        "恢复横幅" => "Allow banners",
        "仅在窗口显示" => "Window only",
        "对方关闭" => "Peer off",
        "切换时" => "On switch",
        "不收图片" => "No images",
        "先选择这台设备，再切换键鼠。" => {
            "Select this device before switching input."
        }
        "切换键鼠时才发送。需要复制后就发送，请选择「立即同步」。" => {
            "Clipboard updates are sent when you switch input. Choose Instant to send them as soon as you copy."
        }
        "平板反控需在本机单独允许，每次连接都要重新授权。" => {
            "To let the tablet control this computer, grant access here for each connection."
        }
        "手机文件连接只收发文件。Android 平板可改用「平板协作」。" => {
            "Phone files supports file transfers only. For an Android tablet, use Tablet sharing."
        }
        "本机允许后仍需对方同意。「—」表示不支持。悬停查看限制原因，点按可前往对应设置。" => {
            "Both devices must allow sharing. A dash means unsupported. Hover over a restriction to see why, or click it to open the relevant settings."
        }
        "本机只切换键盘。要移动指针，请开启共享鼠标。" => {
            "Only the keyboard switches. Turn on mouse sharing to move the pointer."
        }
        "本机未开启键盘共享。" => "Keyboard sharing is off on this computer.",
        "演示勿扰暂停剪贴板自动发送。可在概览结束勿扰。" => {
            "Presentation mode pauses automatic clipboard sending. End it in Overview."
        }
        "请在诊断页检查键鼠助手和系统权限。" => {
            "Check the input helper and system permissions in Diagnostics."
        }
        "请开启「接收对方的剪贴板」。" => "Turn on Receive clipboard.",
        "请开启「接收对方的文件」。" => "Turn on Receive files.",
        "请检查额外设备的控制权限和键鼠助手状态。" => {
            "Check control permissions and the input helper for the additional device."
        }
        "额外电脑只接收本机发出的文件和键鼠操作。" => {
            "The additional computer can only receive files and input from this computer."
        }
        "对方尚未声明随手发能力。请在两台电脑使用支持此功能的桌面版。" => {
            "Drop is not available yet. Use a supported desktop version on both computers."
        }
        "通过文件共享直接发送给主设备，独立于文字消息。" => {
            "Send directly to the primary computer through File Sharing, separately from the text."
        }
        "虚线表示未连接设备的预设方位，不占用触边。" => {
            "Dashed outlines show saved positions. Disconnected devices do not reserve an edge."
        }
        "慢推返回本机。松开按键后快速推过黄色短线，可尝试直达另一台设备。" => {
            "Move slowly to return here. Release all keys and buttons, then push quickly past the yellow mark to try switching directly to the other device."
        }
        "主设备未连接，额外设备的键鼠切换暂不可用。" => {
            "Connect the primary device before switching input to an extra device."
        }
        "本次连接启用触边后，上半段进入主设备，中点及以下进入额外设备。" => {
            "Once edge switching is enabled for this session, use the upper half for the primary device and the midpoint or below for the extra device."
        }
        "上半段进入主设备，中点及以下进入额外设备。" => {
            "Use the upper half for the primary device and the midpoint or below for the extra device."
        }
        "本次连接启用触边后，左半段进入主设备，中点及右侧进入额外设备。" => {
            "Once edge switching is enabled for this session, use the left half for the primary device and the midpoint or farther right for the extra device."
        }
        "左半段进入主设备，中点及右侧进入额外设备。" => {
            "Use the left half for the primary device and the midpoint or farther right for the extra device."
        }
        "上半区" => "Upper half",
        "下半区" => "Lower half",
        "左半区" => "Left half",
        "右半区" => "Right half",
        "未声明" => "Unknown",
        "待本机" => "Enable here",
        "待对方" => "Await peer",
        "未读" => "Unread",
        "查看本次会话的未读消息。" => "View unread messages in this conversation.",
        "请在平板的 Drop 页点「本次开启」。" => {
            "Open Drop on the tablet and tap Enable once."
        }
        "请更新平板端 TwinDesk，并检查是否已开启 Drop 模块。" => {
            "Update TwinDesk on the tablet and check that the Drop module is enabled."
        }
        "发送已暂停，仍在接收" => "Sending paused · Receiving",
        "连接或传输状态已改变，请核对设备后重试。" => {
            "The connection or transfer changed. Check the device and try again."
        }
        "文件夹任务进行中" => "Folder task in progress",
        "管理设备" => "Manage devices",
        "返回" => "Back",
        "确认取消" => "Confirm cancel",
        "将取消主设备上的全部文件收发、文件夹传输和拖放，并清除续传断点。" => {
            "This cancels file and folder transfers and drag and drop with the primary device. Resume data will be cleared."
        }
        "将取消这台手机的全部文件收发和正在进行的导入。" => {
            "This cancels all file transfers and imports in progress with this phone."
        }
        "将取消这台设备的全部文件收发，并清除续传断点。" => {
            "This cancels file transfers with this device and clears its resume data."
        }
        "平板已连接。另一台手机可通过「仅传文件」同时在线。" => {
            "Tablet connected. Use Files only to connect a separate phone at the same time."
        }
        "本设备仅传文件。另一台 Android 平板可单独连接，使用键鼠和剪贴板。" => {
            "This device shares files only. Connect a separate Android tablet for mouse, keyboard and clipboard sharing."
        }
        "拖动设备可调整方位。" => "Drag a device to reposition it.",
        "拖到空位可移动，拖到另一台设备上可选择交换方位或同侧分区。" => {
            "Drag to an empty position to move. Drop on another device to swap positions or split the edge."
        }
        "拖入文件" => "Drop files here",
        "拖入文件 · 最多 64 项" => "Drop files · 64 max",
        "暂不可发" => "Unavailable",
        "两台设备位于相邻方向。快速穿屏会将指针移到目标屏幕中央。" => {
            "These devices are on adjacent edges. Fast crossing places the pointer in the center of the destination screen."
        }
        "两台设备共用一条边。快速穿屏会将指针移到目标屏幕中央。" => {
            "Both devices share one edge. Fast crossing places the pointer in the center of the destination screen."
        }
        "松开按键，快速推过返回边的中间三分之一，可在主设备和平板间互切。慢推或从其他位置退出可返回本机。" => {
            "Release all keys and buttons. Push quickly across the middle third of the return edge to switch between the primary device and tablet. Move slowly or cross elsewhere to return here."
        }
        "要使用互切和快速穿屏，请先在平板上允许键盘输入。" => {
            "Allow keyboard input on the tablet to use switching shortcuts and fast crossing."
        }
        "剪贴板发送目标" => "Clipboard destinations",
        "主设备和平板" => "Primary and tablet",
        "仅主设备" => "Primary only",
        "仅平板" => "Tablet only",
        "自动发送到" => "Automatically send to",
        "文件剪贴板仅支持主设备，请检查「剪贴板发送目标」。" => {
            "Clipboard files can only go to the primary device. Check Clipboard destinations."
        }
        "在「剪贴板发送目标」中选中这台设备。" => {
            "Select this device in Clipboard destinations."
        }
        "正在更新平板设置，请稍后再复制。" => {
            "Updating tablet settings. Wait until the update finishes before copying."
        }
        "已暂停自动发送。接收、手动发送和文件传输不受影响。" => {
            "Automatic sending is paused. You can still receive, send manually and transfer files."
        }
        "自动发送已关闭。请先在「剪贴板」中开启共享本机剪贴板。" => {
            "Automatic sending is off. Enable local sharing in Clipboard."
        }
        "平板发送受限，请检查「多设备连接」和「平板共享范围」。" => {
            "Sending to the tablet is restricted. Check multiple device connections and tablet sharing permissions."
        }
        "平板未连接，复制的内容不会改发给主设备。" => {
            "Tablet disconnected. Copied content will not be redirected to the primary device."
        }
        "按原有权限自动发送，切换目标后请重新复制。文件剪贴板仅支持主设备。" => {
            "Existing permissions apply. Copy again after switching destinations. Clipboard files are only supported on the primary device."
        }
        "额外电脑当前仅用于发送文件" => {
            "The extra computer is currently a file destination only."
        }
        "恢复键鼠位置" => "Restore input slot",
        "保留文件连接" => "Keep file connection",
        "电脑可继续接收本机文件。断开平板后可恢复电脑的键鼠位置。" => {
            "You can still send files to this computer. Disconnect the tablet to restore this computer as an input target."
        }
        "请先将键鼠切回本机并撤销触边和互切。" => {
            "Return control here and disable edge switching and shortcuts first."
        }
        "请等待文件传输完成。" => "Wait for file transfers to finish.",
        "恢复后仍需单独启用触边或切换键鼠目标。" => {
            "After restoring, enable edge switching or select the input target again."
        }
        "保留这台电脑的文件连接，腾出键鼠位置给平板。" => {
            "Keep this computer connected for files and use the tablet as an input target."
        }
        "平板使用键鼠位置，仍可添加一台电脑发送文件。" => {
            "The tablet is an input target. You can still add a computer for sending files."
        }
        "额外电脑 · 仅发送文件" => "Extra computer · Send files only",
        "转发各设备最近收到的一份文件。请核对文件名和接收设备。" => {
            "Forward the latest file received from each device. Check the filename and destination before sending."
        }
        "转发到…" => "Forward to…",
        "接收的文件已更改或无法访问，请重新选择。" => {
            "The received file changed or is inaccessible. Select it again."
        }
        "确认发送" => "Confirm send",
        "同侧分区" => "Split one edge",
        "在「平板共享范围」中允许这个方向。" => {
            "Enable this direction in Tablet sharing."
        }
        "平板共享范围" => "Tablet sharing",
        "向平板发送剪贴板" => "Send clipboard to tablet",
        "接收平板剪贴板" => "Receive clipboard from tablet",
        "允许平板同步图片" => "Include clipboard images",
        "向平板发送文件" => "Send files to tablet",
        "接收平板文件" => "Receive files from tablet",
        "只限制平板协作，重连后保留。电脑之间的共享不变，灰色项目需先开启对应的共享设置。" => {
            "These limits apply only to tablet sessions and persist after reconnecting. Enable the corresponding sharing settings to use unavailable options."
        }
        "关闭文件方向会取消平板在该方向上进行中的传输。" => {
            "Turning off a file direction cancels tablet transfers in that direction."
        }
        "随手发" => "Drop",
        "选择主设备或平板，分别互发文字和链接。" => {
            "Choose the primary computer or tablet to exchange text and links privately."
        }
        "先连接一台支持随手发的电脑。手机、平板和额外设备不会收到消息。" => {
            "Connect a computer that supports Drop. Messages stay between the two primary computers."
        }
        "演示或远程控制期间隐藏消息。结束演示并将键鼠切回本机后再操作。" => {
            "Messages are hidden during presentations or remote control. End the presentation and return control here."
        }
        "双方开启后即可发送。仅本次连接有效，任一端关闭或断线后清空。" => {
            "Both computers must enable Drop. Messages disappear when either side closes it or disconnects."
        }
        "对方已开启，确认后即可互发文字。" => {
            "The other computer is ready. Enable Drop here to exchange text."
        }
        "等待对方在「随手发」中开启。两台电脑都需要支持此功能。" => {
            "Waiting for the other computer to enable Drop. Both computers need this feature."
        }
        "本次会话已开启，最多保留 64 条。关闭或断线后清空。" => {
            "Active for this session. Keeps up to 64 messages until closed or disconnected."
        }
        "开启本次会话" => "Enable for this session",
        "结束会话" => "End chat",
        "输入文字或链接，最多 8 KiB" => "Text or link, up to 8 KiB",
        "仅发送文字，链接不会自动打开。" => {
            "Text only. Links never open automatically."
        }
        "发送队列繁忙，消息未发出，请重试。" => {
            "Send queue busy. Message was not sent. Please retry."
        }
        "请输入 8 KiB 以内的有效文字或链接。" => {
            "Enter valid text or a link up to 8 KiB."
        }
        "标为已读" => "Mark as read",
        "清空本机消息" => "Clear here",
        "显示更早消息" => "Show older messages",
        "我 · 已送达" => "Me · Delivered",
        "我 · 等待送达" => "Me · Awaiting delivery",
        "活动" => "Activity",
        "关闭窗口" => "Close Window",
        "前往" => "Go",
        "管理电脑和平板的连接、屏幕位置与键鼠控制方向。" => {
            "Connect computers and tablets, arrange displays and choose who controls each device."
        }
        "最近的剪贴板、通知和文件传输。" => {
            "Recent clipboard, notification and file activity."
        }
        "多设备连接" => "Multiple devices",
        "关闭额外连接后可停用。主连接和独立设备分别配对。" => {
            "Close extra sessions to turn this off. Each device pairs separately."
        }
        "自动查找电脑、手机和平板。选择设备后才连接，键鼠需要单独切换。" => {
            "Find computers, phones and tablets. Select one to connect, then switch input separately."
        }
        "手机或平板的局域网 IP" => "Phone or tablet LAN IP",
        "请输入手机或平板的局域网 IPv4 地址" => {
            "Enter the LAN IPv4 address of your phone or tablet."
        }
        "手机和平板独立配对，保留电脑主连接。Android 平板首次通过局域网配对，之后也可用 USB 数据线。" => {
            "Keep the desktop connection. Pair an Android tablet over the LAN first, then use a USB data cable if desired."
        }
        "请先退出旧的配对提示，在手机或平板上选择名称以「· Mobile」结尾的邀请。" => {
            "Dismiss old pairing prompts and accept the invitation ending in “· Mobile”."
        }
        "请在同一局域网的手机或平板上打开 TwinDesk。未发现时，输入移动设备的 IP 查找。" => {
            "Open TwinDesk on a phone or tablet on the same LAN. Enter its IP if it does not appear."
        }
        "按 IP 查找" => "Find by IP",
        "正在等待移动设备回应…" => "Waiting for mobile device…",
        "未收到回应。请检查 IP、移动端的本地网络权限和 Wi-Fi 设备隔离。" => {
            "No response. Check the IP, local network permission and Wi-Fi client isolation."
        }
        "主电脑连接后可启用平板协作。仅传文件可直接邀请。" => {
            "Connect your main computer to use tablet sharing. Files only is available independently."
        }
        "平板协作需退出演示模式，并使用普通桌面连接。" => {
            "Use a normal desktop session outside presentation mode."
        }
        "请在额外电脑卡片点「保留文件连接」或关闭连接，再使用平板协作。" => {
            "Choose Keep file connection on the extra computer card or close its connection before sharing with a tablet."
        }
        "平板协作将按本机设置同步剪贴板和收发文件。键鼠需 Android full 版和无障碍授权。" => {
            "Tablet sharing follows local clipboard and file settings. Input requires Android full with accessibility enabled."
        }
        "平板协作独立配对。请在 Android 端接受名称以「· Tablet」结尾的邀请并核对配对码。" => {
            "On Android, accept the invitation ending in “· Tablet” and verify the pairing code."
        }
        "请先退出旧的配对提示，保持平板上的 TwinDesk 在前台。" => {
            "Dismiss old pairing prompts and keep TwinDesk open on the tablet."
        }
        "请在 Android 上将输入方式改为自动或无障碍服务。" => {
            "Select automatic or accessibility input on Android."
        }
        "Android 无障碍服务已就绪，可切换键鼠目标。" => {
            "Android accessibility is ready. You can switch input targets."
        }
        "键鼠需要 Android full 版，并在系统无障碍设置中开启 TwinDesk。" => {
            "Install Android full and enable TwinDesk in Accessibility settings for input."
        }
        "手机文件" => "Phone files",
        "已邀请" => "Invited",
        "用作主连接" => "Use as main device",
        "已用作主连接" => "Main device",
        "仅传文件可用下方「手机与平板」" => {
            "For files only, use Phones & tablets below"
        }
        "请在「手机与平板」中连接，保留主配对。" => {
            "Use Phones & tablets to keep your main pairing."
        }
        "请先处理主连接的配对请求。" => "Respond to the main pairing request first.",
        "请与手机核对六位数字。此配对仅用于文件收发。" => {
            "Check all six digits on the phone. This pairing is for files only."
        }
        "手机单独配对，不影响主连接。沿用「文件共享」的收发开关和接收目录。" => {
            "Pair a phone separately and keep your main connection. File sharing settings and the receive folder apply."
        }
        "请在手机上打开 TwinDesk，选择名称以「· Mobile」结尾的电脑。" => {
            "In TwinDesk on the phone, select the computer whose name ends in “· Mobile”."
        }
        "请先在「文件共享」开启发送或接收文件。" => {
            "Enable sending or receiving in File sharing first."
        }
        "请在同一局域网的手机上打开 TwinDesk。" => {
            "Open TwinDesk on a phone on this network."
        }
        "仅移除手机文件配对" => "Forget the file pairing only",
        "请先移除原手机" => "Forget the other phone first",
        "邀请手机" => "Invite phone",
        "发送暂存架给手机" => "Send shelf to phone",
        "取消手机传输" => "Cancel phone transfers",
        "将发送暂存架中的全部项目，请先核对文件和接收设备。" => {
            "Check the files and recipient first. All items on the shelf will be sent."
        }
        "发送给主设备" => "Send to main device",
        "无法读取手机配对" => "Cannot read the phone pairing.",
        "无法移除手机配对" => "Cannot remove the phone pairing.",
        "未能发出邀请，请刷新后重试" => {
            "Could not send the invitation. Refresh and try again."
        }
        "等待手机连接" => "Waiting for the phone",
        "手机文件连接已中断" => "Phone file connection interrupted",
        "手机邀请已超时" => "Phone invitation timed out",
        "手机文件服务不可用" => "Phone file sharing unavailable",
        "等待对方确认…" | "已确认，等待对方确认" => {
            "Waiting for the other device to confirm…"
        }
        "会话繁忙或已结束" => "Session busy or closed",
        "文件已加入发送队列" => "Files queued",
        "已取消文件传输" => "File transfer cancelled",
        "已暂停文件发送" => "Sending paused",
        "继续发送文件" => "Sending resumed",
        "对方已暂停发送" => "The sender paused the transfer.",
        "对方已继续发送" => "The sender resumed the transfer.",
        "对方已取消发送" => "The sender cancelled the transfer.",
        "对方已取消接收" => "The recipient cancelled the transfer.",
        "对方不允许接收文件" => "Receiving files is disabled on the other device.",
        "文件发送已关闭" => "Sending files is disabled.",
        "发送队列已满或选择的文件过多" => {
            "The send queue is full or too many files were selected."
        }
        "文件发送超时，已取消此批文件" => "Transfer timed out. Batch cancelled.",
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
        "关闭互切" => "Disable shortcut",
        "启用互切" => "Enable shortcut",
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
        "请先结束活动任务、取回键鼠并关闭手机文件和额外连接，旧版安装包还需断开主连接" => {
            "Finish active tasks, return input here and close Phone files and any extra connection. Older installers also require disconnecting the main device."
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
        "无法保存同步索引，已暂停双向同步，稍后自动重试" => {
            "Couldn’t save the sync index. Two-way sync is paused and will retry automatically."
        }
        "上次同步索引未保存，请检查目录权限和可用空间" => {
            "The last sync index wasn’t saved. Check folder permissions and free space."
        }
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
        "对方暂时无法提供同步清单" => {
            "The peer cannot provide its sync inventory right now."
        }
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
        "退出 TwinDesk，解压 ZIP 后替换「应用程序」中的旧版本。重开后请在「诊断」检查辅助功能和输入监控。" => {
            "Quit TwinDesk, unzip the download and replace the app in Applications. Reopen it and check Accessibility and Input Monitoring in Diagnostics."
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
        "两端都需开启共享剪贴板和此选项。复制文件后将自动传输到对方的接收目录。" => {
            "Enable clipboard sharing and this option on both computers. Copied files transfer automatically to the receiving folder."
        }
        "本机发送需开启「共享本机剪贴板」和「发送文件」。" => {
            "To send, turn on Share this clipboard and Send files on this computer."
        }
        "演示期间暂停自动发送文件。" => {
            "Automatic file sending is paused during presentations."
        }
        "对方未接收文件。拖放与文件复制分别设置，改完后请重新复制。" => {
            "The peer is not receiving files. Drag and drop has separate settings. Copy again after changing them."
        }
        "对方未自动发送文件。请在对方重新复制，传完后再粘贴。" => {
            "The peer is not sending files automatically. Copy again there and wait for the transfer before pasting."
        }
        "对方未开启文件剪贴板收发。请在对方的「剪贴板」开启「同步系统剪贴板中的文件」，检查收发方向后重新复制。" => {
            "The other computer is neither sending nor accepting clipboard files. Enable Sync files on the system clipboard under Clipboard there, check both directions and copy again."
        }
        "对方未接收文件，请在对方开启文件同步和接收权限。" => {
            "The peer is not accepting files. Check file clipboard sync and receiving permissions there."
        }
        "复制后自动发送文件，请等传输完成再粘贴。" => {
            "Copied files are sent automatically. Wait for the transfer to finish before pasting."
        }
        "复制后切换到对方电脑才会发送文件。" => {
            "After copying, switch to the other computer to send the files."
        }
        "本机接收需开启「接收对方的剪贴板」和「接收对方的文件」。" => {
            "To receive, turn on Receive clipboard and Receive files on this computer."
        }
        "对方未自动发送文件，请检查对方的文件同步、发送权限和演示模式。" => {
            "The peer is not sending files automatically. Check its file clipboard, sending permissions and presentation mode."
        }
        "在对方电脑开启同一选项后重新复制，传完即可在本机粘贴。" => {
            "Enable this option on the peer too. Copy again there, then paste here once the transfer finishes."
        }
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
        "网线或 USB4 网络直连" => "Ethernet or USB4 network only",
        "USB 串口直连" => "USB serial connection",
        "扫描串口" => "Scan ports",
        "重新扫描" => "Rescan",
        "扫描中…" => "Scanning…",
        "发起连接" => "Connect",
        "波特率" => "Baud rate",
        "两端选择相同速率。先在一端等待，再从另一端发起连接。" => {
            "Choose the same speed on both computers. Start listening on one, then connect from the other."
        }
        "支持 USB 2.0 串口桥接线或设备模式。普通线无法直连两台 USB 主机。" => {
            "Supports USB 2.0 serial bridges and configured USB serial gadgets. A plain cable cannot link two USB hosts."
        }
        "未发现串口。USB4 电脑请用上方的网络直连，Android 平板请在「手机与平板」配对。" => {
            "No serial ports found. Use direct networking for USB4 computers. Pair Android under Phones and tablets."
        }
        "仅原生 USB CDC 两端可选「CDC 原生」。请勿选择调试器、控制板或其他外设。" => {
            "Select Native CDC only for native USB CDC endpoints. Avoid debuggers, controllers and other peripherals."
        }
        "无法读取 USB 串口列表" => "Unable to list USB serial ports",
        "USB 串口已变化，请重新扫描" => "USB serial port changed. Scan again.",
        "无法打开 USB 串口，请检查驱动、权限和端口占用" => {
            "Cannot open the port. Check the driver, access permissions and other apps using the port."
        }
        "正在连接 USB 串口…" => "Connecting over USB serial…",
        "正在等待 USB 连接，请在另一端点击「发起连接」" => {
            "Listening on USB. Click Connect on the other computer."
        }
        "USB 握手超时，请先在另一端点击等待" => {
            "USB handshake timed out. Start listening on the other computer first."
        }
        "USB 握手失败，请核对两端速率和角色" => {
            "USB handshake failed. Check both speeds and roles."
        }
        "等待 USB 连接超时" => "Timed out waiting for USB",
        "请先结束当前连接或操作，再使用 USB 串口" => {
            "End the current session or operation before using USB serial."
        }
        "有线直连" => "Wired direct connection",
        "本机直连地址" => "Local direct address",
        "等待直连网卡" => "Waiting for an adapter",
        "切换前请先断开主连接或取消配对。" => {
            "Disconnect the main session or cancel pairing before switching."
        }
        "用 USB4、雷雳或网线连接两台电脑。开启后仅用直连地址，自动查找附近设备。" => {
            "Use a USB4, Thunderbolt or Ethernet cable. Turn on to restrict connections to link-local addresses and find nearby devices."
        }
        "等待 169.254 地址。请检查雷雳网桥或 USB4 网络适配器，普通充电线无法直连。" => {
            "Waiting for a 169.254 address. Check Thunderbolt Bridge or the USB4 network adapter. A charging-only cable will not work."
        }
        "已检测到本机直连地址。请选择下方设备，或在另一台电脑上输入本机地址。" => {
            "Local link address detected. Choose a device below or enter this address on the other computer."
        }
        "正在查找直连电脑…" => "Looking for a directly connected computer…",
        "两端都显示 169.254 地址后，可手动连接。若使用 Windows 和 Mac，建议从 Windows 输入 Mac 的地址。" => {
            "When both computers show 169.254 addresses, connect manually. For Windows and Mac, enter the Mac address on Windows."
        }
        "有线直连仅接受 169.254.x.x 地址" => {
            "Wired direct mode requires a 169.254.x.x address"
        }
        "请先断开主连接或取消配对，再切换直连模式" => {
            "Disconnect or cancel pairing before switching direct mode"
        }
        "直连设置未生效，请重启并核对设置" => {
            "Direct mode was not applied. Restart and check your settings."
        }
        "未检测到直连地址，请检查线缆和网卡" => {
            "No direct address detected. Check the cable and adapter."
        }
        "请输入对方的直连地址" => "Enter the other computer’s direct address",
        "无法选择直连网卡" => "Cannot select the direct adapter",
        "直连网卡已断开" => "Direct adapter disconnected",
        "无法读取直连网卡" => "Cannot read the direct adapter",
        "自动重新连接" => "Reconnect automatically",
        "软件更新" => "Software update",
        "检查更新" => "Check for updates",
        "系统集成" => "System integration",
        "键鼠共享缺少「辅助功能」和「输入监控」权限。" => {
            "Allow Accessibility and Input Monitoring to share your keyboard and mouse."
        }
        "键鼠共享缺少「辅助功能」权限。" => {
            "Allow Accessibility to share your keyboard and mouse."
        }
        "键鼠共享缺少「输入监控」权限。" => {
            "Allow Input Monitoring to share your keyboard and mouse."
        }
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
        "设备诊断" => "Device diagnostics",
        "不可用" => "Unavailable",
        "鼠标和键盘" => "Mouse and keyboard",
        "允许收发文件" => "Send and receive files",
        "仅接收文件" => "Receive files only",
        "文件收发已关闭" => "File transfers off",
        "秒前" => "s ago",
        "等待采样" => "Waiting for a sample",
        "网络采样" => "Network sample",
        "网络采样暂未更新，显示的是上次读数。" => {
            "No recent network sample. Showing the last reading."
        }
        "等待新采样" => "Waiting for a fresh sample",
        "本机控制设置" => "Local controls",
        "对方接收能力" => "Peer accepts",
        "本机文件权限" => "Local file permissions",
        "平板鼠标已就绪，键盘权限未声明。" => {
            "The tablet mouse is ready. Keyboard access is unknown."
        }
        "尚未收到对方的键鼠设置。旧版可能不提供这项信息。" => {
            "Waiting for the peer’s input settings. Older versions may not report them."
        }
        "对方暂不接受控制。请在对方电脑检查共享开关、锁定状态和助手是否就绪。" => {
            "The peer isn’t accepting control. Check sharing, input lock and helper status on that computer."
        }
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
        "恢复默认修饰键映射" => "Restore default modifier mappings",
        "切回本机后按键异常" => "Unexpected key behavior after returning",
        "前往诊断" => "Open diagnostics",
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
        "检查修饰键" => "Check modifiers",
        "检查时 Windows 未报告有修饰键按下。" => {
            "Windows reported no modifiers down at the time of the check."
        }
        "检查时 Windows 报告按下的键" => "Keys reported down at the time of the check",
        "请先收回键鼠、停止手柄直通并退出演示模式。" => {
            "Return input to this computer, stop gamepad passthrough and exit presentation mode first."
        }
        "若已松手，请单独按下再松开上面显示的键，然后重新检查。" => {
            "If you’ve let go, tap and release each listed key separately, then check again."
        }
        "松开 Ctrl、Shift、Alt 和 Win 后，用鼠标点击检查。只检查一次，不会模拟按键。" => {
            "Release Ctrl, Shift, Alt and Win, then click with your mouse. This is a one-time check. It won't simulate keystrokes."
        }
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
        "对方的剪贴板文件清单无效，请重新复制" => {
            "Invalid clipboard file list. Copy the files again."
        }
        "无法创建剪贴板暂存目录，请检查文件接收目录及写入权限" => {
            "Could not stage clipboard files. Check the receiving folder and write permissions."
        }
        "剪贴板文件接收中断，请重新复制" => {
            "Clipboard file transfer interrupted. Copy the files again."
        }
        "剪贴板暂存文件已变化或无法访问，请重新复制" => {
            "Staged clipboard files changed or are inaccessible. Copy the files again."
        }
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
        "主设备" => "Primary",
        "第三台" => "Extra",
        "请先返回本机再调整布局。" => "Return control here before editing the layout.",
        "拖动任一设备调整方位，拖到另一台上可交换位置。点按空位移动主设备。偏移只影响主设备。" => {
            "Drag either peer to move it or drop it on the other to swap. Click an empty spot to move the primary peer. Offset applies only to the primary peer."
        }
        "电脑布局" => "Computer layout",
        "请先连接主设备。" => "Connect the primary peer first.",
        "请先返回本机再切换目标。" => "Return here to switch targets.",
        "请等待服务操作完成。" => "Wait for the service operation to finish.",
        "在「鼠标」中开启共享鼠标和使用本机控制对方。" => {
            "In Mouse, enable mouse sharing and control of the other computer."
        }
        "请先在「鼠标」中解除锁定。" => "Unlock input in Mouse first.",
        "请先停止手柄直通。" => "Stop gamepad forwarding first.",
        "两台电脑方位相同，分开后可设置触边。" => {
            "Place peers on different sides to use a second edge."
        }
        "额外触边需要普通桌面助手。" => {
            "A second edge requires the standard desktop helper."
        }
        "请先关闭蓝牙键鼠。" => "Turn off Bluetooth input first.",
        "请先清除逐屏映射。" => "Clear individual display mappings first.",
        "请确认主设备已允许控制，且双方的键鼠助手已就绪。" => {
            "Check that the primary peer allows control and both input helpers are ready."
        }
        "请检查屏幕连接和助手状态，并停止手柄控制。" => {
            "Check the display connection and helper status, and stop gamepad control."
        }
        "交换方位" => "Swap sides",
        "移到对面" => "Move extra opposite",
        "两台电脑的相对位置" => "Peer positions",
        "两台电脑方位相同" => "Peers share a side",
        "调整布局或手动切换目标会关闭本次触边和互切。" => {
            "Changing the layout or selecting a target manually disables the second edge and shortcut."
        }
        "切换目标后，再点按「立即接管」或从对应边缘进入。" => {
            "Select this target, then click Take control or cross its edge."
        }
        "正在控制第三台电脑" => "Controlling the extra computer",
        "第三台电脑已选中，键鼠在本机" => "Extra computer selected · Input is local",
        "正在交接键鼠…" => "Switching input…",
        "互切两台远端" => "Switch between peers",
        "三台电脑均需开启键盘共享。控制任一远端时，按 Ctrl+Shift+F12 或 Ctrl+Shift+鼠标中键，全部松开后切换。拖放或按住其他键时不可用。" => {
            "Enable keyboard sharing on all three computers. While controlling either peer, press Ctrl+Shift+F12 or Ctrl+Shift+middle click. Release all keys and buttons to switch. Unavailable while dragging or holding other keys."
        }
        "按下并松开 Ctrl+Shift+F12 或 Ctrl+Shift+鼠标中键可直接控制主设备。" => {
            "Press and release Ctrl+Shift+F12 or Ctrl+Shift+middle click to control the primary peer."
        }
        "搜索文件名或相对路径" => "Search name or relative path",
        "最近归档" => "Newest",
        "大文件优先" => "Largest",
        "另存到…" => "Save to…",
        "保存归档副本" => "Save archived copy",
        "恢复副本会参与同步。另存到其他位置可单独保留副本。同名时自动编号。" => {
            "Restored copies sync. Save elsewhere to keep a separate copy. Name conflicts are numbered."
        }
        "请选择同步目录和共享目录以外的位置" => {
            "Choose a location outside the synced and shared folders."
        }
        "恢复位置已改变" => "The restore destination has changed.",
        "归档选择已过期" => "This version is no longer available. Refresh the list.",
        "归档文件已改变" => "The archived file has changed.",
        "归档记录过多，请在恢复目录中整理" => {
            "Too many versions. Organize the recovery folder to continue."
        }
        "手机相册" => "Phone gallery",
        "仅本次连接浏览照片和视频，手机可能从云端下载。" => {
            "Browse for this session only. The phone may download items from the cloud."
        }
        "浏览相册" => "Browse photos",
        "关闭相册" => "Close gallery",
        "正在读取手机相册…" => "Loading phone gallery…",
        "请在手机上确认照片权限。" => "Allow photo access on your phone.",
        "请在手机系统设置中允许 TwinDesk 访问照片后刷新。" => {
            "Allow TwinDesk to access photos in your phone settings, then refresh."
        }
        "仅显示手机已授权的照片和视频。" => {
            "Only permitted photos and videos are shown."
        }
        "请求照片权限" => "Request photo access",
        "视频" => "Video",
        "照片" => "Photo",
        "导入原件" => "Import original",
        "手机相册响应超时，请刷新。" => {
            "Phone gallery timed out. Refresh to try again."
        }
        "手机连接繁忙，请重试。" => "The phone connection is busy. Try again.",
        "已请求原件，请在手机文件传输中查看接收结果。" => {
            "Original requested. Check the phone transfer status for the result."
        }
        "手机已关闭相册共享。" => "Gallery sharing was turned off on the phone.",
        "手机相册列表无效，请刷新。" => {
            "Invalid phone gallery list. Refresh to try again."
        }
        "手机没有可显示的照片或视频。" => "No photos or videos are available.",
        "已连接 · ReZume 网页接续" => "Connected · ReZume web links",
        "已连接 · 等待对方声明可用功能" => {
            "Connected · Waiting for available features"
        }
        "连接主设备后，可发送网页、在线文档和带进度的视频链接。" => {
            "Connect your main device to share pages, online documents or video links with timestamps."
        }
        "对方尚未声明链接接续能力。原版客户端请开启 ReZume。" => {
            "Link sharing is not available yet. On the original client, turn on ReZume."
        }
        "从剪贴板填入" => "Paste link",
        "剪贴板中需要一条完整的 HTTP 或 HTTPS 链接" => {
            "Copy a single HTTP or HTTPS link first."
        }
        "请让对方在 ReZume 中开启接收网页。" => {
            "Ask the other device to allow incoming web links in ReZume."
        }
        "待打开 · 保留 10 分钟，断开即清空" => {
            "Pending · Expires in 10 minutes or on disconnect"
        }
        "全部忽略" => "Dismiss all",
        "全部" => "All",
        "文本" => "Text",
        "图片" => "Images",
        "双向" => "Both",
        "已选" => "Selected",
        "多选文本" => "Select texts",
        "合并复制" => "Copy together",
        "合并复制按点选顺序换行，仅复制到本机。" => {
            "Copy locally in selection order, separated by line breaks."
        }
        "所选记录已变化，请取消后重新选择" => {
            "Selection changed. Cancel and select again."
        }
        "合并后超过 256 KiB，请减少所选文本" => {
            "Combined text exceeds 256 KiB. Select fewer entries."
        }
        "请选择 2 至 20 条文本" => "Choose 2 to 20 text entries.",
        "清空输入" => "Clear input",
        "写入后将按剪贴板设置同步。" => {
            "Your clipboard sync settings apply to this copy."
        }
        "主连接快照" => "Primary connection snapshot",
        "摘要仅含版本、系统、状态和指标，复制后可能随剪贴板同步。" => {
            "Only version, system, status and metrics are copied. Clipboard sync may share this report."
        }
        "近 60 秒往返延迟 P50 / P95" => "RTT P50 / P95 · 60 s",
        "鼠标发出间隔 P95 / P99 / 最大" => "Outgoing mouse gaps P95 / P99 / max",
        "鼠标接收间隔 P95 / P99 / 最大" => "Incoming mouse gaps P95 / P99 / max",
        "连续移动鼠标时对比两端。统计近 60 秒各方向最近 512 次移动间隔，忽略至少 250 毫秒的停顿。少于 20 次仅显示最大值。间隔包含操作节奏，不代表端到端延迟。" => {
            "Compare both ends while moving the mouse steadily. Each direction uses up to 512 gaps from the last minute, excluding pauses of 250 ms or more. Below 20 samples only the maximum is shown. Gaps reflect movement cadence and do not measure end-to-end latency."
        }
        "键鼠 UDP 往返 P50 / P95" => "Input UDP RTT P50 / P95",
        "本机累计合并的鼠标移动" => "Mouse moves merged locally",
        "键鼠队列峰值 · 采样时 / 近 60 秒" => "Input queue peak · sample / 60 s",
        "本机监听尚未就绪" => "Local listener not ready",
        "若持续未就绪，请检查是否已有 TwinDesk 正在运行。" => {
            "If this continues, check whether another copy of TwinDesk is running."
        }
        "附近设备发现失败" => "Nearby discovery failed",
        "可在「连接」中手动输入对方地址。检查两台设备是否在同一局域网。" => {
            "Enter the peer address under Connect. Check that both devices are on the same network."
        }
        "等待配对确认" => "Pairing pending",
        "请在「连接」中核对两端的六位数字。" => {
            "Open Connect and compare the six digits on both screens."
        }
        "主设备未连接" => "Primary peer offline",
        "连接后会自动采集延迟、键鼠队列和传输速率。" => {
            "Connect to measure latency, input queue depth and transfer rates."
        }
        "键鼠队列曾接近满载" => "Recent input backlog",
        "近一分钟内本机队列曾达到 75%。可暂停大文件发送，观察一分钟后峰值是否下降。" => {
            "The local queue reached at least 75% in the last minute. Try pausing large uploads and compare the peak after a minute."
        }
        "键鼠 UDP 延迟波动较大" => "Input UDP latency spikes",
        "指针可能时停时跳。试用有线网络，拖动窗口时对比两端的键鼠 UDP 延迟。" => {
            "The pointer may pause and jump. Try Ethernet and compare input UDP latency on both devices while dragging a window."
        }
        "心跳延迟偏高" => "High heartbeat latency",
        "往返延迟中位数达到 80 毫秒。试用有线网络，或暂停大流量任务后对比。" => {
            "Median round-trip time reached at least 80 ms. Try a wired connection or compare with large transfers paused."
        }
        "心跳延迟波动较大" => "Variable heartbeat latency",
        "P95 比中位数高至少 50 毫秒。请对比空闲和传输期间的延迟。" => {
            "P95 is at least 50 ms above the median. Compare idle latency with latency during transfers."
        }
        "键鼠已回退到 WSS" => "Input using WSS fallback",
        "键鼠仍可通过加密连接发送。如有卡顿，请检查局域网是否允许 UDP 通信。" => {
            "Input can still use the encrypted connection. If it lags, check whether the network allows UDP."
        }
        "最近一次文件传输使用了备用通道" => "Last transfer used a fallback path",
        "传输仍可继续。若速度较慢，请确认两端版本及本地网络访问权限。" => {
            "Transfers can continue. If they are slow, check both app versions and local network permissions."
        }
        "等待有效的心跳样本" => "Waiting for heartbeat samples",
        "收集到至少 5 次近期心跳回复后评估延迟。" => {
            "Latency is assessed after at least five recent samples."
        }
        "暂未检测到明显拥堵" => "No clear sign of congestion",
        "心跳延迟反映连接的往返时间。键鼠响应还受系统负载和显示延迟影响。" => {
            "Heartbeat latency measures round-trip time. System load and display latency also affect input response."
        }
        "待发箱最多 64 项，请检查路径或分批添加" => {
            "Outbox holds 64 items. Check the paths or add fewer items."
        }
        "最多保存 8 条非空草稿，每条不超过 16 KiB" => {
            "Keep up to 8 non-empty drafts of up to 16 KiB each."
        }
        "待发内容已改变，请重新操作" => "The outbox changed. Try again.",
        "请先恢复或清除无法读取的待发箱" => {
            "Recover or clear the unreadable outbox first."
        }
        "无法读取加密待发箱，请检查系统密钥或重试" => {
            "Cannot read the encrypted outbox. Check your system key or retry."
        }
        "无法保存待发箱，原清单未改变" => {
            "Could not save the outbox. The original list is unchanged."
        }
        "请先将键鼠切回本机并完成配对" => {
            "Return control here and finish pairing first."
        }
        "正在处理…" => "Working…",
        "本机加密保存" => "Encrypted locally",
        "仅本次运行" => "In memory only",
        "重试" => "Retry",
        "清除待发箱…" => "Clear outbox…",
        "确认清除文件清单与草稿" => "Delete list and drafts",
        "保存上方文字" => "Save draft",
        "请输入非空文字，最多 16 KiB" => "Enter text up to 16 KiB.",
        "添加暂存架内容" => "Add from shelf",
        "最多 8 条。载入后可编辑，重连时不会自动写入剪贴板。" => {
            "Keep up to 8 editable drafts. Reconnecting never writes to your clipboard."
        }
        "载入" => "Load",
        "请先清空上方输入框，以免覆盖正在编辑的文字" => {
            "Clear the editor first to avoid overwriting your text."
        }
        "离线草稿" => "Offline drafts",
        "仅保存路径。重连后请核对原件再发送，确认收到后可移除。" => {
            "Only paths are saved. Check originals before sending. Remove entries after delivery."
        }
        "前往连接" => "Connect",
        "全部发给主设备" => "Send all to primary",
        "离线待发箱" => "Offline outbox",
        "手机照片权限已变更，请刷新。" => {
            "Photo access changed. Refresh the gallery."
        }
        "请先配对主设备，再使用离线待发箱。" => {
            "Pair a primary device to use the offline outbox."
        }
        "拖到这里加入待发箱，或从暂存架添加" => {
            "Drop items here or add them from the shelf"
        }
        "拖到这里暂存，连接后手动发送" => {
            "Drop here to stage. Send manually after connecting."
        }
        "离线暂存" => "Stage offline",
        "仅本机可用。要在退出后保留路径，请在离线待发箱中添加。" => {
            "Staged locally. Add to the offline outbox to keep paths after quitting."
        }
        "连接已改变，请核对接收设备后再发送" => {
            "Connection changed. Check the recipient before sending."
        }
        "移除配对也会清除离线待发箱和文字草稿，原文件不受影响。" => {
            "Forgetting this device clears its outbox and text drafts. Original files are kept."
        }
        "松开按键，朝本机快速推过远端屏幕边缘的中间三分之一，直达另一台电脑。慢推或从边缘其他位置返回本机。" => {
            "Release all buttons and keys. Push quickly toward this computer across the middle third of the peer’s edge to reach the other peer. Move slowly or cross elsewhere on that edge to return here."
        }
        "请在「触边切换」中将「按住键跨屏」设为「无」。" => {
            "In Edge switching, set Hold to cross to None."
        }
        "请先启用互切，再按需开启快速穿屏。" => {
            "Enable the shortcut first, then turn on fast crossing if desired."
        }
        "布局或连接已改变，请重新操作。" => {
            "Layout or connection changed. Try again."
        }
        "第三台方位" => "Extra position",
        "撤销触边和互切" => "Disable peer switching",
        "要使用互切和快速穿屏，请在三台电脑上开启键盘共享。" => {
            "Enable keyboard sharing on all three computers for shortcuts and fast crossing."
        }
        "请先启用触边，再按需开启互切和快速穿屏。" => {
            "Enable the second edge before enabling shortcuts or fast crossing."
        }
        "关闭快速穿屏" => "Disable fast crossing",
        "开启快速穿屏" => "Enable fast crossing",
        "鼠标快速穿屏" => "Fast mouse crossing",
        "关闭快速穿屏会保留快捷键互切。关闭互切也会关闭快速穿屏。" => {
            "Disabling fast crossing keeps the shortcut. Disabling the shortcut also turns off fast crossing."
        }
        "黄色短线标出快速穿屏区域。" => "Yellow bars mark the fast crossing zones.",
        "请先返回本机并启用互切" => "Return here and enable the shortcut first.",
        "清除选择" => "Clear selection",
        "全选本页" => "Select page",
        "导入所选" => "Import selected",
        "下载" => "Download",
        "下载所选" => "Download selected",
        "浏览手机文件" => "Phone storage",
        "浏览文件" => "Browse files",
        "关闭浏览" => "Close browser",
        "请求文件权限" => "Request file access",
        "正在读取手机目录…" => "Loading phone folder…",
        "只读浏览。Android 11 及以上需所有文件访问权限，iOS 仅限 TwinDesk 文件夹。" => {
            "Read-only browsing. Android 11 or later requires All files access. iOS shares only the TwinDesk folder."
        }
        "Android 需要所有文件访问权限。也可以直接在手机上发送文件。" => {
            "Android requires All files access. You can also send files from your phone."
        }
        "此手机或应用版本不支持文件浏览，请在手机上发送文件。" => {
            "This phone or app version does not support browsing. Send files from your phone."
        }
        "部分项目可能未显示。手机最多返回 5000 项，隐藏文件和不安全的路径会被跳过。" => {
            "Some items may be missing. The phone returns up to 5,000 items. Hidden files and unsafe paths are skipped."
        }
        "已请求所选文件，请在手机文件传输中查看接收结果。" => {
            "Files requested. Check the phone transfer status for the result."
        }
        "手机已关闭文件浏览。" => "File browsing was turned off on the phone.",
        "手机文件权限已变更，请刷新。" => {
            "File access changed. Refresh to check again."
        }
        "手机未响应或目录过大，请刷新或在手机上发送文件。" => {
            "The phone did not respond or the folder is too large. Refresh or send files from your phone."
        }
        "手机目录列表无效，请刷新。" => {
            "Invalid phone folder listing. Refresh to try again."
        }
        "无法打开手机目录，请返回上一级或刷新。" => {
            "Unable to open this phone folder. Go up one level or refresh."
        }
        "没有可显示的文件。" => "No files to display.",
        "请在手机上确认权限，返回 TwinDesk 后刷新。" => {
            "Allow access on your phone, return to TwinDesk and refresh."
        }
        "已连接 · 通知同步" => "Connected · Notifications",
        "接收原版客户端的通知" => "Receive from the original client",
        "显示原版通知预览" => "Show previews from the original client",
        "原版客户端可能发送所有通知正文。请先在对方设备排除敏感应用。这里只显示已选应用的新通知，不发送本机通知。" => {
            "The original client may send full notification text from all apps. Exclude sensitive apps there first. Only new alerts from selected apps appear here. This device sends nothing back."
        }
        "连接要授权的设备后即可开启同步。" => {
            "Connect to the device you want to authorize to enable sync."
        }
        "等待对方声明通知同步能力。" => {
            "Waiting for notification support on the other device."
        }
        "初次收到时只列出应用标识。选中后，后续通知才会出现在这里，不显示系统横幅。" => {
            "The first alert only adds the app to this list. Select it to see future alerts here, without system banners."
        }
        "请在对方设备选择发送应用。Linux 仅在此窗口显示通知。" => {
            "Choose apps to share on the other device. Linux shows notifications only in this window."
        }
        "临时接收" => "Temporary",
        "临时接收的文字不能收藏" => "Temporary text cannot be pinned.",
        "离线文字仅在本次连接的最近记录中可用" => {
            "Offline text is available in Recent for this connection only."
        }
        "最近记录容量不足，未接收离线文字" => {
            "No space left in Recent for offline text."
        }
        "对方未允许仅接收至最近记录" => "The peer does not accept history-only text.",
        "离线文字无效或超出容量" => "Invalid or oversized offline text.",
        "剪贴板内容过大，已跳过" => "Clipboard item is too large. Skipped.",
        "无效的剪贴板文本" => "Invalid clipboard text.",
        "发送队列繁忙，请稍后重试" => "Send queue busy. Try again later.",
        "文字已加入发送队列，对方可在最近记录中查看" => {
            "Text queued for the other device’s Recent list."
        }
        "接收离线文字" => "Receive offline text",
        "需开启剪贴板接收和最近记录，并取消暂停。" => {
            "Enable clipboard receiving and Recent, then resume recording."
        }
        "仅加到本次连接的最近记录，不写入剪贴板。关闭后清除临时记录。" => {
            "Keep text in Recent for this session only. Leaves the clipboard unchanged. Turn off to clear temporary items."
        }
        "请输入有效文字，最多 256 KiB" => "Enter valid text up to 256 KiB.",
        "发送至对方最近记录" => "Send to peer’s Recent",
        "发送上方文字" => "Send text above",
        "请先开启共享本机剪贴板。" => "Turn on clipboard sharing first.",
        "仅供本次连接查看，不写入双方剪贴板。" => {
            "Available for this session only. Neither clipboard changes."
        }
        "需对方使用支持临时记录的版本并开启「接收离线文字」。" => {
            "The peer needs a compatible version with Receive offline text enabled."
        }
        "正在扫描本机同步目录…" => "Scanning the local sync folder…",
        "监听文件变化 · 每 90 秒复查" => {
            "Watching for changes · Recheck every 90 seconds"
        }
        "定时检查 · 每 20 秒一次" => "Checking every 20 seconds",
        "索引保存失败 · 每 5 秒重试" => {
            "Couldn’t save the index · Retrying every 5 seconds"
        }
        "请检查同步目录权限和可用空间。" => {
            "Check sync folder permissions and free space."
        }
        "立即比对" => "Check now",
        "无法确定当前用户的分享目录或程序路径" => {
            "Could not locate your user data directory or the app."
        }
        "已有同名分享入口或目录不安全，请检查 Nautilus 和 Thunar 配置" => {
            "A sharing action already exists or a folder is unsafe. Check your Nautilus and Thunar settings."
        }
        "分享入口不完整或指向旧位置，请重新开启" => {
            "The sharing action is missing or outdated. Turn it on again."
        }
        "无法读写分享入口，请检查用户目录权限" => {
            "Cannot access sharing actions. Check your user directory permissions."
        }
        "文件管理器发送菜单" => "File manager actions",
        "在 Nautilus 的「脚本」中选 Send with TwinDesk，或在 Thunar 中使用「发送到」。只处理本机路径，发送前需确认。" => {
            "Choose Scripts → Send with TwinDesk in Nautilus or Send To in Thunar. Review and confirm local files before sending."
        }
        "加入文件暂存架" => "Add to shelf",
        "当前无法直接发送。仅在本机暂存路径，连接后请在「文件共享」选择设备并手动发送。" => {
            "Sending is unavailable. Keep these paths on this computer, then select a device in File sharing and send them manually."
        }
        "已放入本机暂存架，尚未发送" => "Added to the local shelf. Nothing was sent.",
        "在这里查看来自主连接设备的通知。" => {
            "See notifications from your primary device."
        }
        "请先返回本机并完成连接操作" => {
            "Return control here and finish connecting first."
        }
        "手机正在发送或已暂停，请稍后再试" => {
            "A phone transfer is active or paused. Try again later."
        }
        "一次最多向手机发送 64 项" => "Send up to 64 items at a time to your phone.",
        "请选择本机文件或文件夹" => "Select local files or folders.",
        "暂时无法发送，请检查输入归属与传输状态" => {
            "Check local control and transfer status before sending."
        }
        "拖到这里发送给手机，最多 64 项" => {
            "Drop here to send up to 64 items to your phone"
        }
        "拖到这里发送给这台电脑" => "Drop here to send to this computer",
        "全选" => "Select all",
        "取消全选" => "Deselect all",
        "移除所选" => "Remove selected",
        "发送所选" => "Send selected",
        "请先开启发送文件" => "Enable file sending first.",
        "一次最多选择 10000 项，请分批发送" => "Send up to 10,000 items per batch.",
        "请输入有效的 IPv4 地址，例如 192.168.1.8" => {
            "Enter a valid IPv4 address such as 192.168.1.8."
        }
        "请先在 Finder 或文件资源管理器里复制文件（最多 10000 个）" => {
            "Copy up to 10,000 files in your file manager first."
        }
        "配对已结束" => "Pairing ended",
        "文件队列不可用" => "File queue unavailable",
        "增量导入" => "Import new photos",
        "选择相簿" => "Choose album",
        "已导入" => "Imported",
        "已跳过" => "Skipped",
        "未导入" => "Not imported",
        "取消导入" => "Cancel import",
        "返回相册" => "Back to gallery",
        "按相簿导入照片，已导入且仍保存在接收目录的照片会跳过。" => {
            "Import photos by album. Skip previously imported photos still in the receive folder."
        }
        "每次最多请求 32 张，检查最新 1024 张。原件可能需要从云端下载。" => {
            "Each run checks the newest 1,024 photos and requests up to 32. Originals may download from the cloud."
        }
        "增量导入已超时，请重新选择相簿。" => {
            "Import timed out. Choose the album again."
        }
        "导入记录已满，已停止。" => "Import history is full. Import stopped.",
        "已检查所选相簿。" => "Finished checking the selected album.",
        "手机未能发送照片，请稍后重试。" => {
            "The phone could not send the photo. Try again later."
        }
        "手机相簿列表无效，请重试。" => "Invalid album list. Try again.",
        "无法读取导入记录或接收目录，请检查后重试。" => {
            "Check the import history and receive folder, then try again."
        }
        "暂无可导入的相簿。" => "No albums are available to import.",
        "本次只检查了相簿最新的 1024 项。" => {
            "Only the newest 1,024 items in this album were checked."
        }
        "本次已达 32 张，可再次点击继续导入。" => {
            "Reached the 32-photo limit. Click again to continue."
        }
        "正在导入新增照片…" => "Importing new photos…",
        "正在检查已导入的照片…" => "Checking previously imported photos…",
        "正在读取相簿…" => "Loading albums…",
        "照片已接收，但导入记录未保存。请检查接收目录。" => {
            "Photo received, but the import history could not be saved. Check the receive folder."
        }
        "请选择相簿，仅导入照片，不含视频。" => {
            "Choose an album. Only photos will be imported."
        }
        "本机会记录照片标识、文件名、大小、时间和接收目录以避免重复导入。忘记手机时会清除记录，保留照片。" => {
            "To avoid duplicates, this computer stores photo IDs, file names, sizes, timestamps and the receive folder. Forgetting the phone clears these records and keeps the photos."
        }
        "收起工具" => "Hide tools",
        "读取标签页与设置视频进度" => "Browser tabs and playback time",
        "请先清空链接，再读取标签页。" => "Clear the link before reading a tab.",
        "正在读取标签页…" => "Reading tab…",
        "页面或链接已变化，未填入。" => {
            "The page or link changed. Nothing was inserted."
        }
        "已填入，请核对地址后发送。" => "Check the link before sending.",
        "读取失败，请检查浏览器和权限，或粘贴链接。" => {
            "Check the browser and permissions, or paste the link."
        }
        "点击浏览器名称，仅读取一次当前标签的地址。请核对窗口和隐私标签。" => {
            "Choose a browser to read the current tab address once. Check open windows and private tabs first."
        }
        "视频进度" => "Playback time",
        "写入链接" => "Apply to link",
        "请检查视频地址和播放时间。" => "Check the video link and playback time.",
        "输入秒数、分:秒或时:分:秒，支持哔哩哔哩、YouTube、Vimeo 等。" => {
            "Enter seconds, mm:ss or hh:mm:ss. Supports Bilibili, YouTube, Vimeo and more."
        }
        "清理预览" => "Cleanup preview",
        "预览清理" => "Preview cleanup",
        "确认永久删除" => "Permanently delete",
        "仅永久删除预览中所有页的旧版本，每个路径保留最新归档。无法撤销。" => {
            "Permanently delete older versions on all preview pages. The latest archive for each path is kept. This cannot be undone."
        }
        "每次最多清理 128 个版本。归档有变化或无法确认时会跳过。" => {
            "Up to 128 versions per batch. Changed or unverifiable archives are skipped."
        }
        "正在搜索最近记录…" => "Searching Recent…",
        "等待对方确认剪贴板接收设置。" => {
            "Waiting for the peer’s clipboard preferences."
        }
        "对方未开启剪贴板接收。请在对方设备开启接收。" => {
            "Turn on clipboard receiving on the other device to send copies."
        }
        "对方暂不接收图片，仍可发送文字。" => {
            "The other device accepts text but isn't receiving images."
        }
        "允许收发" => "Send and receive",
        "仅发送" => "Send only",
        "仅接收" => "Receive only",
        "共享范围" => "Sharing permissions",
        "查看本机收发设置和其他已连接设备的权限。" => {
            "Review sending, receiving and access for connected devices."
        }
        "查看" => "View",
        "管理" => "Manage",
        "允许双向控制" => "Control in both directions",
        "仅控制对方" => "Control the other device only",
        "仅允许对方控制" => "Allow incoming control only",
        "只读共享和双向同步" => "Read-only sharing and two-way sync",
        "正在共享本机影音" => "Streaming from this computer",
        "正在接收影音" => "Receiving media",
        "等待确认或启动" => "Waiting for approval or startup",
        "未共享" => "Not sharing",
        "主设备 · 以下为本机设置，实际收发还需对方支持并允许。" => {
            "Main device · These are local settings. Your peer must also support and allow sharing."
        }
        "关闭剪贴板和通知发送" => "Turn off clipboard and notification sending",
        "单向发送文件 · 已授权键鼠切换" => {
            "Send files only · Input switching allowed"
        }
        "仅发送文件" => "Send files only",
        "相册增量导入" => "Import new photos",
        "相册浏览" => "Photo browsing",
        "只读目录浏览" => "Read-only file browsing",
        "仅文件传输" => "File transfers only",
        "无法载入上次文件传输，请检查配置目录和系统钥匙串" => {
            "Could not restore the previous transfer. Check the profile folder and Keychain."
        }
        "无法保存文件传输断点，请检查配置目录空间和系统钥匙串" => {
            "Could not save transfer progress. Check available space and Keychain."
        }
        "已授权键鼠切换" => "Input switching allowed",
        "正在收发影音" => "Sending and receiving media",
        "正在发送图片" => "Sending image",
        "正在接收图片" => "Receiving image",
        "已发送剪贴板图片" => "Clipboard image sent",
        "已接收剪贴板图片" => "Clipboard image received",
        "已发送剪贴板文本" => "Clipboard text sent",
        "已接收剪贴板文本" => "Clipboard text received",
        "对方已停止接收这张图片" => "The peer stopped receiving this image.",
        "图片接收中断，请重新复制" => "Image transfer stalled. Copy it again.",
        "剪贴板发送超时" => "Clipboard transfer timed out.",
        "剪贴板图片分片无效或已过期" => "Invalid or expired clipboard image chunk.",
        "本机剪贴板已更新，已跳过旧内容" => "A newer local copy replaced this one.",
        "心跳响应波动 · 优先保障键鼠" => "Heartbeat delays · Input prioritized",
        "心跳响应较慢 · 优先保障键鼠" => "Slow heartbeat replies · Input prioritized",
        "本机键鼠队列积压 · 传输降速" => "Local input backlog · Transfers slowed",
        "心跳延迟且本机键鼠排队 · 传输降速" => {
            "Heartbeat delays and local input backlog · Transfers slowed"
        }
        "传输仍在限速" => "Transfers still limited",
        "请观察键鼠队列峰值。队列积压时会优先处理键鼠输入。" => {
            "Check the input queue peak. Keyboard and mouse events take priority while queued."
        }
        "可暂停大文件发送，对比心跳延迟和键鼠队列峰值。" => {
            "Try pausing large uploads and compare heartbeat delays and input queue peaks."
        }
        "等待更多心跳回复，确认负载缓解后逐步提速。" => {
            "Speed will recover gradually once more heartbeat replies confirm that load has eased."
        }
        "文件和文件夹传输会适当降速，连接稳定后自动逐步提速。" => {
            "File and folder transfers slow down and gradually speed up again when the connection stabilizes."
        }
        "文件和文件夹传输已降速。若心跳持续延迟，可暂停大文件发送再观察。" => {
            "File and folder transfers have slowed. If heartbeat delays persist, try pausing large uploads."
        }
        "当前未限速" => "No active speed limit",
        "心跳抖动" => "RTT jitter",
        "本机键鼠队列峰值" => "Local input queue peak",
        "未回心跳等待" => "Oldest pending",
        "累计受限时间" => "Time limited",
        "演示勿扰" => "Presentation mode",
        "15 分钟" => "15 min",
        "30 分钟" => "30 min",
        "60 分钟" => "60 min",
        "结束勿扰" => "End now",
        "暂停主连接的剪贴板自动发送和通知转发，静音通知横幅并拒绝新影音邀请。" => {
            "Pause automatic clipboard sharing and notification forwarding on the main connection. Mute notification banners and decline new media invitations."
        }
        "接收、手动发送、文件传输和现有影音继续。到时或断开即结束，按最新设置运行。" => {
            "Receiving, manual sending, file transfers and active streams continue. Your latest settings apply when time runs out or you reconnect."
        }
        "演示勿扰期间暂停通知发送。" => {
            "Notification forwarding is paused in presentation mode."
        }
        "演示勿扰期间仅在此窗口显示对方通知。" => {
            "In presentation mode, incoming notifications appear only in this window."
        }
        "已连接 · 传输限速" => "Connected · Transfers limited",
        " · 等待传输进度" => " · Waiting for progress",
        " · 正在校验和保存" => " · Verifying and saving",
        "为保障键鼠响应，已暂时降低发送速度。负载缓解后自动提速。" => {
            "Transfers are temporarily slowed to keep input responsive. Speed recovers automatically as load eases."
        }
        "文件接收停滞，已保留断点，等待对方继续发送" => {
            "Receive stalled. Progress was saved. Waiting for the sender to resume."
        }
        "文件接收停滞，等待对方重新发起" => {
            "Receive stalled. Waiting for the sender to restart."
        }
        "正在核验文件断点，请稍候" => "Verifying the partial file…",
        "文件接收暂无新数据，正在等待对方" => {
            "No new data yet. Waiting for the sender."
        }
        "文件传输停滞，已暂停发送。检查连接后点「继续发送」" => {
            "Transfer stalled and paused. Check your connection, then click Resume."
        }
        "文件发送通道繁忙，正在等待队列恢复" => {
            "Waiting for the send queue to clear."
        }
        "正在等待对方核验续传断点" => {
            "Waiting for the recipient to verify the partial file."
        }
        "正在等待对方接收文件" => "Waiting for the recipient to accept the file.",
        "正在核验本机文件断点" => "Verifying the local partial file.",
        "文件已发出，正在等待对方确认保存" => {
            "File sent. Waiting for the recipient to confirm the save."
        }
        "正在等待本机读取文件" => "Waiting for a local file read.",
        "等待保存确认超时，未重发，请检查接收端" => {
            "Save confirmation timed out. Check the receiving device before resending."
        }
        "文件发送超时，已停止此批文件" => {
            "Sending timed out. This batch was stopped."
        }
        "发送所选文字" => "Send selected text",
        "临时接收的文字不能转发" => "Temporary received text cannot be forwarded.",
        "所选文字超过发送上限，请减少选择" => {
            "The selection exceeds your sending limit. Select fewer items."
        }
        "按点选顺序发至对方最近记录，不改写双方剪贴板。" => {
            "Send in selection order to their Recent list. Neither clipboard will change."
        }
        "所选文字已加入发送队列，双方剪贴板保持不变" => {
            "Selected text queued. Neither clipboard was changed."
        }
        "选择 1 至 20 条发送，或 2 至 20 条合并复制" => {
            "Select 1–20 items to send or 2–20 to copy together."
        }
        "无法识别本机版本，请查看发布记录" => {
            "Unknown local version. Check the releases page."
        }
        "近期没有找到适用的桌面版本" => "No matching recent desktop release found.",
        "启动时和每 12 小时检查更新" => {
            "Check for updates at startup and every 12 hours"
        }
        "仅接收正式版更新" => "Stable updates only",
        "接收 Beta 和正式版更新" => "Beta and stable updates",
        "手机正在传输或当前无法访问相簿，已停止自动导入。" => {
            "Automatic import stopped because the phone is busy or the album is unavailable."
        }
        "已检查 128 页，更早的照片请手动选择。" => {
            "Checked 128 pages. Select older photos manually."
        }
        "本轮结束，可从当前位置继续补导。" => {
            "This pass is complete. Continue from here to import older photos."
        }
        "已请求 32 张，自动导入已停止。" => {
            "Automatic import stopped after requesting 32 photos."
        }
        "自动导入中，5 分钟后检查新照片。" => {
            "Automatic import is on. Checking again in 5 minutes."
        }
        "继续补导" => "Continue import",
        "仅本次连接，每 5 分钟检查最新 64 张，最多 12 轮、32 张。关闭相册即停止。" => {
            "This session only. Checks the latest 64 photos every 5 minutes for up to 12 checks and 32 requests. Close the gallery to stop."
        }
        "增量导入每轮最多请求 32 张，可继续补导更早的照片。原件可能需要从云端下载。" => {
            "Import up to 32 photos per pass. Continue to import older photos. Originals may need to download from the cloud."
        }
        "自动收新图从开启时算起，仅本次连接，每 5 分钟检查一次，最多 12 轮、32 张。" => {
            "Auto-import checks for new photos every 5 minutes during this session, up to 12 checks and 32 requests."
        }
        "自动收新图" => "Auto-import new",
        "多设备发送" => "Send to multiple devices",
        "已提交" => "Queued",
        "设备重复，已跳过" => "Skipped duplicate device",
        "选中至少两个设备后，可一次选择文件或文件夹。下方各行仍单独发送。" => {
            "Select two or more devices to choose files or folders once. Each row below still sends to one device."
        }
        "发给所选设备，含手机时最多 64 项" => {
            "Send to selection (phone limit: 64 items)"
        }
        "发给所选设备" => "Send to selected devices",
        _ => return None,
    })
}
