//! Independently paired file session with per-session input grants.
use super::*;
use crate::delivery::Recipient;
use gpui_kit::component::input::Input;
use twindesk_runtime::{Bluetooth, Runtime, View};

mod directions;
mod limits;
mod pc;
mod restore;
use restore::Restore;
pub(super) mod targets;
mod topology;
use targets::{Position, same_worker, selection_blocker, side_label};
pub(super) use topology::split_hint;

fn tablet_hint(peer: &View) -> &'static str {
    match peer.tablet_reason.as_str() {
        "ready" if !peer.tablet_keyboard_reported => "平板鼠标已就绪，键盘权限未声明。",
        "ready" if peer.tablet_keyboard => "平板已允许鼠标和键盘。",
        "ready" => "平板已允许鼠标。要打字，请在平板的「键盘」页打开共享。",
        "paused" => "请在平板的「光标」页打开共享，允许这台电脑使用鼠标和键盘。",
        "adb" => "请在平板「光标」页选择「受限」或「自动」，并为 TwinDesk 启用无障碍服务。",
        "display" => "正在等待平板屏幕信息，请解锁平板并打开 TwinDesk。",
        "accessibility" => "请在 Android 系统无障碍设置中开启 TwinDesk，再打开平板的「光标」共享。",
        _ => "正在等待平板报告控制权限…",
    }
}

fn saved_tablet_matches(primary: &View, peer: &View) -> bool {
    let Some(key) = primary.settings.tablet_edge else {
        return false;
    };
    primary.tablet_active
        && peer.tablet
        && peer.peer.is_some()
        && primary.tablet_edge_binding() == Some(key)
        && peer.paired.as_ref().is_some_and(|p| p.binding == key[1])
}

fn extra_title(peer: &View) -> &'static str {
    if peer.tablet_usb {
        "USB 平板协作"
    } else if peer.tablet {
        "平板协作"
    } else {
        "额外电脑"
    }
}

// The tablet owns the input slot, even before pairing. Its presence alone
// is enough to move the PC invitation to the file-only slot.
pub(super) fn pc_slot<'a>(
    extra: Option<&'a View>,
    secondary: Option<&'a View>,
) -> (bool, Option<&'a View>) {
    if secondary.is_some() || extra.is_some_and(|peer| peer.tablet) {
        (true, secondary)
    } else {
        (false, extra)
    }
}

fn show_invite(peer: &View) -> bool {
    peer.tablet
        && !peer.tablet_usb
        && peer.port != 0
        && peer.peer.is_none()
        && peer.code.is_none()
        && peer.connection != "等待对方确认…"
}

fn opposite(side: Side) -> Side {
    match side {
        Side::Top => Side::Bottom,
        Side::Bottom => Side::Top,
        Side::Left => Side::Right,
        Side::Right => Side::Left,
    }
}

// Explain only the first unmet condition. Manual selection does not require
// the extra desktop edge or permission to drive the primary peer.
fn switch_blocker(state: &View) -> Option<&'static str> {
    if state.peer.is_none() {
        Some("请先连接主设备。")
    } else if state.mode != Mode::Home {
        Some("请先返回本机再切换目标。")
    } else if state.professional.busy {
        Some("请等待服务操作完成。")
    } else if state.controls.emergency {
        Some("紧急停止会中断控制。要恢复，请关闭鼠标和键盘共享后再开启。")
    } else if !state.settings.mouse || !state.settings.drive {
        Some("在「鼠标」中开启共享鼠标和使用本机控制对方。")
    } else if state.controls.locked {
        Some("请先在「鼠标」中解除锁定。")
    } else if state.controls.direct.exclusive() {
        Some("请先停止手柄直通。")
    } else {
        None
    }
}

fn can_arrange(v: &View, peer: Option<&View>) -> bool {
    v.mode == Mode::Home
        && !v.alternate_input
        && !v.professional.busy
        && v.port != 0
        && peer.is_none_or(|p| p.port != 0 && p.mode == Mode::Home && !p.alternate_input)
}

fn edge_blocker(state: &View) -> Option<&'static str> {
    if state.via_service {
        Some("额外触边需要普通桌面助手。")
    } else if state.controls.bluetooth != Bluetooth::Off {
        Some("请先关闭蓝牙键鼠。")
    } else if state.controls.edges.iter().any(Option::is_some) {
        Some("请先清除逐屏映射。")
    } else if !state.controls.can_take {
        Some("请确认主设备已允许控制，且双方的键鼠助手已就绪。")
    } else if !state.controls.extra_available {
        Some("请检查屏幕连接和助手状态，并停止手柄控制。")
    } else {
        None
    }
}

const THROUGH_HELP: &str = "松开按键，朝本机快速推过远端屏幕边缘的中间三分之一，直达另一台电脑。慢推或从边缘其他位置返回本机。";

fn through_blocker(state: &View) -> Option<&'static str> {
    if state.settings.crossing_modifier != 0 {
        Some("请在「触边切换」中将「按住键跨屏」设为「无」。")
    } else if !state.edge_enabled || !state.peer_shortcut || !state.settings.keyboard {
        Some("请先启用互切，再按需开启快速穿屏。")
    } else {
        None
    }
}

