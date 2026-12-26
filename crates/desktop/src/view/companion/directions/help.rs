//! A status can take the user to the relevant controls, never change them.
//! Keep labels static. Peer names, file paths and worker messages are not tips.
use super::*;

#[derive(Clone, Copy)]
pub(super) enum Role<'a> {
    Primary,
    Extra(&'a View),
    Phone,
}

#[derive(Clone, Copy)]
pub(super) enum Feature {
    Input,
    Clipboard,
    Files,
}

pub(super) type Guide = (Page, &'static str, &'static str);

fn input_blocker(v: &View, role: Role, out: bool) -> Guide {
    let mouse = |why| (Page::Mouse, "共享", why);
    let home = |why| (Page::Devices, "当前键鼠目标", why);
    if v.peer.is_none() {
        return (Page::Connection, "", "请先连接主设备。");
    }
    if v.controls.emergency {
        return mouse("紧急停止会中断控制。要恢复，请关闭鼠标和键盘共享后再开启。");
    }
    if v.controls.locked {
        return mouse("请先在「鼠标」中解除锁定。");
    }
    if v.controls.direct.exclusive() {
        return (Page::Mouse, "屏幕", "请先停止手柄直通。");
    }
    if let Role::Extra(peer) = role {
        if v.alternate_input != peer.alternate_input {
            return home("正在交接键鼠…");
        }
        if peer.tablet && v.presentation_until.is_some() {
            return (Page::Overview, "", "请先结束演示再控制平板。");
        }
        if peer.tablet && v.via_service {
            return (Page::Professional, "", "请先切换到普通桌面助手再控制平板。");
        }
        if v.professional.busy {
            return home("请等待服务操作完成。");
        }
        if peer.tablet && !v.tablet_active {
            return (
                Page::Devices,
                "手机与平板",
                "平板连接或控制权限已改变，请返回本机后重试。",
            );
        }
        if peer.tablet_reverse || (v.alternate_input && !out) {
            return home("请先将键鼠切回本机。");
        }
        if peer.tablet && out && !peer.tablet_ready {
            return (Page::Devices, "手机与平板", tablet_hint(peer));
        }
        if out && peer.alternate_input {
            return (
                Page::Devices,
                if peer.tablet {
                    "手机与平板"
                } else {
                    "额外设备"
                },
                "请检查额外设备的控制权限和键鼠助手状态。",
            );
        }
    }
    if v.alternate_input || v.mode != Mode::Home {
        return home("请先将键鼠切回本机。");
    }
    if !v.controls.helper_ready {
        let tip = if v.helper_installed {
            "请在诊断页检查键鼠助手和系统权限。"
        } else {
            "请安装原生助手，并在系统设置中授予输入控制权限。"
        };
        return (Page::Diagnostics, "系统权限", tip);
    }
    mouse("请确认主设备已允许控制，且双方的键鼠助手已就绪。")
}

