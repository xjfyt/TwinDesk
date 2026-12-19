//! Dragging only changes the local layout. The extra worker can be replaced
//! without changing its counter or binding, so also pin its channel.
use super::*;

#[derive(Clone)]
pub(super) struct Drag {
    pub(super) device: Position,
    pub(super) origin: Side,
    pub(super) layout: Layout,
    pub(super) worker: Option<flume::Receiver<()>>,
}

#[derive(Clone, Copy)]
enum Placement {
    Move,
    Share,
}

impl Drag {
    fn accepts(&self, side: Side, layout: Layout, worker: Option<&flume::Receiver<()>>) -> bool {
        self.origin != side
            && layout.connected
            && self.layout == layout
            && (layout.extra.is_some() || matches!(self.device, Position::Primary))
            && (layout.extra.is_none() || same_worker(self.worker.as_ref(), worker))
    }

    fn set_side(&self, side: Side, placement: Placement, p: &mut Preferences) {
        match placement {
            Placement::Move => place(self.device, p, side, self.layout.extra.is_some()),
            Placement::Share if self.layout.extra.is_some() => {
                p.side = side;
                p.companion_side = side;
            }
            Placement::Share => (),
        }
    }

    fn apply(
        &self,
        app: &mut Desktop,
        side: Side,
        placement: Placement,
        cx: &mut Context<Desktop>,
    ) {
        let extra = app.file_peer.as_ref().map(Runtime::snapshot);
        if !self.accepts(
            side,
            Layout::read(&app.state, extra.as_ref()),
            app.file_peer.as_ref().map(|peer| &peer.updates),
        ) || self.device.side(&app.state.settings) != self.origin
        {
            app.message = "布局或连接已改变，请重新操作。".into();
            cx.notify();
            return;
        }
        app.edit_layout(self.layout, |p| self.set_side(side, placement, p), cx);
    }
}

pub(super) struct Ghost(pub(super) &'static str);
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

impl Map<'_> {
    pub(super) fn can_drag(&self) -> bool {
        self.layout.connected && !self.saving && can_arrange(self.state, self.peer)
    }

    pub(super) fn drop_slot(
        &self,
        items: Div,
        side: Side,
        occupied: bool,
        cx: &Context<Desktop>,
    ) -> impl IntoElement + use<> {
        let items = items.id(("devices-side", side as usize));
        if !self.can_drag() {
            return items;
        }
        let layout = self.layout;
        let target = |zone: Div, placement| {
            let worker = self.worker.cloned();
            zone.can_drop(move |item, _, _| {
                item.downcast_ref::<Drag>()
                    .is_some_and(|drag| drag.accepts(side, layout, worker.as_ref()))
            })
            .on_drop(
                cx.listener(move |app, drag: &Drag, _, cx| drag.apply(app, side, placement, cx)),
            )
        };
        // A saved role is not an occupant. Only an online pair can swap or
        // share, and a shared edge has no other source that can drop here.
        if !occupied {
            return items
                .child(target(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(8.))
                        .drag_over::<Drag>(|s, _, _, _| {
                            s.bg(rgb(ACCENT).alpha(0.22))
                                .border_1()
                                .border_color(rgb(ACCENT))
                        }),
                    Placement::Move,
                ))
                .relative();
        }
        if layout.extra.is_none() || self.split(side).is_some() {
            return items;
        }
        // Keep the layout fixed while dragging. Expose both choices when
        // entering this tile and highlight only the half under the pointer.
        let dark = self.dark;
        let choice = |label, placement| {
            target(
                div()
                    .flex_1()
                    .h_flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .rounded(px(6.))
                    .text_color(rgba(0))
                    .group_drag_over::<Drag>("layout-actions", |s| {
                        s.bg(rgb(if dark { 0x353537 } else { 0xe9e9ec }))
                            .text_color(foreground(dark))
                    })
                    .drag_over::<Drag>(|s, _, _, _| s.bg(rgb(ACCENT)).text_color(rgb(0xffffff)))
                    .child(tr(label)),
                placement,
            )
        };
        items.relative().child(
            div()
                .absolute()
                .inset_0()
                .group("layout-actions")
                .v_flex()
                .child(choice("交换方位", Placement::Move))
                .child(choice("同侧分区", Placement::Share)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, Drag, Layout, Placement, Position, Side, View, opposite};

    fn live() -> View {
        View {
            peer: Some("peer".into()),
            port: 1,
            ..View::default()
        }
    }

    #[test]
    fn stale_drag_cannot_target_a_replacement_worker_or_changed_grants() {
        let mut primary = live();
        let mut peer = live();
        let (_, worker) = flume::bounded(1);
        let (_, next) = flume::bounded(1);
        let drag = Drag {
            device: Position::Extra,
            origin: Side::Left,
            layout: Layout::read(&primary, Some(&peer)),
            worker: Some(worker.clone()),
        };
        assert!(drag.accepts(Side::Right, drag.layout, Some(&worker)));
        assert!(!drag.accepts(Side::Left, drag.layout, Some(&worker)));
        assert!(!drag.accepts(Side::Right, drag.layout, Some(&next)));
        let valid = |primary: &View, peer: &View| {
            drag.accepts(
                Side::Right,
                Layout::read(primary, Some(peer)),
                Some(&worker),
            )
        };
        primary.peer_shortcut = true;
        assert!(!valid(&primary, &peer));
        primary.peer_shortcut = false;
        peer.session += 1;
        assert!(!valid(&primary, &peer));
        peer.peer = None;
        assert!(!valid(&primary, &peer));
    }

    #[test]
    fn either_screen_can_share_or_swap_without_losing_offset() {
        let mut primary = live();
        let peer = live();
        for device in [Position::Primary, Position::Extra] {
            for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
                let origin = opposite(side);
                let drag = Drag {
                    device,
                    origin,
                    layout: Layout::read(&primary, Some(&peer)),
                    worker: None,
                };
                let p = Arc::make_mut(&mut primary.settings);
                p.side = origin;
                p.companion_side = side;
                p.along = 37;
                if matches!(device, Position::Extra) {
                    std::mem::swap(&mut p.side, &mut p.companion_side);
                }
                let before = (p.side, p.companion_side);
                drag.set_side(side, Placement::Move, p);
                assert_eq!((p.side, p.companion_side), (before.1, before.0));
                (p.side, p.companion_side) = before;
                drag.set_side(side, Placement::Share, p);
                assert_eq!((p.side, p.companion_side, p.along), (side, side, 37));
                drag.set_side(origin, Placement::Move, p);
                assert_eq!((p.side, p.companion_side), before);
            }
        }
    }
}
