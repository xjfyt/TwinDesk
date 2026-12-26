//! File actions are always scoped to a single live connection. Selection on
//! the shelf and multi-send bar has no bearing on the transfer controls.
use super::*;
use twindesk_runtime::{View, phone};

use crate::delivery::PeerSlot;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Control {
    Pause(bool),
    Cancel,
}

struct Transfer<'a> {
    allowed: [bool; 2],
    sending: bool,
    receiving: bool,
    paused: bool,
    progress: [Option<&'a Progress>; 2],
    message: &'a str,
    folder_busy: bool,
    local: bool,
}

fn local(v: &View) -> bool {
    v.port != 0
        && v.mode == Mode::Home
        && !v.alternate_input
        && !v.professional.busy
        && v.code.is_none()
}

impl<'a> Transfer<'a> {
    // Read permissions and task state from the same snapshot. Never use
    // the primary connection's progress as a fallback for another role.
    fn resolve(main: &'a View, extra: Option<PeerSlot<'a>>, to: &Recipient) -> Option<Self> {
        let mut row = Self {
            allowed: [main.settings.send_files, main.settings.receive_files],
            sending: false,
            receiving: false,
            paused: false,
            progress: [None, None],
            message: "",
            folder_busy: false,
            local: local(main),
        };
        let desktop = match to {
            Recipient::Primary(epoch) if main.session == *epoch && main.peer.is_some() => {
                row.folder_busy = main.folders.busy;
                Some(main)
            }
            Recipient::Extra(..) | Recipient::SecondaryPc(..) => {
                let (v, channel, revision) = extra?;
                if to.file_session(channel, revision) != Some(v.session)
                    || v.peer.is_none()
                    || (matches!(to, Recipient::SecondaryPc(..)) && v.tablet)
                {
                    return None;
                }
                row.allowed[0] &= v.settings.send_files;
                row.allowed[1] &= v.tablet && v.settings.receive_files;
                if v.tablet {
                    row.allowed[0] &= main.settings.tablet_sharing.send_files;
                    row.allowed[1] &= main.settings.tablet_sharing.receive_files;
                }
                row.local &= local(v) && main.settings.multi_device;
                Some(v)
            }
            Recipient::Phone(epoch)
                if main.phone.session == *epoch && main.phone.peer.is_some() =>
            {
                let p = &main.phone;
                row.sending = p.sending;
                row.receiving = p.receiving;
                row.paused = p.paused;
                row.message = &p.files;
                row.progress = p.progress.each_ref().map(Option::as_ref);
                None
            }
            _ => return None,
        };
        if let Some(v) = desktop {
            row.sending = v.sending;
            row.paused = v.paused;
            row.message = &v.files;
            row.progress = v
                .progress
                .each_ref()
                .map(|p| p.as_ref().map(|(item, _)| item));
        }
        for (slot, allowed) in row.progress.iter_mut().zip(row.allowed) {
            if !allowed {
                *slot = None;
            }
        }
        row.sending &= row.allowed[0];
        row.paused &= row.sending;
        row.receiving = row.allowed[1] && (row.receiving || row.progress[1].is_some());
        Some(row)
    }

    fn status(&self) -> &'static str {
        match (
            self.paused,
            self.sending || self.progress[0].is_some(),
            self.receiving,
        ) {
            (true, _, true) => "发送已暂停，仍在接收",
            (true, _, _) => "发送已暂停",
            (_, true, true) => "正在双向传输",
            (_, true, _) => "正在发送",
            (_, _, true) => "正在接收",
            _ if self.folder_busy => "文件夹任务进行中",
            _ => match self.allowed {
                [true, true] => "允许收发",
                [true, false] => "仅发送",
                [false, true] => "仅接收",
                [false, false] => "已关闭",
            },
        }
    }

    fn active(&self) -> bool {
        self.sending || self.receiving || self.progress[0].is_some() || self.folder_busy
    }

    fn permits(&self, control: Control) -> bool {
        self.local
            && match control {
                Control::Pause(on) => self.sending && self.paused != on,
                Control::Cancel => self.active(),
            }
    }
}