// A drag can outlive a connection. A stale click to turn off one permission
// must not re-arm a weaker permission after the user has revoked everything.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Layout {
    session: u64,
    connected: bool,
    revision: u64,
    extra: Option<(u64, Option<[u8; 32]>)>,
    grants: (bool, bool, bool),
}

impl Layout {
    pub(super) fn read(primary: &View, extra: Option<&View>) -> Self {
        Self {
            session: primary.session,
            connected: primary.peer.is_some(),
            revision: primary.save_revision,
            extra: extra.filter(|view| view.peer.is_some()).map(|view| {
                (
                    view.session,
                    view.paired.as_ref().map(|paired| paired.binding),
                )
            }),
            grants: (
                primary.edge_enabled,
                primary.peer_shortcut,
                primary.peer_through,
            ),
        }
    }
}

#[derive(Clone, Copy)]
enum Selection {
    Manual,
    Tablet(twindesk_runtime::TabletControl),
    Edge,
    Shortcut,
    Through,
}

impl Desktop {
    fn layout_current(&mut self, expected: Layout, cx: &mut Context<Self>) -> bool {
        let primary = self.runtime.snapshot();
        let extra = self.file_peer.as_ref().map(Runtime::snapshot);
        let current = !self.saving
            && primary.mode == Mode::Home
            && !primary.alternate_input
            && !primary.professional.busy
            && primary.port != 0
            && extra
                .as_ref()
                .is_none_or(|v| !v.alternate_input && v.mode == Mode::Home)
            && expected == Layout::read(&primary, extra.as_ref())
            && expected == Layout::read(&self.state, extra.as_ref());
        if !current {
            self.message = "布局或连接已改变，请重新操作。".into();
            cx.notify();
        }
        current
    }

    pub(super) fn edit_layout(
        &mut self,
        layout: Layout,
        change: impl FnOnce(&mut Preferences),
        cx: &mut Context<Self>,
    ) {
        if self.layout_current(layout, cx) {
            self.save(change, cx);
        }
    }

    fn select_companion(&mut self, layout: Layout, action: Selection, cx: &mut Context<Self>) {
        if !self.layout_current(layout, cx) {
            return;
        }
        let (Some(slot), Some((epoch, _))) = (&self.file_peer, layout.extra) else {
            return;
        };
        let target = (slot, epoch, self.state.settings.companion_side);
        let result = match action {
            Selection::Tablet(direction) => {
                self.runtime
                    .control_tablet(layout.session, target, direction)
            }
            Selection::Manual => self
                .runtime
                .select_input_target(layout.session, Some(target)),
            Selection::Edge => self.runtime.arm_input_edge(layout.session, Some(target)),
            Selection::Shortcut => self.runtime.arm_peer_shortcut(layout.session, target),
            Selection::Through => self.runtime.arm_peer_through(layout.session, target),
        };
        self.message = result.err().map(|e| e.to_string()).unwrap_or_default();
        cx.notify();
    }

    // Closing and reopening this slot can reuse the same session counter
    // and pairing. A click queued for the old worker must never arm its replacement.
    fn target_button(
        &self,
        button: Button,
        layout: Layout,
        action: Selection,
        cx: &Context<Self>,
    ) -> Button {
        let updates = self.file_peer.as_ref().map(|peer| peer.updates.clone());
        let revision = self.pc_revision;
        button.on_click(cx.listener(move |app, _, _, cx| {
            if revision != app.pc_revision
                || !same_worker(updates.as_ref(), app.file_peer.as_ref().map(|r| &r.updates))
            {
                app.message = "布局或连接已改变，请重新操作。".into();
                cx.notify();
                return;
            }
            app.select_companion(layout, action, cx);
        }))
    }

