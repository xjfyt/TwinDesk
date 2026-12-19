//! One local action per verified file. Only the latest receipt of each
//! connected source is eligible. A new session cannot inherit a confirmation.
use super::*;
use twindesk_runtime::{Runtime, SavedFile};

type Devices<'a> = (&'a [Target], Option<&'a View>, Option<&'a View>);

fn device_id<'a>(who: &Recipient, main: &'a View, devices: Devices<'a>) -> Option<&'a str> {
    let peer = match who {
        Recipient::Primary(_) => main.paired.as_ref()?,
        Recipient::Phone(_) => main.phone.paired.as_ref()?,
        Recipient::Extra(..) => devices.1?.paired.as_ref()?,
        Recipient::SecondaryPc(..) => devices.2?.paired.as_ref()?,
        Recipient::Group(_) => return None,
    };
    (!peer.id.is_empty()).then_some(&peer.id)
}

fn latest<'a>(
    source: &Recipient,
    main: &'a View,
    extra: Option<&'a View>,
) -> Option<&'a SavedFile> {
    if !local(main)
        || !main.settings.receive_files
        || !main.settings.send_files
        || !main.settings.multi_device
    {
        return None;
    }
    match source {
        Recipient::Primary(epoch) if *epoch == main.session && visible(main) => {
            main.saved_file.as_ref()
        }
        Recipient::Phone(epoch) if *epoch == main.phone.session && main.phone.peer.is_some() => {
            main.phone.saved_file.as_ref()
        }
        Recipient::Extra(epoch, ..)
            if main.tablet_connected && main.settings.tablet_sharing.receive_files =>
        {
            let v = extra?;
            if v.tablet && v.session == *epoch && visible(v) {
                v.saved_file.as_ref()
            } else {
                None
            }
        }
        _ => None,
    }
}

#[derive(Clone)]
struct Choice {
    source: Recipient,
    source_id: String,
    file: SavedFile,
    checking: bool,
}

impl Choice {
    fn matches(&self, source: &Recipient, id: &str, file: &SavedFile) -> bool {
        self.source.matches(source) && self.source_id == id && self.file.same(file)
    }

    fn valid(&self, app: &Desktop, to: &Recipient, destination_id: &str) -> bool {
        if app.saving || app.page != Page::Files || destination_id == self.source_id {
            return false;
        }
        let v = app.runtime.snapshot();
        let extra = app.file_peer.as_ref().map(Runtime::snapshot);
        let secondary = app.secondary_pc.as_ref().map(Runtime::snapshot);
        let targets = app.transfer_targets(extra.as_ref(), secondary.as_ref());
        let devices = (targets.as_slice(), extra.as_ref(), secondary.as_ref());
        targets.iter().any(|t| self.source.matches(&t.to))
            && targets.iter().any(|t| to.matches(&t.to) && !t.disabled)
            && device_id(&self.source, &v, devices) == Some(self.source_id.as_str())
            && device_id(to, &v, devices) == Some(destination_id)
            && latest(&self.source, &v, extra.as_ref()).is_some_and(|f| f.same(&self.file))
            && to
                .validate_row(&v, to.file_slot(app, devices.1, devices.2))
                .is_ok()
    }
}

type Selection = Option<Choice>;