impl Desktop {
    fn file_control(&mut self, to: &Recipient, action: Control, cx: &mut Context<Self>) {
        let main = self.runtime.snapshot();
        let runtime = to.worker(self);
        let peer = runtime.map(|r| r.snapshot());
        let extra = runtime
            .zip(peer.as_ref())
            .map(|(r, v)| (v, &r.updates, self.pc_revision));
        if self.saving
            || ![&self.state, &main]
                .into_iter()
                .all(|v| Transfer::resolve(v, extra, to).is_some_and(|row| row.permits(action)))
        {
            self.message = "连接或传输状态已改变，请核对设备后重试。".into();
            cx.notify();
            return;
        }
        let desktop = |epoch| {
            Command::Act(
                epoch,
                match action {
                    Control::Pause(on) => Action::PauseFiles(on),
                    Control::Cancel => Action::CancelFiles,
                },
            )
        };
        match to {
            Recipient::Primary(epoch) => self.submit(desktop(*epoch), cx),
            Recipient::Phone(epoch) => {
                self.forget_phone = false;
                self.submit(
                    Command::Phone(
                        *epoch,
                        match action {
                            Control::Pause(on) => phone::Action::Pause(on),
                            Control::Cancel => phone::Action::CancelFiles,
                        },
                    ),
                    cx,
                );
            }
            Recipient::Extra(epoch, ..) | Recipient::SecondaryPc(epoch, ..) => {
                if let Some(r) = runtime {
                    self.message = r
                        .submit(desktop(*epoch))
                        .err()
                        .map(|e| e.to_string())
                        .unwrap_or_default();
                    cx.notify();
                }
            }
            Recipient::Group(_) => {}
        }
    }

    pub(super) fn transfers(
        &self,
        dark: bool,
        targets: &[Target],
        extra: Option<&View>,
        secondary: Option<&View>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut panel = card(dark);
        if targets.is_empty() {
            return panel.child(row("主设备未连接"));
        }
        for (index, target) in targets.iter().enumerate() {
            let peer = target.to.file_slot(self, extra, secondary);
            let Some(transfer) = Transfer::resolve(&self.state, peer, &target.to) else {
                continue;
            };
            if index > 0 {
                panel = panel.child(divider(dark));
            }
            panel = panel.child(self.transfer_row(dark, target, &transfer, window, cx));
        }
        panel
            .when_some(
                self.forward_panel((targets, extra, secondary), dark, window, cx),
                |card, items| card.child(divider(dark)).child(items),
            )
            .when_some(self.receipts(dark, window, cx), |card, items| {
                card.child(divider(dark)).child(items)
            })
    }