    fn companion_position(
        &self,
        dark: bool,
        layout: Layout,
        peer: Option<&View>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = &self.state.settings;
        let paired = peer.is_some();
        let positions = |device: Position, cx: &mut Context<Self>| {
            let mut directions = segments(dark);
            let selected = device.side(p);
            for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
                directions = directions.child(
                    segment(
                        (device.id(), side as usize),
                        side_label(side),
                        selected == side,
                        dark,
                    )
                    .disabled(self.saving || selected == side)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.edit_layout(layout, |p| topology::place(device, p, side, paired), cx)
                    })),
                );
            }
            directions
        };
        let primary = row("主设备方位")
            .flex_wrap()
            .child(positions(Position::Primary, cx));
        let Some(peer) = peer else { return primary };
        let same = p.side == p.companion_side;
        let actions = row(if same {
            "两台设备方位相同"
        } else {
            "两台设备的相对位置"
        })
        .flex_wrap()
        .when(!same, |row| {
            row.child(
                button("layout-swap", "交换方位")
                    .disabled(self.saving)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.edit_layout(
                            layout,
                            |p| std::mem::swap(&mut p.side, &mut p.companion_side),
                            cx,
                        )
                    })),
            )
        })
        .when(!same, |row| {
            row.child(
                button("layout-share-edge", "同侧分区")
                    .disabled(self.saving)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.edit_layout(layout, |p| p.companion_side = p.side, cx)
                    })),
            )
        })
        .when(opposite(p.side) != p.companion_side, |row| {
            row.child(
                button("layout-separate", "移到对面")
                    .disabled(self.saving)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.edit_layout(layout, |p| p.companion_side = opposite(p.side), cx)
                    })),
            )
        });
        div()
            .v_flex()
            .child(primary)
            .child(
                row(if peer.tablet {
                    "平板方位"
                } else {
                    "第三台方位"
                })
                .flex_wrap()
                .child(positions(Position::Extra, cx)),
            )
            .child(actions)
            .child(hint(
                dark,
                if same {
                    "两台设备共用一条边。快速穿屏会将指针移到目标屏幕中央。"
                } else if p.companion_side != opposite(p.side) {
                    "两台设备位于相邻方向。快速穿屏会将指针移到目标屏幕中央。"
                } else {
                    "方位以本机为中心。选择另一台设备所在的方位会交换位置。"
                },
            ))
    }

    fn companion_edges(
        &self,
        dark: bool,
        layout: Layout,
        can_switch: bool,
        peer: &View,
        cx: &mut Context<Self>,
    ) -> Div {
        let tablet = peer.tablet;
        let keyboard = !tablet || peer.tablet_keyboard;
        let state = &self.state;
        let reason = edge_blocker(state);
        let through_help = if tablet {
            "松开按键，快速推过返回边的中间三分之一，可在主设备和平板间互切。慢推或从其他位置退出可返回本机。"
        } else {
            THROUGH_HELP
        };
        let available = can_switch && reason.is_none();
        let mut body = div().v_flex().w_full();
        let permission = |label, on| {
            line()
                .gap(px(8.))
                .child(dot(if on { good(dark) } else { muted(dark) }, 7.))
                .child(div().flex_1().min_w_0().child(tr(label)))
        };
        let select = |id: &'static str, label: &'static str, action: Selection, enabled: bool| {
            self.target_button(button(id, label).disabled(!enabled), layout, action, cx)
        };
        let off = !state.edge_enabled;
        let key = state.tablet_edge_binding().filter(|key| {
            tablet
                && layout
                    .extra
                    .is_some_and(|(_, binding)| binding == Some(key[1]))
        });
        let remembered = key.is_some() && state.settings.tablet_edge == key;
        let edge_button = if off {
            select("alternate-edge", "启用触边", Selection::Edge, available)
        } else {
            // Revocation never depends on display topology, input mode or companion availability.
            button("alternate-revoke", "撤销触边和互切").on_click(cx.listener(
                move |app, _, _, cx| {
                    if remembered && app.state.settings.tablet_edge == key {
                        app.save(|p| p.tablet_edge = None, cx);
                    }
                    app.message = app
                        .runtime
                        .arm_input_edge(layout.session, None)
                        .err()
                        .map(|e| e.to_string())
                        .unwrap_or_default();
                    cx.notify();
                },
            ))
        };
        let label = match (tablet, off, state.settings.companion_side) {
            (false, true, _) => "本次连接尚未启用额外触边",
            (false, false, _) => "已允许触边进入额外电脑",
            (true, true, _) => "本次连接尚未启用平板触边",
            (_, _, Side::Left) => "触边已开启 · 从本机左侧进入平板",
            (_, _, Side::Right) => "触边已开启 · 从本机右侧进入平板",
            (_, _, Side::Top) => "触边已开启 · 从本机上方进入平板",
            (_, _, Side::Bottom) => "触边已开启 · 从本机下方进入平板",
        };
        body = body.child(permission(label, !off).child(edge_button));
        if key.is_some() && (!off || remembered) {
            let title = if remembered {
                "取消记住"
            } else {
                "记住触边"
            };
            body = body.child(
                line()
                    .child(details(
                        dark,
                        "记住这台平板的触边选择",
                        if remembered {
                            "重连后自动恢复触边。不会授权平板反控本机。"
                        } else {
                            "下次连接同一主设备和平板时自动启用，不记住互切或反控。"
                        },
                    ))
                    .child(
                        button("remember-tablet-edge", title)
                            .disabled(
                                self.saving || state.alternate_input || state.mode != Mode::Home,
                            )
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if app.layout_current(layout, cx)
                                    && app.state.tablet_edge_binding() == key
                                {
                                    app.save(
                                        |prefs| {
                                            prefs.tablet_edge = if remembered { None } else { key }
                                        },
                                        cx,
                                    );
                                }
                            })),
                    ),
            );
        }

        if state.alternate_input || state.mode != Mode::Home {
            if state.peer_through {
                body = body.child(hint(dark, through_help));
            }
            return body;
        }
        if (off || reason.is_some()) && switch_blocker(state).is_none() {
            body = body.child(hint(
                dark,
                reason.unwrap_or(if tablet {
                    "点「控制平板」可立即使用。想通过屏幕边缘来回移动，请点「启用触边」。"
                } else {
                    "从指定侧的屏幕外缘进入额外设备。屏幕接缝不会触发切换。"
                }),
            ));
        }
        let shortcut = state.peer_shortcut;
        let shortcut_help = if !state.settings.keyboard {
            "要使用互切和快速穿屏，请先开启键盘共享。"
        } else if !keyboard {
            "要使用互切和快速穿屏，请先在平板上允许键盘输入。"
        } else if off {
            "请先启用触边，再按需开启互切和快速穿屏。"
        } else {
            "按 Ctrl+Shift+F12 或 Ctrl+Shift+鼠标中键，全部松开后切换。拖放或按住其他键时不可用。"
        };
        let shortcut_button = if shortcut {
            select(
                "alternate-shortcut-off",
                "关闭互切",
                Selection::Edge,
                can_switch,
            )
        } else {
            select(
                "alternate-shortcut-on",
                "启用互切",
                Selection::Shortcut,
                !off && available && state.settings.keyboard && keyboard,
            )
        };
        body = body
            .child(permission("互切两台远端", shortcut).child(shortcut_button))
            .child(hint(dark, shortcut_help));

        let through = state.peer_through;
        let blocker = through_blocker(state);
        let through_button = if through {
            select(
                "alternate-through-off",
                "关闭快速穿屏",
                Selection::Shortcut,
                can_switch,
            )
        } else {
            select(
                "alternate-through-on",
                "开启快速穿屏",
                Selection::Through,
                available && blocker.is_none() && keyboard,
            )
        };
        body = body.child(permission("鼠标快速穿屏", through).child(through_button));
        if !through && let Some(reason) = blocker {
            if !off {
                body = body.child(hint(dark, reason));
            }
        } else {
            body = body.child(hint(dark, through_help)).child(hint(
                dark,
                "关闭快速穿屏会保留快捷键互切。关闭互切也会关闭快速穿屏。",
            ));
        }
        body
    }

    fn control_extra(&mut self, recipient: &Recipient, action: Action, cx: &mut Context<Self>) {
        if let Some(peer) = recipient.worker(self)
            && let Some(epoch) = recipient.file_session(&peer.updates, self.pc_revision)
        {
            self.file_command(
                matches!(recipient, Recipient::SecondaryPc(..)),
                Command::Act(epoch, action),
                cx,
            );
        } else {
            self.message = "连接已改变，请重新操作".into();
            cx.notify();
        }
    }

    fn file_command(&mut self, secondary: bool, command: Command, cx: &mut Context<Self>) {
        let primary = self.runtime.snapshot();
        if primary.mode != Mode::Home || primary.port == 0 || primary.professional.busy {
            return;
        }
        if !primary.settings.send_files
            && matches!(
                command,
                Command::Act(_, Action::Send(_) | Action::PauseFiles(false))
            )
        {
            return;
        }
        if let Some(runtime) = self.extra_slot(secondary) {
            self.message = runtime
                .submit(command)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            cx.notify();
        }
    }

    fn start_companion(&mut self, secondary: bool, cx: &mut Context<Self>) -> bool {
        let main = self.runtime.snapshot();
        if self.saving
            || self.pc_closing
            || self.secondary_pc.is_some()
            || !can_arrange(&main, None)
            || !main.settings.multi_device
            || secondary != self.file_peer.is_some()
            || self
                .file_peer
                .as_ref()
                .is_some_and(|w| !w.snapshot().tablet)
        {
            return false;
        }
        let mut pc = Runtime::start_file_peer();
        if secondary && !pc.set_pc_file_only(true) {
            return false;
        }
        self.watch_slot(pc, secondary, cx);
        true
    }

    pub(super) fn invite_tablet(
        &mut self,
        id: String,
        addr: std::net::SocketAddrV4,
        cx: &mut Context<Self>,
    ) {
        if self.file_peer.is_some() || self.saving {
            return;
        }
        match self.runtime.start_tablet(id, addr) {
            Ok(peer) => {
                self.message.clear();
                self.watch_extra(peer, cx);
            }
            Err(err) => {
                self.message = err.to_string();
                cx.notify();
            }
        }
    }

    pub(super) fn watch_extra(&mut self, peer: Runtime, cx: &mut Context<Self>) {
        self.watch_slot(peer, false, cx);
    }
    fn watch_slot(&mut self, peer: Runtime, secondary: bool, cx: &mut Context<Self>) {
        let updates = peer.updates.clone();
        // Only a fresh, locally invited session can consume the saved choice.
        // Never re-arm on an ordinary state update after a local revocation.
        let mut restore = Restore::new(&self.state);
        let mut badge = (false, 0);
        if secondary {
            self.secondary_pc = Some(peer);
        } else {
            self.file_peer = Some(peer);
        }
        cx.spawn(async move |this, cx| {
            while updates.recv_async().await.is_ok() {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let _ = updates.try_recv();
                if this
                    .update(cx, |app, cx| {
                        if restore.is_some()
                            && let Some(slot) = &app.file_peer
                            && updates.same_channel(&slot.updates)
                        {
                            let peer = slot.snapshot();
                            let main = app.runtime.snapshot();
                            let saving =
                                app.saving || app.state.save_revision != main.save_revision;
                            if Restore::poll(&mut restore, &main, &peer, Instant::now(), saving) {
                                app.select_companion(
                                    Layout::read(&main, Some(&peer)),
                                    Selection::Edge,
                                    cx,
                                );
                            }
                        }
                        let current = app
                            .file_peer
                            .as_ref()
                            .filter(|w| updates.same_channel(&w.updates))
                            .map(|w| w.tablet_chat_badge())
                            .unwrap_or_default();
                        let changed = std::mem::replace(&mut badge, current) != current;
                        if changed
                            || app.state.alternate_input
                            || matches!(
                                app.page,
                                Page::Overview
                                    | Page::Connection
                                    | Page::Devices
                                    | Page::Files
                                    | Page::Mouse
                                    | Page::Chat
                                    | Page::Media
                            )
                        {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }

            // The tablet listener is single-use. Reopen the device list after
            // expiry or disconnect, without closing a newer slot on a late event.
            let _ = this.update(cx, |app, cx| {
                let Some(slot) = &app.file_peer else { return };
                if !updates.same_channel(&slot.updates) {
                    return;
                }
                let peer = slot.snapshot();
                if peer.tablet {
                    if !peer.warning.is_empty() {
                        app.message = peer.warning;
                    } else if peer.connection != "已断开连接" {
                        app.message = format!(
                            "{} · {}",
                            tr(extra_title(&peer)),
                            i18n::status(&peer.connection)
                        );
                    }
                    app.close_slot(false, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn companion_controls(
        &self,
        dark: bool,
        peer: &View,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut body = div().v_flex().pb(px(8.));
        let layout = Layout::read(&self.state, Some(peer));
        let idle = !self.state.alternate_input && peer.mode == Mode::Home && !peer.alternate_input;
        let can_edit = can_arrange(&self.state, Some(peer));
        let blocker = selection_blocker(&self.state, peer);
        let can_switch =
            can_edit && !self.saving && blocker.is_none() && (!peer.tablet || peer.tablet_ready);

        if peer.tablet {
            use twindesk_runtime::TabletControl;
            let reason = if !self.state.settings.mouse || !self.state.settings.driven {
                Some("请先在「鼠标」中开启共享鼠标和允许对方控制本机。")
            } else if self.state.controls.locked
                || self.state.controls.direct.exclusive()
                || self.state.controls.emergency
                || self.state.via_service
            {
                Some("请解除键鼠锁定、停止手柄直通并使用普通桌面助手。")
            } else {
                None
            };
            if idle {
                body = body.child(line()
                    .child(details(dark, "电脑控制平板", blocker.unwrap_or_else(|| tablet_hint(peer))))
                    .child(self.target_button(primary("tablet-take", "控制平板")
                        .disabled(!can_switch), layout, Selection::Tablet(TabletControl::Take), cx)))
                    .child(divider(dark))
                    .child(line()
                        .child(details(dark, "平板控制本机", reason.unwrap_or("允许后请在 30 秒内打开平板的「遥控 → 触控板与键盘」。退出遥控页即收回授权。")))
                        .child(self.target_button(button("tablet-reverse", "允许本次控制")
                            .disabled(!can_edit || self.saving || reason.is_some()), layout, Selection::Tablet(TabletControl::AllowRemote), cx)))
                    .child(divider(dark));
            } else if peer.tablet_reverse {
                let status = if peer.mode == Mode::Driven {
                    "平板正在控制本机"
                } else {
                    "等待平板打开「遥控 → 触控板与键盘」…"
                };
                return body.child(row(status).child(
                    button("revoke-tablet", "收回控制").on_click(cx.listener(
                        move |app, _, _, cx| {
                            app.submit(Command::Act(layout.session, Action::Home), cx);
                        },
                    )),
                ));
            }
        }
        if can_edit && (self.page != Page::Devices || self.state.peer.is_none()) {
            body = body.child(self.companion_position(dark, layout, Some(peer), cx));
            if self.state.edge_enabled {
                body = body.child(hint(dark, "调整布局或手动切换目标会关闭本次触边和互切。"));
            }
        }
        if !cfg!(target_os = "linux") && (can_edit || self.state.edge_enabled) {
            body = body.child(self.companion_edges(dark, layout, can_switch, peer, cx));
        }
        if idle && peer.tablet {
            return body;
        }
        if idle {
            body = body.child(
                line()
                    .child(details(
                        dark,
                        "仅允许从本机控制额外电脑",
                        blocker.unwrap_or("切换目标后，再点按「立即接管」或从对应边缘进入。"),
                    ))
                    .child(self.target_button(
                        button("alternate-input", "切换键鼠目标").disabled(!can_switch),
                        layout,
                        Selection::Manual,
                        cx,
                    )),
            );
        } else if self.state.alternate_input && peer.alternate_input {
            if self.state.peer_shortcut {
                body = body.child(hint(
                    dark,
                    "按下并松开 Ctrl+Shift+F12 或 Ctrl+Shift+鼠标中键可直接控制主设备。",
                ));
            }
            let target = self
                .file_peer
                .as_ref()
                .map(|r| Recipient::Extra(peer.session, r.updates.clone(), self.pc_revision));
            body = body.child(
                row(if peer.tablet && peer.mode == Mode::Driving {
                    "正在控制平板"
                } else if peer.tablet {
                    "已选择平板，键鼠在本机"
                } else if peer.mode == Mode::Driving {
                    "正在控制第三台电脑"
                } else {
                    "第三台电脑已选中，键鼠在本机"
                })
                .child(
                    button("alternate-take", "立即接管")
                        .disabled(!peer.controls.can_take || peer.mode != Mode::Home)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if let Some(target) = &target {
                                app.control_extra(
                                    target,
                                    Action::Input(twindesk_runtime::InputAction::Take),
                                    cx,
                                )
                            }
                        })),
                ),
            );
            if !peer.input.is_empty() {
                body = body.child(hint(dark, peer.input.clone()));
            }
        } else {
            body = body.child(hint(dark, "正在交接键鼠…"));
        }
        body
    }

    pub(super) fn companion(
        &self,
        dark: bool,
        secondary: bool,
        peer: Option<&View>,
        cx: &mut Context<Self>,
    ) -> Div {
        let disabled =
            self.state.mode != Mode::Home || self.state.port == 0 || self.state.professional.busy;
        let mut body = card(dark);
        let Some((runtime, peer)) = self.extra_slot(secondary).zip(peer) else {
            body = body.child(
                line()
                    .py(px(12.))
                    .child(
                        details(
                            dark,
                            "额外电脑",
                            if secondary {
                                "平板使用键鼠位置，仍可添加一台电脑发送文件。"
                            } else {
                                "可切换键鼠目标、发送暂存文件。剪贴板仍与主设备同步。"
                            },
                        )
                        .gap(px(4.)),
                    )
                    .child(
                        button("start-file-peer", "手动添加电脑")
                            .disabled(
                                disabled
                                    || self.saving
                                    || self.pc_closing
                                    || self.state.alternate_input,
                            )
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.start_companion(secondary, cx);
                            })),
                    ),
            );
            for (i, device) in self
                .state
                .nearby
                .iter()
                .filter(|d| {
                    !d.platform.mobile() && self.state.paired.as_ref().is_none_or(|p| p.id != d.id)
                })
                .take(8)
                .enumerate()
            {
                let Some(&addr) = device.addresses.iter().next() else {
                    continue;
                };
                let id = device.id.clone();
                body = body.child(divider(dark)).child(
                    line()
                        .child(literal_details(dark, device.name.clone(), addr.to_string()))
                        .child(
                            button(("extra-connect", i), "添加电脑")
                                .disabled(
                                    disabled
                                        || self.saving
                                        || self.pc_closing
                                        || self.state.alternate_input,
                                )
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    let current = app.runtime.snapshot();
                                    if app.extra_slot(secondary).is_none()
                                        && current.settings.multi_device
                                        && current.paired.as_ref().is_none_or(|p| p.id != id)
                                        && current.nearby.iter().any(|d| {
                                            d.id == id
                                                && !d.platform.mobile()
                                                && d.addresses.contains(&addr)
                                        })
                                        && app.start_companion(secondary, cx)
                                    {
                                        app.file_command(secondary, Command::Connect(addr), cx);
                                    }
                                })),
                        ),
                );
            }
            return body;
        };
        let epoch = peer.session;
        let title = if secondary {
            "额外电脑 · 仅发送文件"
        } else {
            extra_title(peer)
        };
        let connected = peer.peer.is_some();
        let slot = pc::Slot::new(self, secondary, runtime, peer);
        let key = |s: &'static str| (s, usize::from(secondary));
        body = body.child(
            line()
                .py(px(12.))
                .child(dot(if connected { good(dark) } else { muted(dark) }, 7.))
                .child(literal_details(dark, tr(title), i18n::status(&peer.connection)).gap(px(3.)))
                .when(!peer.tablet || (!connected && peer.code.is_none()), |el| {
                    el.child(
                        slot.on(
                            button(
                                key("stop-file-peer"),
                                if peer.tablet_usb {
                                    "取消"
                                } else if peer.tablet {
                                    "取消邀请"
                                } else {
                                    "关闭连接"
                                },
                            )
                            .disabled(disabled),
                            cx,
                            move |app, _, cx| {
                                if app.runtime.snapshot().mode == Mode::Home {
                                    app.close_slot(secondary, cx);
                                }
                            },
                        ),
                    )
                }),
        );
        let awaiting_invite = show_invite(peer);
        if !peer.tablet || peer.code.is_some() || connected || awaiting_invite {
            body = body.child(divider(dark));
        }
        let disabled = disabled || peer.port == 0;
        if let Some((name, code)) = peer.code.clone() {
            body = body.child(
                line()
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(code.clone())
                    .child(slot.on(
                        button(key("peer-confirm"), "配对码一致").disabled(disabled),
                        cx,
                        move |app, p, cx| {
                            if p.code.as_ref().is_some_and(|v| v.1 == code) {
                                app.file_command(secondary, Command::Confirm(code.clone()), cx)
                            }
                        },
                    ))
                    .child(slot.on(
                        button(key("peer-cancel"), "取消").disabled(disabled),
                        cx,
                        move |app, _, cx| app.file_command(secondary, Command::Cancel, cx),
                    )),
            );
        } else if let Some(name) = &peer.peer {
            let paused = peer.paused;
            let to = if secondary {
                Recipient::SecondaryPc(epoch, runtime.updates.clone(), self.pc_revision)
            } else {
                Recipient::Extra(epoch, runtime.updates.clone(), self.pc_revision)
            };
            let send_to = to.clone();
            // Keep the peer name in sight before any transfer or input grant.
            body = body.child(
                line()
                    .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                    .child(
                        button(key("peer-send"), "发送暂存架")
                            .disabled(
                                disabled
                                    || peer.sending
                                    || self.shelf.is_empty()
                                    || !self.state.settings.send_files
                                    || !peer.settings.send_files,
                            )
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.send_to(&send_to, app.shelf.clone(), cx)
                            })),
                    )
                    .child(slot.on(
                        button(key("peer-disconnect"), "断开").disabled(disabled),
                        cx,
                        move |app, _, cx| app.file_command(secondary, Command::Disconnect, cx),
                    )),
            );
            if let Some((progress, _)) = &peer.progress[0] {
                body = body.child(literal_hint(
                    dark,
                    sharing::progress_text(progress, false, paused),
                ));
            }
            if peer.sending {
                let pause_to = to.clone();
                body = body.child(
                    line()
                        .justify_end()
                        .child(
                            button(key("peer-pause"), if paused { "继续" } else { "暂停" })
                                .disabled(disabled)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.control_extra(&pause_to, Action::PauseFiles(!paused), cx)
                                })),
                        )
                        .child(
                            button(key("peer-stop"), "取消传输")
                                .disabled(disabled)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.control_extra(&to, Action::CancelFiles, cx)
                                })),
                        ),
                );
            }
            if peer.tablet {
                if !peer.clipboard.is_empty() {
                    body = body.child(literal_hint(dark, i18n::status(&peer.clipboard)).pb(px(8.)));
                }
                if let Some((progress, _)) = &peer.progress[1] {
                    let cancel_to =
                        Recipient::Extra(epoch, runtime.updates.clone(), self.pc_revision);
                    body = body.child(
                        line()
                            .child(
                                literal_hint(dark, sharing::progress_text(progress, true, false))
                                    .flex_1()
                                    .min_w_0(),
                            )
                            .child(
                                button("cancel-tablet-receive", "取消传输")
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        app.control_extra(&cancel_to, Action::CancelFiles, cx);
                                    })),
                            ),
                    );
                }
            }
            if !peer.files.is_empty() {
                body = body.child(literal_hint(dark, i18n::status(&peer.files)).pb(px(8.)));
            }
            if !peer.tablet {
                body = body
                    .child(divider(dark))
                    .child(slot.role_row(self, peer, dark, cx));
            }
            if !secondary {
                body = body
                    .child(divider(dark))
                    .child(self.companion_controls(dark, peer, cx));
            }
        } else if peer.tablet {
            if awaiting_invite {
                body = body.child(
                    line()
                        .child(
                            hint(dark, "在平板上打开 TwinDesk，首次配对请核对「· Tablet」邀请和配对码。若已连接另一台电脑，请先释放键鼠，等文件传完，再到平板「连接」页选择本机。")
                                .flex_1().min_w_0(),
                        )
                        .child(
                            slot.on(button("tablet-resend", "重新邀请")
                                .disabled(disabled || !peer.tablet_can_resend),cx, |app, _, cx| {
                                    app.file_command(false, Command::ResendTablet, cx)
                                }),
                        ),
                );
            }
        } else {
            body = body.child(
                line()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.file_address).small().cleanable(true)),
                    )
                    .child(slot.on(
                        button("peer-connect", "连接").disabled(disabled),
                        cx,
                        move |app, _, cx| {
                            if let Some(addr) =
                                Self::parse_address(&app.file_address.read(cx).value())
                            {
                                app.file_command(secondary, Command::Connect(addr), cx);
                            } else {
                                app.message = "请输入有效的 IPv4 地址，例如 192.168.1.8".into();
                                cx.notify();
                            }
                        },
                    )),
            );
            if let Some(saved) = &peer.paired {
                body = body.child(
                    line()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(saved.name.clone()),
                        )
                        .when_some(saved.address, |el, addr| {
                            el.child(slot.on(
                                button("peer-redial", "重新连接").disabled(disabled),
                                cx,
                                move |app, _, cx| {
                                    app.file_command(secondary, Command::Connect(addr), cx)
                                },
                            ))
                        })
                        .child(slot.on(
                            button("peer-forget", "忘记设备").disabled(disabled),
                            cx,
                            move |app, _, cx| app.file_command(secondary, Command::Forget, cx),
                        )),
                );
            }
        }
        if !peer.warning.is_empty() {
            body = body.child(note(peer.warning.clone(), true).mb(px(10.)));
        }
        body
    }
}

