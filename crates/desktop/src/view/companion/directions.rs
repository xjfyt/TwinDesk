//! Local permissions and observed activity, never a claim about remote consent.
//! Only live peers have rows. Invitations and remembered pairings are not routes.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Access {
    Unsupported,
    Off,
    Allowed,
    NotReady,
    Select,
    Ask,
    Waiting,
    Mouse,
    Keyboard,
    Active,
    Manual,
    Paused,
}

use Access::*;

type Pair = [Access; 2]; // Outgoing, incoming, relative to this computer.

fn grant(on: bool) -> Access {
    if on { Allowed } else { Off }
}

fn primary_input(v: &View) -> Pair {
    let p = &v.settings;
    let control = |enabled: bool, mode| {
        if !enabled || !(p.mouse || (p.keyboard && p.hotkey_switch == 2)) {
            Off
        } else if v.mode == mode {
            Active
        } else if v.alternate_input
            || v.mode != Mode::Home
            || v.controls.locked
            || v.controls.emergency
            || v.controls.direct.exclusive()
            || !v.controls.helper_ready
        {
            NotReady
        } else if !p.mouse {
            Keyboard
        } else if mode == Mode::Driving && !v.controls.can_take {
            NotReady
        } else if !p.keyboard {
            Mouse
        } else {
            Allowed
        }
    };
    [
        control(p.drive, Mode::Driving),
        control(p.driven, Mode::Driven),
    ]
}

fn extra_input(v: &View, peer: &View) -> Pair {
    let p = &v.settings;
    let selected = v.alternate_input && peer.alternate_input;
    let blocked = v.peer.is_none()
        || v.controls.locked
        || v.controls.emergency
        || v.controls.direct.exclusive()
        || v.professional.busy
        || v.alternate_input != peer.alternate_input
        || (peer.tablet && (v.via_service || v.presentation_until.is_some() || !v.tablet_active));
    let send = if !p.mouse || !p.drive {
        Off
    } else if selected && !peer.tablet_reverse && peer.mode == Mode::Driving {
        Active
    } else if blocked
        || (v.mode != Mode::Home && !v.edge_enabled)
        || peer.tablet_reverse
        || (peer.tablet && !peer.tablet_ready)
        || (selected && !peer.controls.can_take)
    {
        NotReady
    } else if !selected && !v.edge_enabled {
        Select
    } else if !p.keyboard || (peer.tablet && !peer.tablet_keyboard) {
        Mouse
    } else {
        Allowed
    };
    let receive = if !peer.tablet {
        Unsupported
    } else if !p.mouse || !p.driven {
        Off
    } else if selected && peer.tablet_reverse {
        if peer.mode == Mode::Driven {
            Active
        } else {
            Waiting
        }
    } else if blocked || selected || v.mode != Mode::Home {
        NotReady
    } else {
        Ask
    };
    [send, receive]
}

fn clipboard(v: &View, peer: &View) -> Pair {
    let p = &v.settings;
    let q = &peer.settings;
    let on = p.clipboard && q.clipboard;
    let send = if !on || !p.send_clip || !q.send_clip {
        Off
    } else if !peer.tablet && v.presentation_until.is_some() {
        Manual
    } else {
        Allowed
    };
    [send, grant(on && p.receive_clip && q.receive_clip)]
}

fn files(v: &View, peer: Option<&View>) -> Pair {
    let (p, sending, paused, receiving) = match peer {
        Some(peer) => (
            &peer.settings,
            peer.sending,
            peer.paused,
            peer.progress[1].is_some(),
        ),
        None => (
            &v.settings,
            v.phone.sending,
            v.phone.paused,
            v.phone.receiving,
        ),
    };
    let out = if !v.settings.send_files || !p.send_files {
        Off
    } else if paused {
        Paused
    } else if sending {
        Active
    } else if v.mode != Mode::Home || v.alternate_input || v.professional.busy || v.code.is_some() {
        NotReady
    } else {
        Allowed
    };
    let incoming = if !v.settings.receive_files || !p.receive_files {
        Off
    } else if receiving {
        Active
    } else {
        Allowed
    };
    [out, incoming]
}

fn extra_features(v: &View, peer: &View) -> [Pair; 3] {
    let mut transfer = files(v, Some(peer));
    let clip = if peer.tablet {
        clipboard(v, peer)
    } else {
        transfer[1] = Unsupported;
        [Unsupported; 2]
    };
    [extra_input(v, peer), clip, transfer]
}

fn phone_features(v: &View) -> [Pair; 3] {
    [[Unsupported; 2], [Unsupported; 2], files(v, None)]
}

fn column() -> Div {
    div().v_flex().flex_1().min_w_0().items_center().gap(px(2.))
}

fn cell(dark: bool, access: Access) -> Div {
    let label = match access {
        Unsupported => "—",
        Off => "已关闭",
        Allowed => "已允许",
        NotReady => "未就绪",
        Select => "需切换",
        Ask => "需授权",
        Waiting => "等待中",
        Mouse => "仅鼠标",
        Keyboard => "仅键盘",
        Active => "使用中",
        Manual => "仅手动",
        Paused => "已暂停",
    };
    div()
        .truncate()
        .when(matches!(access, Unsupported | Off | NotReady), |el| {
            el.text_color(muted(dark))
        })
        .when(access == Active, |el| el.font_weight(FontWeight::SEMIBOLD))
        .child(tr(label))
}