    fn transfer_row(
        &self,
        dark: bool,
        target: &Target,
        task: &Transfer<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let key = target.key();
        let mut header = line()
            .gap(px(8.))
            .child(dot(
                if task.paused {
                    muted(dark)
                } else if task.active() {
                    rgb(ACCENT)
                } else {
                    good(dark)
                },
                7.,
            ))
            .child(
                div()
                    .v_flex()
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .truncate()
                            .child(format!("{} · {}", tr(target.role), target.name)),
                    )
                    .child(hint(dark, task.status())),
            );
        if task.sending {
            let action = Control::Pause(!task.paused);
            let to = target.to.clone();
            header = header.child(
                button(
                    ("pause-files", key),
                    if task.paused {
                        "继续发送"
                    } else {
                        "暂停发送"
                    },
                )
                .disabled(self.saving || !task.permits(action))
                .on_click(cx.listener(move |app, _, _, cx| app.file_control(&to, action, cx))),
            );
        }
        let mut confirmation = None;
        if task.active() {
            let pending =
                window.use_keyed_state(("cancel-files-pending", key), cx, |_, _| None::<Recipient>);
            let confirm = pending
                .read(cx)
                .as_ref()
                .is_some_and(|to| to.matches(&target.to));
            let to = target.to.clone();
            let disabled = self.saving || !task.permits(Control::Cancel);
            if confirm {
                let keep = pending.clone();
                header =
                    header
                        .child(button(("keep-files", key), "返回").ghost().on_click(
                            move |_, _, cx| {
                                keep.update(cx, |v, cx| {
                                    *v = None;
                                    cx.notify();
                                })
                            },
                        ))
                        .child(
                            button(("confirm-cancel-files", key), "确认取消")
                                .disabled(disabled)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    pending.update(cx, |v, cx| {
                                        *v = None;
                                        cx.notify();
                                    });
                                    app.file_control(&to, Control::Cancel, cx)
                                })),
                        );
                confirmation = Some(match target.to {
                    Recipient::Primary(_) => {
                        "将取消主设备上的全部文件收发、文件夹传输和拖放，并清除续传断点。"
                    }
                    Recipient::Phone(_) => "将取消这台手机的全部文件收发和正在进行的导入。",
                    _ => "将取消这台设备的全部文件收发，并清除续传断点。",
                });
            } else {
                header = header.child(
                    button(("cancel-files", key), "取消传输")
                        .disabled(disabled)
                        .on_click(move |_, _, cx| {
                            pending.update(cx, |v, cx| {
                                *v = Some(to.clone());
                                cx.notify();
                            })
                        }),
                );
            }
        }
        let details = task.local && self.state.presentation_until.is_none();
        let mut body = div()
            .v_flex()
            .flex_none()
            .child(header)
            .when_some(confirmation, |el, warning| {
                el.child(hint(dark, warning).pb(px(8.)))
            });
        if matches!(target.to, Recipient::Primary(_))
            && let Some(advice) = transfer_advice(&self.state)
        {
            body = body.child(
                line().child(hint(dark, advice).min_w_0().flex_1()).child(
                    button("transfer-diagnostics", "连接诊断")
                        .ghost()
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.jump_to_section(Page::Diagnostics, "连接诊断", cx)
                        })),
                ),
            );
        }
        for (i, item) in task.progress.iter().enumerate() {
            if let Some(item) = item {
                body = body.child(progress_row(dark, item, i == 1, task.paused, details));
            }
        }
        if details && task.allowed.contains(&true) && !task.message.is_empty() {
            let status = if task.message.starts_with("已接收：") {
                tr("文件已接收").to_owned()
            } else {
                i18n::status(task.message)
            };
            body = body.child(literal_hint(dark, status).pb(px(8.)));
        }
        body
    }
}