#[cfg(test)]
mod layout_tests {
    use super::{Layout, Side, View, edge_blocker, opposite, switch_blocker, through_blocker};

    #[test]
    fn pc_card_uses_the_selected_slots_view_even_while_pairing() {
        let pc = View {
            session: 7,
            ..Default::default()
        };
        let tablet = View {
            session: 9,
            tablet: true,
            ..Default::default()
        };
        let select = |extra, secondary| {
            let (parked, peer) = super::pc_slot(extra, secondary);
            (parked, peer.map(|v| v.session))
        };
        assert_eq!(select(None, None), (false, None));
        assert_eq!(select(Some(&pc), None), (false, Some(7)));
        assert_eq!(select(Some(&tablet), None), (true, None));
        assert_eq!(select(Some(&tablet), Some(&pc)), (true, Some(7)));
        assert_eq!(select(None, Some(&pc)), (true, Some(7)));
    }

    #[test]
    fn remembered_tablet_edge_requires_both_current_pair_generations() {
        let paired = |binding| twindesk_session::link::Paired {
            binding: [binding; 32],
            id: "device".into(),
            name: "device".into(),
            address: None,
        };
        let mut primary = View {
            paired: Some(paired(1)),
            tablet_paired: Some(paired(2)),
            tablet_active: true,
            ..Default::default()
        };
        let mut peer = View {
            tablet: true,
            paired: Some(paired(2)),
            peer: Some("tablet".into()),
            ..Default::default()
        };
        assert!(!super::saved_tablet_matches(&primary, &peer));
        let key = primary.tablet_edge_binding();
        std::sync::Arc::make_mut(&mut primary.settings).tablet_edge = key;
        assert!(super::saved_tablet_matches(&primary, &peer));
        peer.tablet = false;
        assert!(!super::saved_tablet_matches(&primary, &peer));
        peer.tablet = true;
        peer.paired = Some(paired(3));
        assert!(!super::saved_tablet_matches(&primary, &peer));
        peer.paired = Some(paired(2));
        primary.paired = Some(paired(4));
        assert!(!super::saved_tablet_matches(&primary, &peer));
    }