pub(super) fn guide(
    v: &View,
    role: Role,
    feature: Feature,
    out: bool,
    status: Access,
) -> Option<Guide> {
    use Feature::*;
    let p = &v.settings;
    if status == Off
        && out
        && matches!(feature, Clipboard)
        && p.clipboard
        && p.send_clip
        && !p
            .clip_targets
            .unwrap_or_default()
            .includes(matches!(role,Role::Extra(peer) if peer.tablet))
    {
        return Some((
            Page::Devices,
            "剪贴板发送目标",
            "在「剪贴板发送目标」中选中这台设备。",
        ));
    }
    if status == Off && matches!(role,Role::Extra(peer) if peer.tablet) {
        let master = match feature {
            Clipboard => p.clipboard && if out { p.send_clip } else { p.receive_clip },
            Files => {
                if out {
                    p.send_files
                } else {
                    p.receive_files
                }
            }
            Input => false,
        };
        if master {
            return Some((
                Page::Devices,
                "平板共享范围",
                "在「平板共享范围」中允许这个方向。",
            ));
        }
    }
    let tip = match (feature, status) {
        (_, Allowed | Active) => return None,
        (_, Unsupported) => match role {
            Role::Phone => (
                Page::Devices,
                "手机与平板",
                "手机文件连接只收发文件。Android 平板可改用「平板协作」。",
            ),
            Role::Extra(_) => (
                Page::Devices,
                "额外设备",
                "额外电脑只接收本机发出的文件和键鼠操作。",
            ),
            Role::Primary => return None,
        },
        (Input, Off) => (
            Page::Mouse,
            "共享",
            if out {
                "在「鼠标」中开启共享鼠标和使用本机控制对方。"
            } else {
                "请先在「鼠标」中开启共享鼠标和允许对方控制本机。"
            },
        ),
        (Input, NotReady) => input_blocker(v, role, out),
        (Input, Select) => (
            Page::Devices,
            "当前键鼠目标",
            "先选择这台设备，再切换键鼠。",
        ),
        (Input, Ask) => (
            Page::Devices,
            "手机与平板",
            "平板反控需在本机单独允许，每次连接都要重新授权。",
        ),
        (Input, Waiting) => (
            Page::Devices,
            "手机与平板",
            "等待平板打开「遥控 → 触控板与键盘」…",
        ),
        (Input, Mouse) => match role {
            Role::Extra(peer) if peer.tablet && p.keyboard => {
                (Page::Devices, "手机与平板", tablet_hint(peer))
            }
            _ => (Page::Keyboard, "", "本机未开启键盘共享。"),
        },
        (Input, Keyboard) => (
            Page::Mouse,
            "共享",
            "本机只切换键盘。要移动指针，请开启共享鼠标。",
        ),
        (Clipboard, Off) => {
            let session = match role {
                Role::Extra(peer) => peer,
                _ => v,
            };
            let reason = if !session.settings.clipboard {
                "请先开启右上角的共享剪贴板。"
            } else if out {
                "请先开启共享本机剪贴板。"
            } else {
                "请开启「接收对方的剪贴板」。"
            };
            (Page::Clipboard, "", reason)
        }
        (Clipboard, Waiting) => (Page::Clipboard, "", "等待对方确认剪贴板接收设置。"),
        (Clipboard, Declined) => (
            Page::Clipboard,
            "",
            "对方未开启剪贴板接收。请在对方设备开启接收。",
        ),
        (Clipboard, NoImages) => (Page::Clipboard, "", "对方暂不接收图片，仍可发送文字。"),
        (Clipboard, Manual) => (
            Page::Overview,
            "",
            "演示勿扰暂停剪贴板自动发送。可在概览结束勿扰。",
        ),
        (Clipboard, OnSwitch) => (
            Page::Clipboard,
            "",
            "切换键鼠时才发送。需要复制后就发送，请选择「立即同步」。",
        ),
        (Files, Off)
            if out && p.send_files && matches!(role, Role::Extra(peer) if !peer.tablet) =>
        {
            (Page::Devices, "额外设备", "文件发送已关闭")
        }
        (Files, Off) => (
            Page::Files,
            "",
            if out {
                "请先开启发送文件"
            } else if !p.directory.is_absolute() {
                "请先选择接收文件夹，再开启文件接收"
            } else {
                "请开启「接收对方的文件」。"
            },
        ),
        (Files, NotReady) if v.code.is_some() => {
            (Page::Connection, "", "请先将键鼠切回本机并完成配对")
        }
        (Files, NotReady) if v.professional.busy => {
            (Page::Devices, "当前键鼠目标", "请等待服务操作完成。")
        }
        (Files, NotReady) => (Page::Devices, "当前键鼠目标", "请先将键鼠切回本机。"),
        (Files, Paused) => match role {
            Role::Primary => (Page::Files, "", "发送已暂停"),
            Role::Extra(peer) if !peer.tablet => (Page::Devices, "额外设备", "发送已暂停"),
            _ => (Page::Devices, "手机与平板", "发送已暂停"),
        },
        _ => return None,
    };
    Some(tip)
}
