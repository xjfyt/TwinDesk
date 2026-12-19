//! Local layout and visible control target. No permission is inferred from a position.
use super::*;
use crate::shortcuts::Shortcut;

pub(super) fn same_worker(
    previous: Option<&flume::Receiver<()>>,
    current: Option<&flume::Receiver<()>>,
) -> bool {
    previous
        .zip(current)
        .is_some_and(|(a, b)| a.same_channel(b))
}

pub(super) fn selection_blocker(v: &View, peer: &View) -> Option<&'static str> {
    if let Some(reason) = switch_blocker(v) {
        Some(reason)
    } else if peer.tablet && v.via_service {
        Some("请先切换到普通桌面助手再控制平板。")
    } else if peer.tablet && v.presentation_until.is_some() {
        Some("请先结束演示再控制平板。")
    } else if peer.tablet && (!v.tablet_active || !v.settings.multi_device) {
        Some("平板连接或控制权限已改变，请返回本机后重试。")
    } else {
        None
    }
}

pub(super) fn side_label(side: Side) -> &'static str {
    match side {
        Side::Left => "左侧",
        Side::Right => "右侧",
        Side::Top => "上方",
        Side::Bottom => "下方",
    }
}

#[derive(Clone, Copy)]
pub(super) enum Position {
    Primary,
    Extra,
}

impl Position {
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Primary => "layout-primary",
            Self::Extra => "layout-extra",
        }
    }

    pub(super) fn side(self, p: &Preferences) -> Side {
        match self {
            Self::Primary => p.side,
            Self::Extra => p.companion_side,
        }
    }

    // Match dropping one screen onto another in Mouse > Screens. One
    // preferences write keeps the two roles and any existing offset intact.
    pub(super) fn place(self, p: &mut Preferences, side: Side) {
        let (target, other) = match self {
            Self::Primary => (&mut p.side, &mut p.companion_side),
            Self::Extra => (&mut p.companion_side, &mut p.side),
        };
        if *other == side {
            *other = *target;
        }
        *target = side;
    }
}

pub(in crate::view) struct Target<'a> {
    pub(in crate::view) name: &'a str,
    pub(in crate::view) status: &'static str,
    pub(in crate::view) action: &'static str,
    pub(in crate::view) help: String,
    pub(in crate::view) extra: bool,
}

fn ready_hint(v: &View) -> &'static str {
    if let Some(blocker) = switch_blocker(v) {
        blocker
    } else if !v.helper_installed {
        "请安装原生助手，并在系统设置中授予输入控制权限。"
    } else if !v.controls.helper_ready {
        "正在连接键鼠助手…"
    } else if !v.controls.can_take {
        "请确认主设备已允许控制，且双方的键鼠助手已就绪。"
    } else {
        ""
    }
}

// Layout is a preference, not proof that a portal is armed. Never guess
// which edge to use when the user has mapped individual displays.
fn return_hint(v: &View, extra: bool) -> String {
    let p = &v.settings;
    let emergency = if v.via_service && v.mode == Mode::Driven {
        "Ctrl+Alt+Win+Esc".to_owned()
    } else {
        Shortcut::Emergency.label(p)
    };
    let mut help = format!("{} · {emergency}", tr("紧急停止"));
    if p.mouse
        && (extra || v.mode == Mode::Driving)
        && v.controls.edges.iter().all(Option::is_none)
        && p.crossing_modifier == 0
    {
        let side = if extra { p.companion_side } else { p.side };
        let edge = match opposite(side) {
            Side::Left => "从对方屏幕左侧慢推返回本机",
            Side::Right => "从对方屏幕右侧慢推返回本机",
            Side::Top => "从对方屏幕上方慢推返回本机",
            Side::Bottom => "从对方屏幕下方慢推返回本机",
        };
        help = format!("{}  ·  {help}", tr(edge));
    }
    help
}

pub(in crate::view) fn input_target<'a>(
    v: &'a View,
    extra: Option<&'a View>,
) -> Option<Target<'a>> {
    let name = v.peer.as_deref()?;
    let mut target = Target {
        name,
        status: "键鼠在本机",
        action: "立即接管",
        help: String::new(),
        extra: false,
    };
    if v.alternate_input {
        target.action = "返回本机";
        target.status = "正在交接键鼠…";
        let Some(peer) = extra.filter(|peer| peer.alternate_input && peer.peer.is_some()) else {
            target.name = tr("额外设备");
            return Some(target);
        };
        target.name = peer.peer.as_deref()?;
        target.extra = true;
        if peer.tablet_reverse {
            target.action = "收回控制";
            target.status = if peer.mode == Mode::Driven {
                "平板正在控制本机"
            } else {
                "等待平板打开「遥控 → 触控板与键盘」…"
            };
        } else if peer.mode == Mode::Driving {
            target.status = if peer.tablet {
                "正在控制平板"
            } else {
                "正在控制第三台电脑"
            };
            target.help = return_hint(v, true);
        } else {
            target.status = if peer.tablet {
                "已选择平板，键鼠在本机"
            } else {
                "第三台电脑已选中，键鼠在本机"
            };
            target.action = "切回主连接";
        }
    } else if v.mode != Mode::Home {
        target.status = if v.mode == Mode::Driving {
            "正在控制对方"
        } else {
            "由对方控制"
        };
        target.action = "返回本机";
        target.help = return_hint(v, false);
    } else if !v.controls.can_take {
        target.help = tr(ready_hint(v)).to_owned();
    }
    Some(target)
}

