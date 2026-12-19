//! A compact map of the two local edge preferences, not a shared desktop.
//! Drawing a screen never selects it, authorizes input, or moves the pointer.
use super::*;
use targets::Target;
use twindesk_runtime::{InputAction, TabletControl};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
    Here,
    Primary,
    Extra,
}

// During a handoff the two input workers can report different owners. Do
// not light up a destination based on a selection alone.
fn receiver(v: &View, extra: Option<&View>) -> Option<Screen> {
    if v.alternate_input {
        let peer = extra.filter(|p| p.alternate_input && p.peer.is_some())?;
        return match peer.mode {
            Mode::Driving if !peer.tablet_reverse => Some(Screen::Extra),
            Mode::Home | Mode::Driven => Some(Screen::Here),
            _ => None,
        };
    }
    if extra.is_some_and(|p| p.alternate_input) {
        return None;
    }
    Some(if v.mode == Mode::Driving {
        Screen::Primary
    } else {
        Screen::Here
    })
}

// Saved roles are display-only. Only a live worker may participate in a
// placement, selection, handoff or swap. Do not store any extra identities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Saved<'a> {
    role: &'static str,
    name: &'a str,
}

fn saved_primary(v: &View) -> Option<Saved<'_>> {
    if v.peer.is_some() || v.code.is_some() {
        return None;
    }
    Some(Saved {
        role: "主设备",
        name: &v.paired.as_ref()?.name,
    })
}

fn saved_extra<'a>(v: &'a View, extra: Option<&'a View>) -> Option<Saved<'a>> {
    if !v.settings.multi_device || v.code.is_some() {
        return None;
    }
    let (saved, tablet) = if let Some(peer) = extra {
        if peer.peer.is_some() || peer.code.is_some() {
            return None;
        }
        (peer.paired.as_ref()?, peer.tablet)
    } else {
        // A tablet listener exits on disconnect, unlike a desktop worker.
        // A new occupant always replaces this hint, even during pairing.
        (v.tablet_paired.as_ref()?, true)
    };
    if v.paired.as_ref().is_some_and(|main| main.id == saved.id) {
        return None;
    }
    Some(Saved {
        role: if tablet { "平板" } else { "额外电脑" },
        name: &saved.name,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReturnEdge {
    screen: Screen,
    side: Side,
    through: bool,
}

fn return_edge(v: &View, extra: Option<&View>) -> Option<ReturnEdge> {
    let p = &v.settings;
    if v.peer.is_none()
        || !p.mouse
        || !p.drive
        || p.crossing_modifier != 0
        || v.controls.edges.iter().any(Option::is_some)
        || v.controls.locked
        || v.controls.emergency
        || v.controls.direct.exclusive()
    {
        return None;
    }
    let screen = receiver(v, extra)?;
    let side = match screen {
        Screen::Primary => opposite(p.side),
        Screen::Extra => opposite(p.companion_side),
        Screen::Here => return None,
    };
    let through = v.peer_through
        && through_blocker(v).is_none()
        && extra.is_some_and(|peer| {
            peer.peer.is_some()
                && !peer.tablet_reverse
                && (!peer.tablet
                    || (screen == Screen::Primary
                        && v.tablet_active
                        && p.multi_device
                        && !v.via_service
                        && v.presentation_until.is_none()
                        && peer.tablet_ready))
        });
    Some(ReturnEdge {
        screen,
        side,
        through,
    })
}

impl ReturnEdge {
    fn strip(self) -> Div {
        let third = relative(1. / 3.);
        let mark = div().absolute().rounded_full().bg(if self.through {
            rgb(0xe5a300)
        } else {
            rgb(ACCENT)
        });
        let (start, span) = if self.through {
            (third, third)
        } else {
            (relative(0.1), relative(0.8))
        };
        match self.side {
            Side::Top => mark.top(px(0.)).left(start).w(span).h(px(3.)),
            Side::Bottom => mark.bottom(px(0.)).left(start).w(span).h(px(3.)),
            Side::Left => mark.left(px(0.)).top(start).h(span).w(px(3.)),
            Side::Right => mark.right(px(0.)).top(start).h(span).w(px(3.)),
        }
    }
}

#[derive(Clone)]
struct Drag {
    device: Position,
    layout: Layout,
    worker: Option<flume::Receiver<()>>,
}

impl Drag {
    fn apply(&self, app: &mut Desktop, side: Side, cx: &mut Context<Desktop>) {
        if self.layout.extra.is_some()
            && !same_worker(
                self.worker.as_ref(),
                app.file_peer.as_ref().map(|p| &p.updates),
            )
        {
            app.message = "布局或连接已改变，请重新操作。".into();
            cx.notify();
            return;
        }
        if self.device.side(&app.state.settings) != side {
            app.edit_layout(
                self.layout,
                |prefs| place(self.device, prefs, side, self.layout.extra.is_some()),
                cx,
            );
        }
    }
}

pub(super) fn place(device: Position, p: &mut Preferences, side: Side, paired: bool) {
    if paired {
        device.place(p, side);
    } else if matches!(device, Position::Primary) {
        // Moving the main display alone must not move an absent tablet.
        p.side = side;
    }
}

struct Ghost(&'static str);
impl Render for Ghost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(12.))
            .py(px(6.))
            .rounded(px(6.))
            .bg(rgb(ACCENT))
            .text_color(rgb(0xffffff))
            .child(tr(self.0))
    }
}

struct Map<'a> {
    state: &'a View,
    peer: Option<&'a View>,
    layout: Layout,
    active: Option<Screen>,
    saved: [Option<Saved<'a>>; 2],
    edge: Option<ReturnEdge>,
    dark: bool,
    edit: bool,
    saving: bool,
    worker: Option<&'a flume::Receiver<()>>,
}

// A shared slot describes geometry only. Its second route is live only
// after the user arms it for this session. Saved tiles are never draggable.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Split {
    Rows,
    Columns,
}