impl Desktop {
    fn confirm_forward(
        &mut self,
        selection: &Entity<Selection>,
        expected: &Choice,
        to: Recipient,
        id: String,
        cx: &mut Context<Self>,
    ) {
        if !selection.read(cx).as_ref().is_some_and(|s| {
            !s.checking && s.matches(&expected.source, &expected.source_id, &expected.file)
        }) {
            return;
        }
        if !expected.valid(self, &to, &id) {
            self.message = "连接已改变，请核对接收设备后再发送".into();
            cx.notify();
            return;
        }
        selection.update(cx, |s, cx| {
            if let Some(s) = s {
                s.checking = true;
            }
            cx.notify();
        });
        let weak = selection.downgrade();
        let choice = expected.clone();
        let work = cx.background_executor().spawn(async move {
            let ok = choice.file.unchanged();
            (choice, ok)
        });
        cx.spawn(async move |this, cx| {
            let (choice, ok) = work.await;
            let _ = this.update(cx, |app, cx| {
                let active = weak.update(cx, |s, cx| {
                    if !s.as_ref().is_some_and(|x| {
                        x.checking && x.matches(&choice.source, &choice.source_id, &choice.file)
                    }) {
                        return false;
                    }
                    *s = None;
                    cx.notify();
                    true
                });
                if !matches!(active, Ok(true)) || app.page != Page::Files {
                    return;
                }
                app.message = if !ok {
                    "接收的文件已更改或无法访问，请重新选择。".into()
                } else if !choice.valid(app, &to, &id) {
                    "连接已改变，请核对接收设备后再发送".into()
                } else {
                    app.forward_receipt(&to, choice.file)
                        .err()
                        .unwrap_or_default()
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::view::sharing) fn forward_panel(
        &self,
        devices: Devices<'_>,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let main = &self.state;
        if devices.0.len() < 2 || !local(main) {
            return None;
        }
        let state = window.use_keyed_state("receipt-forward", cx, |_, _| Selection::None);
        let mut body = div().v_flex();
        let mut any = false;
        for source in devices.0 {
            let Some(file) = latest(&source.to, main, devices.1) else {
                continue;
            };
            let Some(source_id) = device_id(&source.to, main, devices) else {
                continue;
            };
            let destinations = devices.0.iter().filter_map(|t| {
                let id = device_id(&t.to, main, devices)?;
                (id != source_id).then_some((t, id))
            });
            if destinations.clone().next().is_none() {
                continue;
            }
            if !any {
                body = body.child(
                    hint(
                        dark,
                        "转发各设备最近收到的一份文件。请核对文件名和接收设备。",
                    )
                    .pt(px(8.)),
                );
            }
            any = true;
            let name = twindesk_session::display_name(
                &file.path().file_name()?.to_string_lossy(),
                tr("文件"),
            );
            let active = state
                .read(cx)
                .as_ref()
                .filter(|s| s.matches(&source.to, source_id, file));
            let open = active.is_some();
            let checking = active.is_some_and(|c| c.checking);
            let choice = Choice {
                source: source.to.clone(),
                source_id: source_id.to_owned(),
                file: file.clone(),
                checking: false,
            };
            let panel = state.clone();
            let selected = choice.clone();
            body = body.child(
                line()
                    .child(literal_details(
                        dark,
                        name,
                        format!("{} · {}", tr(source.role), source.name),
                    ))
                    .child(
                        button(
                            ("choose-forward", source.key()),
                            if open { "取消" } else { "转发到…" },
                        )
                        .disabled(self.saving)
                        .on_click(move |_, _, cx| {
                            panel.update(cx, |s, cx| {
                                *s = (!open).then(|| selected.clone());
                                cx.notify();
                            });
                        }),
                    ),
            );
            if checking {
                body = body.child(hint(dark, "正在检查本机文件…"));
            } else if open {
                for (target, id) in destinations {
                    let panel = state.clone();
                    let to = target.to.clone();
                    let id = id.to_owned();
                    let selected = choice.clone();
                    let slot = to.file_slot(self, devices.1, devices.2);
                    let disabled = self.saving || to.validate_row(main, slot).is_err();
                    body = body.child(
                        line()
                            .pl(px(12.))
                            .child(div().flex_1().min_w_0().truncate().child(format!(
                                "{} · {}",
                                tr(target.role),
                                target.name
                            )))
                            .child(
                                button(("confirm-forward", target.key()), "确认发送")
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        app.confirm_forward(
                                            &panel,
                                            &selected,
                                            to.clone(),
                                            id.clone(),
                                            cx,
                                        )
                                    })),
                            ),
                    );
                }
            }
        }
        any.then_some(body)
    }
}
