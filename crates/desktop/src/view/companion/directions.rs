//! Local permissions and observed activity, never a claim about remote consent.
//! Only live peers have rows. Invitations and remembered pairings are not routes.
use super::*;
mod diagnosis;
mod drop_status;
mod file_drop;
mod help;
use help::{Feature, Guide, Role, guide};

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
    Declined,
    OnSwitch,
    NoImages,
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

fn clipboard(peer: &View) -> Pair {
    // Tablet preferences belong to the invited session. Never borrow the
    // primary computer's policy, presentation state or receive directions.
    let p = &peer.settings;
    let send = if !p.clipboard
        || !p.send_clip
        || !p.clip_targets.unwrap_or_default().includes(peer.tablet)
    {
        Off
    } else if peer.recent.peer_accepts == Some(false) {
        Declined
    } else if !peer.tablet && peer.presentation_until.is_some() {
        Manual
    } else if peer.recent.peer_accepts.is_none() {
        Waiting
    } else if !p.instant {
        OnSwitch
    } else if p.pictures && !peer.recent.peer_images {
        NoImages
    } else {
        Allowed
    };
    [send, grant(p.clipboard && p.receive_clip)]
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
        clipboard(peer)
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

fn cell(
    id: (&'static str, usize),
    access: Access,
    help: Option<Guide>,
    cx: &mut Context<Desktop>,
) -> Div {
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
        Declined => "对方关闭",
        OnSwitch => "切换时",
        NoImages => "不收图片",
        Paused => "已暂停",
    };
    let frame = div().h(px(20.)).max_w_full();
    if let Some((page, section, reason)) = help {
        return frame.child(
            button(id, label)
                .ghost()
                .h(px(20.))
                .px(px(3.))
                .tooltip(tr(reason))
                .on_click(cx.listener(move |app, _, _, cx| app.jump_to_section(page, section, cx))),
        );
    }
    frame
        .truncate()
        .when(access == Active, |el| el.font_weight(FontWeight::SEMIBOLD))
        .child(tr(label))
}

fn split_edge(v: &View, extra: Option<&View>) -> bool {
    v.edge_enabled
        && v.settings.side == v.settings.companion_side
        && v.peer.is_some()
        && extra.is_some_and(|peer| peer.peer.is_some())
        && !v.controls.edges.iter().any(Option::is_some)
}

fn half(side: Side, primary: bool) -> &'static str {
    match (side, primary) {
        (Side::Left | Side::Right, true) => "上半区",
        (Side::Left | Side::Right, false) => "下半区",
        (Side::Top | Side::Bottom, true) => "左半区",
        (Side::Top | Side::Bottom, false) => "右半区",
    }
}

fn device_row(
    app: &Desktop,
    role: Role,
    zone: file_drop::Zone,
    expanded: &Entity<Option<Recipient>>,
    split: bool,
    dark: bool,
    cx: &mut Context<Desktop>,
) -> Option<(Div, Option<Div>)> {
    let v = &app.state;
    let (title, name, side, features) = match role {
        Role::Primary => (
            "主设备",
            v.peer.as_ref()?,
            (!v.controls.edges.iter().any(Option::is_some)).then_some(v.settings.side),
            [primary_input(v), clipboard(v), files(v, Some(v))],
        ),
        Role::Extra(peer) if zone.file_only_pc => (
            "额外电脑",
            peer.peer.as_ref()?,
            None,
            [
                [Unsupported; 2],
                [Unsupported; 2],
                [files(v, Some(peer))[0], Unsupported],
            ],
        ),
        Role::Extra(peer) => (
            if peer.tablet {
                "平板"
            } else {
                "额外电脑"
            },
            peer.peer.as_ref()?,
            Some(v.settings.companion_side),
            extra_features(v, peer),
        ),
        Role::Phone => ("手机文件", v.phone.peer.as_ref()?, None, phone_features(v)),
    };
    // Put identity above the four features so a long device name never
    // squeezes the English status buttons or obscures a split-edge label.
    let mut label = tr(title).to_owned();
    if let Some(side) = side {
        label.push_str(" · ");
        label.push_str(tr(side_label(side)));
        if split {
            label.push(' ');
            label.push_str(tr(half(side, matches!(role, Role::Primary))));
        }
    }
    let (inspect, report) = diagnosis::inspector(app, role, &zone.recipient, expanded, dark, cx);
    let report = report.map(|details| {
        div()
            .v_flex()
            .gap(px(6.))
            .pt(px(8.))
            .child(
                div()
                    .h_flex()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{} · {}", tr("设备诊断"), tr(title))),
                    )
                    .child(literal_hint(dark, name.to_owned()).min_w_0().truncate()),
            )
            .child(details)
    });
    let identity = div()
        .h_flex()
        .gap(px(8.))
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::SEMIBOLD)
                .child(label),
        )
        .child(
            literal_hint(dark, name.to_owned())
                .min_w_0()
                .flex_1()
                .truncate(),
        )
        .child(zone.badge(dark, features[2][0]))
        .child(inspect);
    let mut channels = div().h_flex().gap(px(4.)).child(
        div()
            .v_flex()
            .flex_none()
            .w(px(62.))
            .gap(px(2.))
            .child(format!("{} →", tr("发送")))
            .child(format!("{} ←", tr("接收"))),
    );
    for (feature, [out, incoming]) in [Feature::Input, Feature::Clipboard, Feature::Files]
        .into_iter()
        .zip(features)
    {
        let index = feature as usize * 2;
        channels = channels.child(
            column()
                .child(cell(
                    (title, index),
                    out,
                    guide(v, role, feature, true, out),
                    cx,
                ))
                .child(cell(
                    (title, index + 1),
                    incoming,
                    guide(v, role, feature, false, incoming),
                    cx,
                )),
        );
    }
    let row = div()
        .v_flex()
        .gap(px(3.))
        .py(px(6.))
        .text_size(px(12.))
        .line_height(px(18.))
        .child(identity)
        .child(channels.child(drop_status::cell(app, role, cx)));
    Some((zone.wrap(row, cx), report))
}