pub(in crate::view) fn split_hint(side: Side, enabled: bool) -> &'static str {
    match (side, enabled) {
        (Side::Left | Side::Right, false) => {
            "本次连接启用触边后，上半段进入主设备，中点及以下进入额外设备。"
        }
        (Side::Left | Side::Right, true) => "上半段进入主设备，中点及以下进入额外设备。",
        (Side::Top | Side::Bottom, false) => {
            "本次连接启用触边后，左半段进入主设备，中点及右侧进入额外设备。"
        }
        (Side::Top | Side::Bottom, true) => "左半段进入主设备，中点及右侧进入额外设备。",
    }
}

impl Map<'_> {
    fn tile(&self, screen: Screen, role: &'static str, name: &str) -> Div {
        let active = self.active == Some(screen);
        let selected = screen == Screen::Extra
            && self.state.alternate_input
            && self.peer.is_some_and(|p| p.alternate_input)
            && !active;
        let accent = rgb(ACCENT);
        let ink = foreground(self.dark);
        div()
            .v_flex()
            .items_center()
            .justify_center()
            .w_full()
            .min_w_0()
            .h(px(if self.edit { 52. } else { 66. }))
            .relative()
            .px(px(5.))
            .gap(px(2.))
            .border_1()
            .rounded(px(8.))
            .border_color(if active || selected {
                accent
            } else {
                ink.alpha(0.16)
            })
            .bg(if active {
                accent.alpha(if self.dark { 0.23 } else { 0.11 })
            } else {
                ink.alpha(0.035)
            })
            .child(
                div()
                    .h_flex()
                    .justify_center()
                    .items_center()
                    .gap(px(4.))
                    .max_w_full()
                    .when(active, |r| r.child(dot(accent, 6.)))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr(role)),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .text_center()
                    .truncate()
                    .text_size(px(12.))
                    .child(name.to_owned()),
            )
            .when(
                !self.edit && (screen != Screen::Here || self.state.peer.is_some()),
                |el| {
                    let status = match screen {
                        Screen::Here
                            if self.state.mode == Mode::Driven
                                || self.peer.is_some_and(|p| {
                                    p.mode == Mode::Driven && p.alternate_input
                                }) =>
                        {
                            "由对方控制"
                        }
                        Screen::Here if active => "键鼠在本机",
                        Screen::Here if self.active.is_some() => "正在控制对方",
                        Screen::Here => "正在交接键鼠…",
                        _ => "已连接",
                    };
                    el.child(hint(self.dark, status).truncate().max_w_full())
                },
            )
            .when_some(
                self.edge.filter(|edge| edge.screen == screen),
                |el, edge| el.child(edge.strip()),
            )
    }

    fn offline(&self, saved: Saved<'_>) -> Div {
        div()
            .v_flex()
            .items_center()
            .justify_center()
            .w_full()
            .min_w_0()
            .h(px(66.))
            .px(px(5.))
            .gap(px(2.))
            .rounded(px(8.))
            .border_1()
            .border_dashed()
            .border_color(muted(self.dark).alpha(0.52))
            .child(hint(self.dark, saved.role).truncate().max_w_full())
            .child(
                literal_hint(self.dark, saved.name.to_owned())
                    .truncate()
                    .max_w_full(),
            )
            .child(hint(self.dark, "未连接").truncate().max_w_full())
    }

    fn split(&self, side: Side) -> Option<Split> {
        let p = &self.state.settings;
        let visible = |live: bool, saved: Option<Saved<'_>>| live || !self.edit && saved.is_some();
        if p.side != side
            || p.companion_side != side
            || !visible(self.state.peer.is_some(), self.saved[0])
            || !visible(self.peer.is_some(), self.saved[1])
        {
            return None;
        }
        Some(match side {
            Side::Left | Side::Right => Split::Rows,
            Side::Top | Side::Bottom => Split::Columns,
        })
    }

    fn split_hint(&self) -> Option<&'static str> {
        self.state.peer.as_ref()?;
        self.peer?;
        self.split(self.state.settings.side)?;
        Some(split_hint(
            self.state.settings.side,
            self.state.edge_enabled,
        ))
    }

    fn slot(&self, side: Side, cx: &Context<Desktop>) -> Div {
        let columns = self.split(side) == Some(Split::Columns);
        let mut items = if columns {
            div().h_flex()
        } else {
            div().v_flex()
        }
        .w_full()
        .gap(px(4.));
        // Keep the primary first even when it is offline and the extra is live.
        let mut occupied = false;
        for (device, screen, role, name, saved) in [
            (
                Position::Primary,
                Screen::Primary,
                "主设备",
                self.state.peer.as_deref(),
                self.saved[0],
            ),
            (
                Position::Extra,
                Screen::Extra,
                if self.peer.is_some_and(|p| p.tablet) {
                    "平板"
                } else {
                    "额外电脑"
                },
                self.peer.and_then(|p| p.peer.as_deref()),
                self.saved[1],
            ),
        ] {
            if device.side(&self.state.settings) != side {
                continue;
            }
            let cell = |tile: Div| tile.when(columns, |el| el.flex_1());
            let Some(name) = name else {
                if let Some(saved) = saved.filter(|_| !self.edit) {
                    items = items.child(cell(self.offline(saved)));
                }
                continue;
            };
            occupied = true;
            let tile = cell(self.tile(screen, role, name))
                .id(("devices-screen", screen as usize))
                .when(self.edit && !self.saving, |el| {
                    el.cursor_move().hover(|s| s.opacity(0.8)).on_drag(
                        Drag {
                            device,
                            layout: self.layout,
                            worker: self.worker.cloned(),
                        },
                        move |_, _, _, cx| cx.new(|_| Ghost(role)),
                    )
                });
            items = items.child(tile);
        }
        if !occupied && self.edit {
            items = items.child(
                div()
                    .h(px(52.))
                    .w_full()
                    .h_flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(8.))
                    .border_1()
                    .border_dashed()
                    .border_color(muted(self.dark).alpha(0.5))
                    .child(hint(self.dark, side_label(side))),
            );
        }
        div()
            .flex_1()
            .min_w_0()
            // With one spacer on each side, 1:4:1 gives two tiles the
            // same width as a pair of single screens in the 1:1:1 row.
            .when(columns, |el| el.flex_grow(4.))
            .child(items.id(("devices-side", side as usize)).when(
                self.edit && !self.saving,
                |el| {
                    el.rounded(px(8.))
                        .drag_over::<Drag>(|s, _, _, _| s.bg(rgb(ACCENT).alpha(0.22)))
                        .on_drop(
                            cx.listener(move |app, drag: &Drag, _, cx| drag.apply(app, side, cx)),
                        )
                },
            ))
    }

    fn draw(&self, cx: &Context<Desktop>) -> Div {
        let p = &self.state.settings;
        let row = |side| {
            let blank = || div().flex_1().min_w_0();
            div()
                .h_flex()
                .w_full()
                .items_center()
                .gap(px(6.))
                .child(blank())
                .child(self.slot(side, cx))
                .child(blank())
        };
        let show = |side| {
            self.edit
                || (self.state.peer.is_some() || self.saved[0].is_some()) && p.side == side
                || (self.peer.is_some() || self.saved[1].is_some()) && p.companion_side == side
        };
        div()
            .v_flex()
            .w_full()
            .gap(px(6.))
            .pt(px(12.))
            .when(show(Side::Top), |el| el.child(row(Side::Top)))
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(6.))
                    .child(self.slot(Side::Left, cx))
                    .child(div().flex_1().min_w_0().child(self.tile(
                        Screen::Here,
                        "本机",
                        &self.state.name,
                    )))
                    .child(self.slot(Side::Right, cx)),
            )
            .when(show(Side::Bottom), |el| el.child(row(Side::Bottom)))
            .when_some(self.split_hint(), |el, label| {
                el.child(hint(self.dark, label))
            })
            .when(!self.edit && self.saved.iter().any(Option::is_some), |el| {
                el.child(hint(
                    self.dark,
                    "虚线表示未连接设备的预设方位，不占用触边。",
                ))
            })
            .when(self.edge.is_some_and(|edge| edge.through), |el| {
                el.child(hint(
                    self.dark,
                    "慢推返回本机。松开按键后快速推过黄色短线，可尝试直达另一台设备。",
                ))
            })
    }
}