    #[test]
    fn tablet_guidance_distinguishes_service_sharing_and_keyboard() {
        let mut v = View {
            tablet_reason: "accessibility".into(),
            ..Default::default()
        };
        assert!(super::tablet_hint(&v).contains("无障碍"));
        v.tablet_reason = "paused".into();
        assert!(super::tablet_hint(&v).contains("光标"));
        v.tablet_reason = "ready".into();
        assert!(super::tablet_hint(&v).contains("未声明"));
        v.tablet_keyboard_reported = true;
        assert!(super::tablet_hint(&v).contains("要打字"));
        v.tablet_keyboard = true;
        assert_eq!(super::tablet_hint(&v), "平板已允许鼠标和键盘。");
    }

    #[test]
    fn additional_device_title_distinguishes_tablets_and_connection_type() {
        let mut view = View {
            port: 47801,
            ..Default::default()
        };
        assert_eq!(super::extra_title(&view), "额外电脑");
        assert!(!super::show_invite(&view));
        view.tablet = true;
        assert_eq!(super::extra_title(&view), "平板协作");
        assert!(super::show_invite(&view));
        view.peer = Some("tablet".into());
        assert!(!super::show_invite(&view));
        view.peer = None;
        view.tablet_usb = true;
        assert_eq!(super::extra_title(&view), "USB 平板协作");
        assert!(!super::show_invite(&view));
    }

