//! The extra PC keeps the same authenticated session while the tablet uses
//! the second input position. Only the local user can change the PC's role.
use super::*;

fn movable(main: &View, pc: &View) -> bool {
    can_arrange(main, Some(pc))
        && main.settings.multi_device
        && !main.edge_enabled
        && !main.tablet_active
        && main.code.is_none()
        && !pc.tablet
        && !pc.sending
        && pc.code.is_none()
        && pc.peer.is_some()
}

#[derive(Clone)]
pub(super) struct Slot {
    secondary: bool,
    updates: flume::Receiver<()>,
    epoch: u64,
    revision: u64,
    binding: Option<[u8; 32]>,
    pairing: Option<String>,
    connected: bool,
}

impl Slot {
    pub(super) fn new(app: &Desktop, secondary: bool, worker: &Runtime, view: &View) -> Self {
        Self {
            secondary,
            updates: worker.updates.clone(),
            epoch: view.session,
            binding: view.paired.as_ref().map(|p| p.binding),
            revision: app.pc_revision,
            pairing: view.code.as_ref().map(|(_, code)| code.clone()),
            connected: view.peer.is_some(),
        }
    }

    fn current(&self, app: &Desktop) -> Option<View> {
        let worker = app.extra_slot(self.secondary)?;
        if app.pc_revision != self.revision || !worker.updates.same_channel(&self.updates) {
            return None;
        }
        let peer = worker.snapshot();
        (peer.session == self.epoch
            && peer.peer.is_some() == self.connected
            && peer.code.as_ref().map(|(_, code)| code) == self.pairing.as_ref()
            && peer.paired.as_ref().map(|p| p.binding) == self.binding)
            .then_some(peer)
    }

    pub(super) fn on(
        &self,
        button: Button,
        cx: &Context<Desktop>,
        action: impl Fn(&mut Desktop, &View, &mut Context<Desktop>) + 'static,
    ) -> Button {
        let slot = self.clone();
        button.on_click(cx.listener(move |app, _, _, cx| {
            if let Some(peer) = slot.current(app) {
                action(app, &peer, cx);
            } else {
                app.message = "连接已改变，请重新操作".into();
                cx.notify();
            }
        }))
    }

    pub(super) fn role_row(
        &self,
        app: &Desktop,
        peer: &View,
        dark: bool,
        cx: &Context<Desktop>,
    ) -> Div {
        let parked = self.secondary;
        let occupied = parked && app.file_peer.is_some();
        let label = if parked {
            "恢复键鼠位置"
        } else {
            "保留文件连接"
        };
        let tip = if occupied {
            "电脑可继续接收本机文件。断开平板后可恢复电脑的键鼠位置。"
        } else if app.state.edge_enabled || app.state.alternate_input {
            "请先将键鼠切回本机并撤销触边和互切。"
        } else if peer.sending {
            "请等待文件传输完成。"
        } else if parked {
            "恢复后仍需单独启用触边或切换键鼠目标。"
        } else {
            "保留这台电脑的文件连接，腾出键鼠位置给平板。"
        };
        let button =
            button("pc-role", label).disabled(occupied || app.saving || !movable(&app.state, peer));
        line()
            .child(hint(dark, tip).min_w_0().flex_1())
            .child(self.on(button, cx, move |app, pc, cx| {
                let free = if parked {
                    app.file_peer.is_none()
                } else {
                    app.secondary_pc.is_none()
                };
                if free
                    && !app.saving
                    && movable(&app.runtime.snapshot(), pc)
                    && let Some(worker) = if parked {
                        &mut app.secondary_pc
                    } else {
                        &mut app.file_peer
                    }
                    && worker.set_pc_file_only(!parked)
                {
                    std::mem::swap(&mut app.file_peer, &mut app.secondary_pc);
                    app.pc_revision = app.pc_revision.wrapping_add(1);
                    app.message.clear();
                } else {
                    app.message = "布局或连接已改变，请重新操作。".into();
                }
                cx.notify();
            }))
    }
}

impl Desktop {
    pub(super) fn extra_slot(&self, secondary: bool) -> Option<&Runtime> {
        if secondary {
            self.secondary_pc.as_ref()
        } else {
            self.file_peer.as_ref()
        }
    }

    pub(crate) fn stop_file_peers(&mut self, cx: &mut Context<Self>) {
        for secondary in [false, true] {
            // If a full queue rejects revocation, close this worker directly.
            if self
                .extra_slot(secondary)
                .is_some_and(|worker| worker.submit(Command::Disconnect).is_err())
            {
                self.close_slot(secondary, cx);
            }
        }
    }

    pub(super) fn close_slot(&mut self, secondary: bool, cx: &mut Context<Self>) {
        let slot = if secondary {
            &mut self.secondary_pc
        } else {
            &mut self.file_peer
        };
        if let Some(mut peer) = slot.take()
            && let Some(worker) = peer.shutdown()
        {
            let pc = !peer.snapshot().tablet;
            self.pc_closing |= pc;
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .spawn(async move {
                        let _ = worker.join();
                    })
                    .await;
                if pc {
                    let _ = this.update(cx, |app, cx| {
                        app.pc_closing = false;
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{View, movable};

    #[test]
    fn pc_role_switch_requires_idle_input_and_unchanged_transfer() {
        let mut primary = View {
            port: 1,
            ..View::default()
        };
        let mut pc = View {
            port: 2,
            peer: Some("PC".into()),
            ..View::default()
        };
        assert!(movable(&primary, &pc));
        primary.edge_enabled = true;
        assert!(!movable(&primary, &pc));
        primary.edge_enabled = false;
        primary.tablet_active = true;
        assert!(!movable(&primary, &pc));
        primary.tablet_active = false;
        pc.sending = true;
        assert!(!movable(&primary, &pc));
        pc.sending = false;
        pc.alternate_input = true;
        assert!(!movable(&primary, &pc));
        pc.alternate_input = false;
        pc.tablet = true;
        assert!(!movable(&primary, &pc));
    }
}
