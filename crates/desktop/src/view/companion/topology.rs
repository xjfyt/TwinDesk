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
    dark: bool,
    edit: bool,
    saving: bool,
    worker: Option<&'a flume::Receiver<()>>,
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
            .h(px(52.))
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
    }

    fn slot(&self, side: Side, cx: &Context<Desktop>) -> Div {
        let mut items = div().v_flex().w_full().gap(px(4.));
        let mut occupied = false;
        for (device, screen, role, name) in [
            (
                Position::Primary,
                Screen::Primary,
                "主设备",
                self.state.peer.as_deref(),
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
            ),
        ] {
            let Some(name) = name.filter(|_| device.side(&self.state.settings) == side) else {
                continue;
            };
            occupied = true;
            let tile = self
                .tile(screen, role, name)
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
        let show =
            |side| self.edit || p.side == side || self.peer.is_some() && p.companion_side == side;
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
    }
}

impl Desktop {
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