    #[test]
    fn quick_crossing_requires_shortcut_and_no_modifier_in_all_layouts() {
        let mut v = View::default();
        std::sync::Arc::make_mut(&mut v.settings).side = Side::Left;
        std::sync::Arc::make_mut(&mut v.settings).companion_side = Side::Right;
        v.edge_enabled = true;
        assert!(through_blocker(&v).is_some());
        v.peer_shortcut = true;
        for (main, extra) in [(Side::Left, Side::Right), (Side::Bottom, Side::Top)] {
            let settings = std::sync::Arc::make_mut(&mut v.settings);
            (settings.side, settings.companion_side) = (main, extra);
            assert!(through_blocker(&v).is_none());
        }
        std::sync::Arc::make_mut(&mut v.settings).crossing_modifier = 1;
        assert!(through_blocker(&v).is_some());
        std::sync::Arc::make_mut(&mut v.settings).crossing_modifier = 0;
        std::sync::Arc::make_mut(&mut v.settings).companion_side = Side::Left;
        assert!(through_blocker(&v).is_none());
        std::sync::Arc::make_mut(&mut v.settings).keyboard = false;
        assert!(through_blocker(&v).is_some());
    }

    #[test]
    fn old_layout_expires_on_disconnect_reconnect_or_revocation() {
        let mut v = View {
            edge_enabled: true,
            ..Default::default()
        };
        let mut extra = View {
            peer: Some("peer".into()),
            ..Default::default()
        };
        let before = Layout::read(&v, Some(&extra));
        extra.peer = None;
        assert!(before != Layout::read(&v, Some(&extra)));
        extra.peer = Some("peer".into());
        extra.session += 1;
        let reconnected = Layout::read(&v, Some(&extra));
        assert!(before != reconnected);
        v.edge_enabled = false;
        assert!(reconnected != Layout::read(&v, Some(&extra)));
    }

    #[test]
    fn same_side_requires_separate_fast_crossing_opt_in() {
        let mut state = View {
            peer: Some("workstation".into()),
            ..Default::default()
        };
        std::sync::Arc::make_mut(&mut state.settings).companion_side = state.settings.side;
        state.controls.can_take = true;
        state.controls.extra_available = true;
        assert!(switch_blocker(&state).is_none());
        assert!(edge_blocker(&state).is_none());
        assert!(through_blocker(&state).is_some());
        state.edge_enabled = true;
        state.peer_shortcut = true;
        assert!(through_blocker(&state).is_none());
        std::sync::Arc::make_mut(&mut state.settings).companion_side =
            opposite(state.settings.side);
        assert!(edge_blocker(&state).is_none());
        state.controls.locked = true;
        assert!(switch_blocker(&state).is_some());
    }
}