impl Desktop {
    pub(in crate::view) fn disconnected_devices_heading(
        &self,
        dark: bool,
        extra: Option<&View>,
        cx: &mut Context<Self>,
    ) -> Div {
        let v = &self.state;
        let peer = extra.filter(|p| p.peer.is_some());
        let connect = row("请先连接主设备。").child(
            button("devices-connect", "连接")
                .on_click(cx.listener(|app, _, _, cx| app.navigate(Page::Connection, cx))),
        );
        let saved = [saved_primary(v), saved_extra(v, extra)];
        if peer.is_none() && saved.iter().all(Option::is_none) {
            return connect;
        }
        let map = Map {
            state: v,
            peer,
            layout: Layout::read(v, peer),
            active: None,
            saved,
            edge: None,
            dark,
            edit: false,
            saving: false,
            worker: None,
        };
        div()
            .v_flex()
            .child(map.draw(cx))
            .child(connect)
            .when(peer.is_some(), |el| {
                el.child(hint(dark, "主设备未连接，额外设备的键鼠切换暂不可用。").pb(px(8.)))
            })
    }

    pub(in crate::view) fn devices_heading(
        &self,
        dark: bool,
        target: Target<'_>,
        extra: Option<&View>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let v = &self.state;
        let peer = extra.filter(|p| p.peer.is_some());
        let home = v.alternate_input || v.mode != Mode::Home;
        let layout = Layout::read(v, peer);
        let epoch = v.session;
        let editable = can_arrange(v, peer);
        let edit = editable
            .then(|| window.use_keyed_state(("devices-edit", epoch as usize), cx, |_, _| false));
        let editing = edit.as_ref().is_some_and(|e| *e.read(cx));
        let map = Map {
            state: v,
            peer,
            layout,
            active: receiver(v, peer),
            saved: [None, saved_extra(v, extra)],
            edge: return_edge(v, peer),
            dark,
            edit: editing,
            saving: self.saving,
            worker: self.file_peer.as_ref().map(|p| &p.updates),
        };
        let mut panel = div().v_flex().child(map.draw(cx));
        let mut actions = line().flex_wrap().gap(px(6.)).child(
            div()
                .v_flex()
                .flex_1()
                .min_w(px(110.))
                .child(div().truncate().child(tr(target.status)))
                .child(literal_hint(dark, target.name.to_owned()).truncate()),
        );
        if let Some(toggle) = edit {
            actions = actions.child(
                button(
                    "devices-edit-position",
                    if editing { "完成" } else { "调整方位" },
                )
                .ghost()
                .on_click(move |_, _, cx| {
                    toggle.update(cx, |open, cx| {
                        *open = !*open;
                        cx.notify();
                    });
                }),
            );
        }
        if editing {
            panel = panel.child(actions).child(divider(dark));
            if v.edge_enabled {
                panel = panel
                    .child(hint(dark, "调整布局或手动切换目标会关闭本次触边和互切。").pt(px(8.)));
            }
            return panel
                .child(hint(dark, "拖动设备或点按方位即可保存。").pt(px(8.)))
                .child(self.companion_position(dark, layout, peer, cx).pb(px(10.)));
        }
        if let Some(peer) = peer {
            if editable {
                let (label, action) = if peer.tablet {
                    ("控制平板", Selection::Tablet(TabletControl::Take))
                } else {
                    ("选择额外电脑", Selection::Manual)
                };
                let reason = selection_blocker(v, peer)
                    .or_else(|| (peer.tablet && !peer.tablet_ready).then(|| tablet_hint(peer)));
                let switch = button("devices-extra", label)
                    .disabled(self.saving || reason.is_some())
                    .when_some(reason, |b, hint| b.tooltip(tr(hint)));
                actions = actions.child(self.target_button(switch, layout, action, cx));
            } else if target.extra
                && peer.mode == Mode::Home
                && !peer.tablet_reverse
                && let Some(worker) = map.worker
            {
                let selected = Recipient::Extra(peer.session, worker.clone());
                actions = actions.child(
                    button("devices-extra-take", "立即接管")
                        .disabled(!peer.controls.can_take || self.saving)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.control_extra(&selected, Action::Input(InputAction::Take), cx)
                        })),
                );
            }
        }
        let action = if !home && peer.is_some() {
            "控制主设备"
        } else {
            target.action
        };
        actions = actions.child(
            button("devices-primary", action)
                .disabled(!home && (!v.controls.can_take || self.saving || v.professional.busy))
                .on_click(cx.listener(move |app, _, _, cx| {
                    let command = if home {
                        Action::Home
                    } else {
                        Action::Input(InputAction::Take)
                    };
                    app.submit(Command::Act(epoch, command), cx);
                })),
        );
        panel
            .child(actions)
            .when(editable && peer.is_some() && v.edge_enabled, |el| {
                el.child(hint(dark, "调整布局或手动切换目标会关闭本次触边和互切。").pb(px(8.)))
            })
            .when(!target.help.is_empty(), |el| {
                el.child(literal_hint(dark, target.help).pb(px(8.)))
            })
            .when(
                !v.alternate_input && v.controls.edges.iter().any(Option::is_some),
                |el| el.child(hint(dark, "图中显示整体方位。已指定的屏幕边缘优先。").pb(px(8.))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, Mode, Position, Screen, Side, View, can_arrange, place, receiver};

    fn saved(name: &str) -> twindesk_session::link::Paired {
        twindesk_session::link::Paired {
            id: name.into(),
            name: name.into(),
            binding: [1; 32],
            address: None,
        }
    }

    #[test]
    fn shared_edges_follow_their_axis_and_only_advertise_a_live_pair() {
        use super::{Layout, Map, Split, saved_extra};
        let mut host = View {
            peer: Some("main".into()),
            tablet_paired: Some(saved("tablet")),
            ..Default::default()
        };
        let extra = View {
            peer: Some("tablet".into()),
            tablet: true,
            ..Default::default()
        };
        for (side, split) in [
            (Side::Left, Split::Rows),
            (Side::Right, Split::Rows),
            (Side::Top, Split::Columns),
            (Side::Bottom, Split::Columns),
        ] {
            let p = Arc::make_mut(&mut host.settings);
            p.multi_device = true;
            p.side = side;
            p.companion_side = side;
            for enabled in [false, true] {
                host.edge_enabled = enabled;
                let mut map = Map {
                    state: &host,
                    peer: Some(&extra),
                    layout: Layout::read(&host, Some(&extra)),
                    saved: [None, None],
                    active: None,
                    edge: None,
                    dark: false,
                    edit: false,
                    saving: false,
                    worker: None,
                };
                assert_eq!(map.split(side), Some(split));
                assert_eq!(map.split(super::opposite(side)), None);
                let hint = map.split_hint().unwrap();
                assert!(hint.contains(if split == Split::Rows {
                    "上半段"
                } else {
                    "左半段"
                }));
                assert_eq!(hint.contains("启用触边后"), !enabled);
                map.peer = None;
                map.saved[1] = saved_extra(&host, None);
                assert_eq!(map.split(side), Some(split));
                assert_eq!(map.split_hint(), None);
                map.edit = true;
                assert_eq!(map.split(side), None);
            }

            let p = Arc::make_mut(&mut host.settings);
            let other = super::opposite(side);
            place(Position::Extra, p, other, true);
            assert_eq!((p.side, p.companion_side), (side, other));
            place(Position::Primary, p, other, true);
            assert_eq!((p.side, p.companion_side), (other, side));
        }
    }

    #[test]
    fn offline_screens_use_only_saved_roles_and_never_fill_a_live_slot() {
        use super::{saved_extra, saved_primary};
        let mut host = View {
            paired: Some(saved("main")),
            tablet_paired: Some(saved("tablet")),
            ..Default::default()
        };
        Arc::make_mut(&mut host.settings).multi_device = true;
        assert_eq!(saved_primary(&host).unwrap().name, "main");
        assert_eq!(saved_extra(&host, None).unwrap().name, "tablet");
        host.peer = Some("main".into());
        assert!(saved_primary(&host).is_none());
        // The same extra slot is opening an unrelated desktop connection.
        let mut extra = View::default();
        assert!(saved_extra(&host, Some(&extra)).is_none());
        extra.paired = Some(saved("other"));
        assert_eq!(saved_extra(&host, Some(&extra)).unwrap().name, "other");
        assert!(super::Layout::read(&host, Some(&extra)).extra.is_none());
        extra.peer = Some("other".into());
        assert!(saved_extra(&host, Some(&extra)).is_none());
        extra.peer = None;
        extra.code = Some(("pending".into(), "123456".into()));
        assert!(saved_extra(&host, Some(&extra)).is_none());
        host.tablet_paired = Some(saved("main"));
        assert!(saved_extra(&host, None).is_none());
        host.tablet_paired = Some(saved("tablet"));
        Arc::make_mut(&mut host.settings).multi_device = false;
        assert!(saved_extra(&host, None).is_none());
    }

    #[test]
    fn fast_return_requires_a_live_destination_and_an_armed_opposite_edge() {
        use super::{ReturnEdge, return_edge};
        let mut host = View {
            peer: Some("primary".into()),
            mode: Mode::Driving,
            edge_enabled: true,
            peer_shortcut: true,
            peer_through: true,
            ..Default::default()
        };
        let p = Arc::make_mut(&mut host.settings);
        p.side = Side::Top;
        p.companion_side = Side::Bottom;
        p.mouse = true;
        p.keyboard = true;
        p.drive = true;
        p.crossing_modifier = 0;
        let mut extra = View::default();
        assert_eq!(
            return_edge(&host, Some(&extra)),
            Some(ReturnEdge {
                screen: Screen::Primary,
                side: Side::Bottom,
                through: false
            })
        );
        extra.peer = Some("peer".into());
        assert!(return_edge(&host, Some(&extra)).unwrap().through);
        host.peer_shortcut = false;
        assert!(!return_edge(&host, Some(&extra)).unwrap().through);
        host.peer_shortcut = true;
        extra.tablet = true;
        Arc::make_mut(&mut host.settings).multi_device = true;
        assert!(!return_edge(&host, Some(&extra)).unwrap().through);
        extra.tablet_ready = true;
        assert!(!return_edge(&host, Some(&extra)).unwrap().through);
        host.tablet_active = true;
        assert!(return_edge(&host, Some(&extra)).unwrap().through);
        host.alternate_input = true;
        host.mode = Mode::Home;
        assert!(return_edge(&host, Some(&extra)).is_none());
        extra.alternate_input = true;
        extra.mode = Mode::Driving;
        assert_eq!(
            return_edge(&host, Some(&extra)),
            Some(ReturnEdge {
                screen: Screen::Extra,
                side: Side::Top,
                through: false
            })
        );
        host.controls.edges.push(Some((Side::Left, 0)));
        assert!(return_edge(&host, Some(&extra)).is_none());
        host.controls.edges.clear();
        extra.tablet_reverse = true;
        extra.mode = Mode::Driven;
        assert!(return_edge(&host, Some(&extra)).is_none());
    }

    #[test]
    fn map_only_highlights_an_established_input_destination() {
        let mut host = View::default();
        let mut extra = View {
            peer: Some("tablet".into()),
            tablet: true,
            ..Default::default()
        };
        assert_eq!(receiver(&host, None), Some(Screen::Here));
        host.mode = Mode::Driving;
        assert_eq!(receiver(&host, Some(&extra)), Some(Screen::Primary));
        host.mode = Mode::Driven;
        assert_eq!(receiver(&host, Some(&extra)), Some(Screen::Here));
        host.mode = Mode::Home;
        host.alternate_input = true;
        assert_eq!(receiver(&host, None), None);
        assert_eq!(receiver(&host, Some(&extra)), None);
        extra.alternate_input = true;
        assert_eq!(receiver(&host, Some(&extra)), Some(Screen::Here));
        extra.mode = Mode::Driving;
        assert_eq!(receiver(&host, Some(&extra)), Some(Screen::Extra));
        extra.tablet_reverse = true;
        assert_eq!(receiver(&host, Some(&extra)), None);
        extra.mode = Mode::Driven;
        assert_eq!(receiver(&host, Some(&extra)), Some(Screen::Here));
        host.alternate_input = false;
        assert_eq!(receiver(&host, Some(&extra)), None);
    }

    #[test]
    fn arranging_is_blocked_during_either_half_of_an_input_handoff() {
        let mut host = View {
            port: 1,
            ..Default::default()
        };
        let mut extra = View {
            port: 2,
            ..Default::default()
        };
        assert!(can_arrange(&host, None));
        assert!(can_arrange(&host, Some(&extra)));
        host.alternate_input = true;
        assert!(!can_arrange(&host, Some(&extra)));
        host.alternate_input = false;
        extra.alternate_input = true;
        assert!(!can_arrange(&host, Some(&extra)));
        extra.alternate_input = false;
        extra.mode = Mode::Driven;
        assert!(!can_arrange(&host, Some(&extra)));
        host.professional.busy = true;
        assert!(!can_arrange(&host, None));
    }

    #[test]
    fn move_to_an_occupied_side_only_swaps_an_online_peer() {
        let mut host = View::default();
        let p = Arc::make_mut(&mut host.settings);
        p.side = Side::Right;
        p.companion_side = Side::Left;
        p.along = 45;
        place(Position::Primary, p, Side::Left, false);
        assert_eq!((p.side, p.companion_side), (Side::Left, Side::Left));
        place(Position::Extra, p, Side::Bottom, false);
        assert_eq!(p.companion_side, Side::Left);
        place(Position::Extra, p, Side::Bottom, true);
        place(Position::Primary, p, Side::Bottom, true);
        assert_eq!(
            (p.side, p.companion_side, p.along),
            (Side::Bottom, Side::Left, 45)
        );
    }
}