#[cfg(test)]
mod tests {
    use super::{
        Arc, Instant, Mode, Position, Side, View, input_target, same_worker, selection_blocker,
    };

    fn connected(name: &str) -> View {
        View {
            peer: Some(name.to_owned()),
            ..Default::default()
        }
    }

    #[test]
    fn position_changes_do_not_touch_offset_or_permissions() {
        let mut view = connected("main");
        let settings = Arc::make_mut(&mut view.settings);
        settings.side = Side::Right;
        settings.companion_side = Side::Right;
        settings.along = 75;
        settings.drive = false;
        Position::Primary.place(settings, Side::Top);
        assert_eq!(
            (settings.side, settings.companion_side),
            (Side::Top, Side::Right)
        );
        Position::Extra.place(settings, Side::Top);
        assert_eq!(
            (settings.side, settings.companion_side),
            (Side::Right, Side::Top)
        );
        Position::Primary.place(settings, Side::Top);
        assert_eq!(
            (settings.side, settings.companion_side),
            (Side::Top, Side::Right)
        );
        assert_eq!(settings.along, 75);
        assert!(!settings.drive);
    }

    #[test]
    fn selection_does_not_survive_a_new_worker_with_the_same_session_number() {
        let (_tx, old) = flume::bounded(1);
        let (_tx2, new) = flume::bounded(1);
        assert!(same_worker(Some(&old), Some(&old.clone())));
        assert!(!same_worker(Some(&old), Some(&new)));
        assert!(!same_worker(Some(&old), None));
        assert!(!same_worker(None, None));
    }

    #[test]
    fn handoff_shows_the_actual_owner_and_a_safe_return() {
        let mut v = connected("main");
        let mut extra = connected("tablet");
        Arc::make_mut(&mut v.settings).companion_side = Side::Left;
        v.alternate_input = true;
        let changing = input_target(&v, None).unwrap();
        assert_eq!(changing.status, "正在交接键鼠…");
        assert_eq!(changing.action, "返回本机");
        extra.tablet = true;
        extra.alternate_input = true;
        let local = input_target(&v, Some(&extra)).unwrap();
        assert_eq!(local.name, "tablet");
        assert_eq!(local.action, "切回主连接");
        extra.mode = Mode::Driving;
        let active = input_target(&v, Some(&extra)).unwrap();
        assert!(active.help.contains("右侧"));
        assert!(active.help.contains("紧急停止"));
        extra.mode = Mode::Driven;
        extra.tablet_reverse = true;
        let reverse = input_target(&v, Some(&extra)).unwrap();
        assert_eq!(reverse.action, "收回控制");
        assert!(reverse.help.is_empty());
    }

    #[test]
    fn custom_display_maps_and_modifiers_hide_the_default_edge_hint() {
        let mut v = connected("main");
        v.mode = Mode::Driving;
        Arc::make_mut(&mut v.settings).side = Side::Bottom;
        assert!(input_target(&v, None).unwrap().help.contains("上方"));
        v.controls.edges.push(Some((Side::Right, 0)));
        assert!(!input_target(&v, None).unwrap().help.contains("上方"));
        v.controls.edges.clear();
        Arc::make_mut(&mut v.settings).crossing_modifier = 2;
        assert!(!input_target(&v, None).unwrap().help.contains("上方"));
        v.mode = Mode::Driven;
        v.via_service = true;
        assert!(
            input_target(&v, None)
                .unwrap()
                .help
                .contains("Ctrl+Alt+Win+Esc")
        );
    }

    #[test]
    fn manual_selection_explains_emergency_and_tablet_prerequisites() {
        let mut v = connected("main");
        let mut peer = connected("peer");
        v.controls.emergency = true;
        assert!(selection_blocker(&v, &peer).unwrap().contains("紧急停止"));
        v.controls.emergency = false;
        v.presentation_until = Some(Instant::now());
        assert!(selection_blocker(&v, &peer).is_none());
        peer.tablet = true;
        v.tablet_active = true;
        assert!(selection_blocker(&v, &peer).unwrap().contains("演示"));
        v.presentation_until = None;
        assert!(selection_blocker(&v, &peer).is_none());
        v.via_service = true;
        assert!(
            selection_blocker(&v, &peer)
                .unwrap()
                .contains("普通桌面助手")
        );
    }
}