fn progress_row(dark: bool, item: &Progress, received: bool, paused: bool, details: bool) -> Div {
    let fraction = if item.total == 0 {
        1.
    } else {
        item.bytes.min(item.total) as f32 / item.total as f32
    };
    let color = if received {
        good(dark)
    } else if paused {
        muted(dark)
    } else {
        rgb(ACCENT)
    };
    div()
        .v_flex()
        .gap(px(5.))
        .pb(px(12.))
        .child(
            div()
                .h_flex()
                .gap(px(8.))
                .min_w_0()
                .child(hint(dark, progress_direction(received, paused)))
                .when(details, |el| {
                    el.child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .child(item.title.clone()),
                    )
                }),
        )
        .child(literal_hint(dark, progress_detail(item, received, paused)))
        .child(
            div()
                .w_full()
                .h(px(4.))
                .rounded_full()
                .bg(rgba(0x80808032))
                .child(
                    div()
                        .h_full()
                        .w(relative(fraction))
                        .rounded_full()
                        .bg(color),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::{Control, Recipient, Transfer, View};
    use std::sync::Arc;

    fn online(session: u64) -> View {
        let mut v = View {
            port: 47800,
            peer: Some("peer".into()),
            session,
            ..Default::default()
        };
        let settings = Arc::make_mut(&mut v.settings);
        settings.send_files = true;
        settings.receive_files = true;
        v
    }

    #[test]
    fn concurrent_phone_and_primary_controls_stay_independent() {
        let mut v = online(4);
        v.sending = true;
        v.phone.session = 4;
        v.phone.peer = Some("phone".into());
        v.phone.sending = true;
        v.phone.paused = true;
        v.phone.receiving = true;

        let primary = Transfer::resolve(&v, None, &Recipient::Primary(4)).unwrap();
        let phone = Transfer::resolve(&v, None, &Recipient::Phone(4)).unwrap();
        assert!(primary.permits(Control::Pause(true)));
        assert!(!primary.permits(Control::Pause(false)));
        assert!(!phone.permits(Control::Pause(true)));
        assert!(phone.permits(Control::Pause(false)));
        assert_eq!(phone.status(), "发送已暂停，仍在接收");
        assert!(phone.permits(Control::Cancel));
        assert!(Transfer::resolve(&v, None, &Recipient::Group(Vec::new())).is_none());

        v.phone.session += 1;
        assert!(Transfer::resolve(&v, None, &Recipient::Phone(4)).is_none());
        v.peer = None;
        assert!(Transfer::resolve(&v, None, &Recipient::Primary(4)).is_none());
    }

    #[test]
    fn file_only_pc_control_expires_after_reassignment() {
        let main = online(1);
        let mut pc = online(8);
        pc.sending = true;
        let channel = flume::bounded(1).1;
        let recipient = Recipient::SecondaryPc(8, channel.clone(), 5);
        let task = Transfer::resolve(&main, Some((&pc, &channel, 5)), &recipient).unwrap();
        assert!(task.permits(Control::Pause(true)));
        assert!(task.permits(Control::Cancel));
        assert_eq!(task.allowed, [true, false]);
        assert!(Transfer::resolve(&main, Some((&pc, &channel, 6)), &recipient).is_none());
        pc.tablet = true;
        assert!(Transfer::resolve(&main, Some((&pc, &channel, 5)), &recipient).is_none());
    }

    #[test]
    fn fresh_channel_and_both_file_grants_are_required_for_resuming() {
        let mut v = online(1);
        let mut extra = online(7);
        extra.tablet = true;
        extra.sending = true;
        extra.paused = true;
        let (_, current) = flume::bounded(1);
        let (_, replacement) = flume::bounded(1);
        let to = Recipient::Extra(7, current.clone(), 0);
        assert!(Transfer::resolve(&v, Some((&extra, &replacement, 0)), &to).is_none());
        let task = Transfer::resolve(&v, Some((&extra, &current, 0)), &to).unwrap();
        assert!(task.permits(Control::Pause(false)));
        Arc::make_mut(&mut extra.settings).receive_files = false;
        Arc::make_mut(&mut v.settings).send_files = false;
        let task = Transfer::resolve(&v, Some((&extra, &current, 0)), &to).unwrap();
        assert_eq!(task.status(), "已关闭");
        assert!(!task.permits(Control::Pause(false)));
        Arc::make_mut(&mut extra.settings).receive_files = true;
        Arc::make_mut(&mut extra.settings).send_files = false;
        Arc::make_mut(&mut v.settings).send_files = true;
        let task = Transfer::resolve(&v, Some((&extra, &current, 0)), &to).unwrap();
        assert_eq!(task.status(), "仅接收");
        assert!(!task.permits(Control::Pause(false)));
        Arc::make_mut(&mut v.settings).receive_files = false;
        assert_eq!(
            Transfer::resolve(&v, Some((&extra, &current, 0)), &to)
                .unwrap()
                .status(),
            "已关闭"
        );
        Arc::make_mut(&mut v.settings).receive_files = true;
        extra.tablet = false;
        assert_eq!(
            Transfer::resolve(&v, Some((&extra, &current, 0)), &to)
                .unwrap()
                .status(),
            "已关闭"
        );
        extra.session += 1;
        assert!(Transfer::resolve(&v, Some((&extra, &current, 0)), &to).is_none());
    }

    #[test]
    fn control_is_local_and_must_still_apply_to_the_task() {
        let mut v = online(3);
        let to = Recipient::Primary(3);
        assert!(
            !Transfer::resolve(&v, None, &to)
                .unwrap()
                .permits(Control::Cancel)
        );
        v.sending = true;
        v.alternate_input = true;
        let row = Transfer::resolve(&v, None, &to).unwrap();
        assert!(!row.permits(Control::Pause(true)));
        assert!(!row.permits(Control::Cancel));
        v.alternate_input = false;
        v.sending = false;
        v.phone.session = 1;
        v.phone.peer = Some("phone".into());
        v.phone.receiving = true;
        let row = Transfer::resolve(&v, None, &Recipient::Phone(1)).unwrap();
        assert!(row.permits(Control::Cancel));
        assert!(!row.permits(Control::Pause(true)));
        assert_eq!(row.status(), "正在接收");
    }
}