fn device_row(
    dark: bool,
    role: &'static str,
    name: &str,
    side: Option<Side>,
    features: [Pair; 3],
) -> Div {
    let label = match side {
        Some(side) => format!("{} · {}", tr(role), tr(side_label(side))),
        None => tr(role).to_owned(),
    };
    line()
        .gap(px(4.))
        .text_size(px(12.))
        .line_height(px(18.))
        .child(
            div()
                .v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(div().truncate().child(label))
                .child(literal_hint(dark, name.to_owned()).truncate()),
        )
        .child(
            div()
                .v_flex()
                .flex_none()
                .w(px(62.))
                .gap(px(2.))
                .child(format!("{} →", tr("发送")))
                .child(format!("{} ←", tr("接收"))),
        )
        .children(
            features
                .map(|[out, incoming]| column().child(cell(dark, out)).child(cell(dark, incoming))),
        )
}

impl Desktop {
    pub(in crate::view) fn sharing_directions(
        &self,
        dark: bool,
        extra: Option<&View>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let v = &self.state;
        let mut rows = Vec::new();
        if let Some(name) = &v.peer {
            rows.push(device_row(
                dark,
                "主设备",
                name,
                (!v.controls.edges.iter().any(Option::is_some)).then_some(v.settings.side),
                [primary_input(v), clipboard(v, v), files(v, Some(v))],
            ));
        }
        if let Some(peer) = extra
            && let Some(name) = &peer.peer
        {
            rows.push(device_row(
                dark,
                if peer.tablet {
                    "平板"
                } else {
                    "额外电脑"
                },
                name,
                Some(v.settings.companion_side),
                extra_features(v, peer),
            ));
        }
        if let Some(name) = &v.phone.peer {
            rows.push(device_row(dark, "手机文件", name, None, phone_features(v)));
        }
        if rows.is_empty() {
            return None;
        }
        let mut header = line()
            .gap(px(4.))
            .min_h(px(36.))
            .child(hint(dark, "设备").flex_1().min_w_0())
            .child(hint(dark, "本机").flex_none().w(px(62.)));
        for (id, label, page) in [
            ("directions-input", "键鼠", Page::Mouse),
            ("directions-clipboard", "剪贴板", Page::Clipboard),
            ("directions-files", "文件", Page::Files),
        ] {
            header = header.child(
                column().child(
                    button(id, label)
                        .ghost()
                        .on_click(cx.listener(move |app, _, _, cx| app.navigate(page, cx))),
                ),
            );
        }
        let mut panel = card(dark).child(header);
        for row in rows {
            panel = panel.child(divider(dark)).child(row);
        }
        Some(
            panel.child(divider(dark)).child(
                hint(
                    dark,
                    "显示本机权限，实际收发还需对方允许。「—」表示此连接不支持。",
                )
                .py(px(8.)),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Access::*, Arc, Instant, Mode, View, clipboard, extra_features, extra_input, files,
        phone_features, primary_input,
    };

    fn connected() -> View {
        let mut v = View {
            peer: Some("name".into()),
            ..Default::default()
        };
        let p = Arc::make_mut(&mut v.settings);
        p.receive_files = true;
        p.send_files = true;
        p.clipboard = true;
        v.controls.can_take = true;
        v.controls.helper_ready = true;
        v
    }

    #[test]
    fn primary_distinguishes_readiness_direction_and_presentation() {
        let mut v = connected();
        v.controls.can_take = false;
        assert_eq!(primary_input(&v), [NotReady, Allowed]);
        Arc::make_mut(&mut v.settings).keyboard = false;
        v.controls.can_take = true;
        assert_eq!(primary_input(&v), [Mouse, Mouse]);
        v.alternate_input = true;
        assert_eq!(primary_input(&v), [NotReady; 2]);
        v.alternate_input = false;
        v.presentation_until = Some(Instant::now());
        assert_eq!(clipboard(&v, &v), [Manual, Allowed]);
        assert_eq!(files(&v, Some(&v)), [Allowed; 2]);
        Arc::make_mut(&mut v.settings).clipboard = false;
        assert_eq!(clipboard(&v, &v), [Off; 2]);
    }

    #[test]
    fn phone_and_extra_computer_do_not_inherit_main_capabilities() {
        let mut v = connected();
        let mut peer = connected();
        assert_eq!(
            extra_features(&v, &peer),
            [
                [Select, Unsupported],
                [Unsupported; 2],
                [Allowed, Unsupported]
            ]
        );
        Arc::make_mut(&mut peer.settings).send_files = false;
        assert_eq!(extra_features(&v, &peer)[2], [Off, Unsupported]);
        v.phone.receiving = true;
        assert_eq!(
            phone_features(&v),
            [[Unsupported; 2], [Unsupported; 2], [Allowed, Active]]
        );
        Arc::make_mut(&mut v.settings).send_files = false;
        assert_eq!(phone_features(&v)[2], [Off, Active]);
    }

    #[test]
    fn tablet_grants_are_directional_and_mutually_exclusive() {
        let mut v = connected();
        let mut peer = connected();
        v.tablet_active = true;
        peer.tablet = true;
        Arc::make_mut(&mut peer.settings).receive_clip = false;
        Arc::make_mut(&mut v.settings).send_files = false;
        assert_eq!(
            extra_features(&v, &peer),
            [[NotReady, Ask], [Allowed, Off], [Off, Allowed]]
        );
        peer.tablet_ready = true;
        v.edge_enabled = true;
        assert_eq!(extra_input(&v, &peer), [Mouse, Ask]);
        v.alternate_input = true;
        assert_eq!(extra_input(&v, &peer), [NotReady; 2]);
        peer.alternate_input = true;
        peer.tablet_reverse = true;
        assert_eq!(extra_input(&v, &peer), [NotReady, Waiting]);
        peer.mode = Mode::Driven;
        assert_eq!(extra_input(&v, &peer), [NotReady, Active]);
        peer.tablet_reverse = false;
        peer.mode = Mode::Driving;
        assert_eq!(extra_input(&v, &peer), [Active, NotReady]);
    }
}