impl Desktop {
    pub(in crate::view) fn sharing_directions(
        &self,
        dark: bool,
        extra: Option<&View>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let v = &self.state;
        let split = split_edge(v, extra);
        let secondary = self.secondary_pc.as_ref().map(|r| r.snapshot());
        let expanded = window.use_keyed_state("device-diagnostics", cx, |_, _| None::<Recipient>);
        let zones = file_drop::zones(self, extra, secondary.as_ref(), window, cx);
        if expanded.read(cx).as_ref().is_some_and(|old| {
            !zones
                .iter()
                .flatten()
                .any(|(_, zone)| old.matches(&zone.recipient))
        }) {
            expanded.update(cx, |selected, _| *selected = None);
        }
        if expanded.read(cx).is_some() && window.is_window_active() {
            diagnosis::refresh_age(window, cx);
        }
        let rows: Vec<_> = zones
            .into_iter()
            .flatten()
            .filter_map(|(role, zone)| device_row(self, role, zone, &expanded, split, dark, cx))
            .collect();
        if rows.is_empty() {
            return None;
        }
        let mut header = line()
            .gap(px(4.))
            .min_h(px(36.))
            .child(hint(dark, "本机").flex_none().w(px(62.)));
        for (id, label, page) in [
            ("directions-input", "键鼠", Page::Mouse),
            ("directions-clipboard", "剪贴板", Page::Clipboard),
            ("directions-files", "文件", Page::Files),
            ("directions-chat", "随手发", Page::Chat),
        ] {
            header =
                header.child(
                    column().child(button(id, label).ghost().px(px(4.)).on_click(
                        cx.listener(move |app, _, _, cx| app.jump_to_section(page, "", cx)),
                    )),
                );
        }
        let mut panel = card(dark).child(header);
        // Keep variable-height guidance below every drop target. A fresh
        // network sample must never shift another recipient under a drag.
        let mut report = None;
        for (row, details) in rows {
            panel = panel.child(divider(dark)).child(row);
            report = report.or(details);
        }
        panel = panel.when_some(report, |p, report| p.child(divider(dark)).child(report));
        Some(
            panel.child(divider(dark)).child(
                hint(
                    dark,
                    "本机允许后仍需对方同意。「—」表示不支持。悬停查看限制原因，点按可前往对应设置。",
                )
                .py(px(8.)),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Access::*, Arc, Feature, Instant, Mode, Page, Role, View, clipboard, extra_features,
        extra_input, files, guide, phone_features, primary_input,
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
        assert_eq!(clipboard(&v), [Manual, Allowed]);
        assert_eq!(files(&v, Some(&v)), [Allowed; 2]);
        Arc::make_mut(&mut v.settings).clipboard = false;
        assert_eq!(clipboard(&v), [Off; 2]);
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
            [[NotReady, Ask], [Waiting, Off], [Off, Allowed]]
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

    #[test]
    fn clipboard_uses_the_policy_of_each_connection() {
        let mut v = connected();
        let mut tablet = connected();
        tablet.tablet = true;
        assert_eq!(clipboard(&v), [Waiting, Allowed]);
        v.recent.peer_accepts = Some(false);
        assert_eq!(clipboard(&v), [Declined, Allowed]);
        assert_eq!(clipboard(&tablet), [Waiting, Allowed]);
        tablet.recent.peer_accepts = Some(true);
        assert_eq!(clipboard(&tablet), [NoImages, Allowed]);
        tablet.recent.peer_images = true;
        assert_eq!(clipboard(&tablet), [Allowed, Allowed]);
        v.recent.peer_accepts = Some(true);
        assert_eq!(clipboard(&v), [NoImages, Allowed]);
        v.recent.peer_images = true;
        assert_eq!(clipboard(&v), [Allowed, Allowed]);
        Arc::make_mut(&mut v.settings).instant = false;
        assert_eq!(clipboard(&v), [OnSwitch, Allowed]);
        Arc::make_mut(&mut v.settings).send_clip = false;
        assert_eq!(clipboard(&v), [Off, Allowed]);
        assert_eq!(clipboard(&tablet), [Allowed, Allowed]);
        tablet.recent.peer_accepts = Some(false);
        assert_eq!(clipboard(&tablet), [Declined, Allowed]);
        Arc::make_mut(&mut tablet.settings).receive_clip = false;
        assert_eq!(clipboard(&tablet), [Declined, Off]);
    }

    #[test]
    fn routing_is_reflected_in_both_rows_and_the_correct_help_section() {
        use twindesk_runtime::ClipTargets;
        let mut main = connected();
        let mut tablet = connected();
        tablet.tablet = true;
        for target in [
            ClipTargets::Both,
            ClipTargets::Primary,
            ClipTargets::Tablet,
            ClipTargets::Paused,
        ] {
            Arc::make_mut(&mut main.settings).clip_targets = Some(target);
            Arc::make_mut(&mut tablet.settings).clip_targets = Some(target);
            for (peer, role) in [(&main, Role::Primary), (&tablet, Role::Extra(&tablet))] {
                let [out, incoming] = clipboard(peer);
                assert_eq!(incoming, Allowed);
                if target.includes(peer.tablet) {
                    assert_eq!(out, Waiting);
                } else {
                    assert_eq!(out, Off);
                    assert!(matches!(
                        guide(&main, role, Feature::Clipboard, true, out),
                        Some((Page::Devices, "剪贴板发送目标", _))
                    ));
                }
            }
        }
    }

    #[test]
    fn split_edges_keep_the_primary_in_the_first_half() {
        use super::{Side, half, split_edge};
        let mut v = connected();
        let mut peer = connected();
        Arc::make_mut(&mut v.settings).companion_side = v.settings.side;
        assert!(!split_edge(&v, Some(&peer)));
        v.edge_enabled = true;
        assert!(split_edge(&v, Some(&peer)));
        peer.peer = None;
        assert!(!split_edge(&v, Some(&peer)));
        for side in [Side::Left, Side::Right] {
            assert_eq!(half(side, true), "上半区");
            assert_eq!(half(side, false), "下半区");
        }
        for side in [Side::Top, Side::Bottom] {
            assert_eq!(half(side, true), "左半区");
            assert_eq!(half(side, false), "右半区");
        }
    }

    #[test]
    fn restriction_links_follow_current_input_owner_and_permissions() {
        let mut v = connected();
        let reason = |v: &View| guide(v, Role::Primary, Feature::Input, true, primary_input(v)[0]);
        assert!(reason(&v).is_none());
        v.controls.locked = true;
        assert!(matches!(reason(&v), Some((Page::Mouse, "共享", _))));
        v.controls.locked = false;
        v.controls.helper_ready = false;
        assert!(matches!(
            reason(&v),
            Some((Page::Diagnostics, "系统权限", _))
        ));
        v.alternate_input = true;
        assert!(matches!(
            reason(&v),
            Some((Page::Devices, "当前键鼠目标", _))
        ));
        let out = files(&v, None)[0];
        assert!(matches!(
            guide(&v, Role::Phone, Feature::Files, true, out),
            Some((Page::Devices, "当前键鼠目标", _))
        ));
        Arc::make_mut(&mut v.settings).send_files = false;
        assert!(matches!(
            guide(&v, Role::Phone, Feature::Files, true, files(&v, None)[0]),
            Some((Page::Files, "", _))
        ));
    }

    #[test]
    fn tablet_restrictions_link_to_the_correct_switches() {
        let mut main = connected();
        let mut peer = connected();
        peer.tablet = true;
        for feature in [Feature::Clipboard, Feature::Files] {
            for out in [false, true] {
                assert!(matches!(
                    guide(&main, Role::Extra(&peer), feature, out, Off),
                    Some((Page::Devices, "平板共享范围", _))
                ));
            }
        }
        Arc::make_mut(&mut main.settings).send_files = false;
        assert!(matches!(
            guide(&main, Role::Extra(&peer), Feature::Files, true, Off),
            Some((Page::Files, _, _))
        ));
    }

    #[test]
    fn tablet_hint_and_reverse_grant_are_distinct() {
        let mut v = connected();
        let mut peer = connected();
        v.tablet_active = true;
        peer.tablet = true;
        peer.tablet_reason = "accessibility".into();
        let [send, receive] = extra_input(&v, &peer);
        let tip = |out, status| guide(&v, Role::Extra(&peer), Feature::Input, out, status);
        assert!(
            matches!(tip(true, send), Some((Page::Devices, "手机与平板", text)) if text.contains("无障碍"))
        );
        assert!(
            matches!(tip(false, receive), Some((Page::Devices, "手机与平板", text)) if text.contains("授权"))
        );
    }
}
