//! Session-only, individually granted conversations. The two workers can have
//! identical session counters, so a tablet selection includes its channel.
use super::*;
use gpui_kit::component::input::{Textarea, TextareaState};
pub(super) use twindesk_runtime::chat::local;
use twindesk_runtime::{
    Runtime, View as Device,
    chat::{self, Command as Op},
};

#[derive(Clone)]
struct Tablet {
    epoch: u64,
    channel: flume::Receiver<()>,
}

impl Tablet {
    fn matches(&self, other: &Self) -> bool {
        self.epoch == other.epoch && self.channel.same_channel(&other.channel)
    }
}

pub(crate) struct ChatJump {
    primary: u64,
    tablet: Option<Tablet>,
}

#[derive(Default)]
struct Picker {
    tablet: Option<Tablet>,
    selected: bool,
    revision: u64,
}

impl Picker {
    fn choose(&mut self, target: Option<Tablet>) {
        self.selected = target.is_some();
        if let Some(target) = target
            && !self.tablet.as_ref().is_some_and(|old| old.matches(&target))
        {
            self.tablet = Some(target);
            self.revision += 1;
        }
    }

    fn active(&self, target: Option<&Tablet>) -> bool {
        match target {
            None => !self.selected,
            Some(t) => self.selected && self.tablet.as_ref().is_some_and(|old| old.matches(t)),
        }
    }
}

#[derive(Clone)]
struct Target {
    primary: u64,
    tablet: Option<Tablet>,
    picker: Entity<Picker>,
}

impl Target {
    fn live<'a>(&self, app: &'a Desktop) -> Option<(&'a Runtime, Device)> {
        let main = app.runtime.snapshot();
        if app.page != Page::Chat || main.session != self.primary || !local(&main) {
            return None;
        }
        let Some(tablet) = &self.tablet else {
            return Some((&app.runtime, main));
        };
        let worker = app.file_peer.as_ref()?;
        if !tablet.channel.same_channel(&worker.updates) {
            return None;
        }
        let extra = worker.snapshot();
        (extra.session == tablet.epoch && media::tablet_local(&main, &extra))
            .then_some((worker, extra))
    }

    fn act(&self, app: &mut Desktop, origin: &chat::View, op: Op, cx: &mut Context<Desktop>) {
        if !self.picker.read(cx).active(self.tablet.as_ref()) {
            return;
        }
        app.message = match self.live(app) {
            Some((worker, live)) if !matches!(op, Op::Post(_)) || origin.same_draft(&live.chat) => {
                if let Op::Post(ref text) = op
                    && !chat::valid(text)
                {
                    "请输入 8 KiB 以内的有效文字或链接。".to_string()
                } else {
                    worker
                        .submit(Command::Act(live.session, Action::Chat(origin.action(op))))
                        .err()
                        .map(|e| e.to_string())
                        .unwrap_or_default()
                }
            }
            _ => "连接已改变，请重新操作".to_string(),
        };
        cx.notify();
    }

    fn tab(&self, dark: bool, unread: usize, cx: &Context<Desktop>) -> Button {
        let tablet = self.tablet.is_some();
        let title = tr(if tablet { "平板" } else { "主设备" });
        let active = self.picker.read(cx).active(self.tablet.as_ref());
        let target = self.clone();
        segment(("chat-tab", usize::from(tablet)), title, active, dark)
            .when(unread > 0, |b| b.label(format!("{title} · {unread}")))
            .on_click(cx.listener(move |app, _, window, cx| {
                if target.live(app).is_some() {
                    window.blur(cx);
                    target
                        .picker
                        .update(cx, |p, _| p.choose(target.tablet.clone()));
                } else {
                    app.message = "连接已改变，请重新操作".to_string();
                }
                cx.notify();
            }))
    }
}

// Keep both editors alive while switching tabs. An accepted send or a retired
// grant changes the draft revision. A new worker also gets a new key.
fn editor(
    scope: &str,
    v: &chat::View,
    window: &mut Window,
    cx: &mut Context<Desktop>,
) -> Option<Entity<TextareaState>> {
    v.ready().then(|| {
        window.use_keyed_state(
            format!("chat-draft-{scope}-{}", v.draft_revision()),
            cx,
            |window, cx| {
                TextareaState::new(window, cx)
                    .placeholder(tr("输入文字或链接，最多 8 KiB"))
                    .rows(3)
                    .submit_on_enter(false)
            },
        )
    })
}

impl Desktop {
    pub(super) fn open_device_chat(
        &mut self,
        tablet: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let primary = self.runtime.snapshot();
        if !window.is_window_active() || !local(&primary) || self.state.session != primary.session {
            return;
        }
        let jump = if tablet {
            let Some(worker) = self.file_peer.as_ref() else {
                return;
            };
            let extra = worker.snapshot();
            if !media::tablet_local(&primary, &extra) {
                return;
            }
            Some(Tablet {
                epoch: extra.session,
                channel: worker.updates.clone(),
            })
        } else {
            None
        };
        self.navigate(Page::Chat, cx);
        self.chat_jump.set(Some(ChatJump {
            primary: primary.session,
            tablet: jump,
        }));
    }

    pub(super) fn chat(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let main = &self.state;
        let en = main.settings.language == 1;
        if main.peer.is_none() {
            return card(dark).child(
                line().flex_wrap()
                    .child(hint(dark, if en { "Connect a primary computer first. You can then invite a tablet under Devices." }
                        else { "先连接主电脑。需要与平板互发文字时，可在「多设备」中邀请平板。" }).flex_1())
                    .child(button("chat-connect", "连接").on_click(
                        cx.listener(|app, _, _, cx| app.navigate(Page::Connection, cx)),
                    )),
            );
        }
        if !local(main) {
            return note(
                "演示或远程控制期间隐藏消息。结束演示并将键鼠切回本机后再操作。",
                false,
            );
        }
        let epoch = main.session;
        let picker =
            window.use_keyed_state(format!("chat-target-{epoch}"), cx, |_, _| Picker::default());
        if let Some(jump) = self.chat_jump.take()
            && jump.primary == main.session
        {
            // The normal picker will reject a disconnection or worker swap
            // between the button click and the first frame of this page.
            picker.update(cx, |picker, _| picker.choose(jump.tablet));
        }
        let primary = Target {
            primary: epoch,
            tablet: None,
            picker: picker.clone(),
        };
        let mut scope = format!("main-{epoch}");
        let mut draft = editor(&scope, &main.chat, window, cx);
        let extra = self
            .file_peer
            .as_ref()
            .filter(|_| main.tablet_active)
            .and_then(|worker| {
                let extra = worker.snapshot();
                (extra.tablet && extra.peer.is_some()).then(|| {
                    (
                        Target {
                            tablet: Some(Tablet {
                                epoch: extra.session,
                                channel: worker.updates.clone(),
                            }),
                            ..primary.clone()
                        },
                        extra,
                    )
                })
            });
        let mut page = stack();
        let selected = picker.read(cx).selected;
        if selected || extra.is_some() {
            let mut tabs = segments(dark).child(primary.tab(dark, main.chat.unread, cx));
            if let Some((target, tablet)) = &extra {
                let allowed = media::tablet_local(main, tablet);
                tabs = tabs.child(
                    target
                        .tab(dark, if allowed { tablet.chat.unread } else { 0 }, cx)
                        .disabled(!allowed),
                );
                let p = picker.read(cx);
                if allowed
                    && p.tablet
                        .as_ref()
                        .zip(target.tablet.as_ref())
                        .is_some_and(|(a, b)| a.matches(b))
                {
                    let key = format!("tablet-{epoch}-{}-{}", tablet.session, p.revision);
                    let other = editor(&key, &tablet.chat, window, cx);
                    if selected {
                        scope = key;
                        draft = other;
                    }
                }
            }
            page = page.child(div().h_flex().child(tabs));
        }
        let (target, state) = if selected {
            let Some((target, tablet)) = &extra else {
                return page.child(note("连接已改变，请核对接收设备后再发送", false));
            };
            if !media::tablet_local(main, tablet) {
                return page.child(note(
                    "演示或远程控制期间隐藏消息。结束演示并将键鼠切回本机后再操作。",
                    false,
                ));
            }
            if !picker.read(cx).active(target.tablet.as_ref()) {
                return page.child(note(
                    if en {
                        "Tablet connection changed. Select Tablet again to continue."
                    } else {
                        "平板连接已改变，请重新选择「平板」。"
                    },
                    false,
                ));
            }
            (target, tablet)
        } else {
            (&primary, main)
        };
        let Some(peer) = &state.peer else { return page };
        let v = &state.chat;
        if !v.supported {
            let help = if selected {
                if en {
                    "Update TwinDesk on the tablet and enable the Drop module."
                } else {
                    "请更新平板端 TwinDesk，并检查是否已开启 Drop 模块。"
                }
            } else {
                tr("对方尚未声明随手发能力。请在两台电脑使用支持此功能的桌面版。")
            };
            return page.child(card(dark).child(line().child(literal_details(
                dark,
                peer.clone(),
                help,
            ))));
        }
        let control = |cx: &Context<Self>, b: Button, op: Op| {
            let target = target.clone();
            let origin = v.clone();
            b.on_click(cx.listener(move |app, _, _, cx| {
                target.act(app, &origin, op.clone(), cx);
            }))
        };
        let help = match (v.open(), v.invited()) {
            (true, true) => "本次会话已开启，最多保留 64 条。关闭或断线后清空。",
            (true, false) if selected => {
                if en {
                    "Open Drop on the tablet and tap Enable once."
                } else {
                    "请在平板的 Drop 页点「本次开启」。"
                }
            }
            (true, false) => "等待对方在「随手发」中开启。两台电脑都需要支持此功能。",
            (false, true) => "对方已开启，确认后即可互发文字。",
            (false, false) => "双方开启后即可发送。仅本次连接有效，任一端关闭或断线后清空。",
        };
        let toggle = if v.open() {
            control(cx, button("chat-close", "结束会话"), Op::Close)
        } else {
            control(cx, super::primary("chat-open", "开启本次会话"), Op::Open)
        };
        let mut pane = card(dark).child(
            line()
                .child(literal_details(dark, peer.clone(), tr(help)))
                .child(toggle),
        );
        let Some(draft) = draft else {
            return page.child(pane);
        };
        let origin = v.clone();
        let editor = Textarea::new(&draft)
            .aria_label(tr("输入文字或链接，最多 8 KiB"))
            .h(px(76.));
        let destination = target.clone();
        let send =
            super::primary("chat-send", "发送").on_click(cx.listener(move |app, _, _, cx| {
                let text = draft.read(cx).value().to_string();
                destination.act(app, &origin, Op::Post(text), cx);
            }));
        let file_target = target.clone();
        pane = pane
            .child(divider(dark))
            .child(div().pt(px(10.)).child(editor))
            .child(
                line()
                    .child(
                        hint(
                            dark,
                            if v.busy {
                                "发送队列繁忙，消息未发出，请重试。"
                            } else if selected {
                                if en {
                                    "Text only. Use File sharing to send files to the tablet."
                                } else {
                                    "仅发送文字。向平板发送文件请使用「文件共享」页。"
                                }
                            } else {
                                "仅发送文字，链接不会自动打开。"
                            },
                        )
                        .flex_1(),
                    )
                    .when(!selected, |buttons| {
                        buttons.child(if state.settings.send_files {
                            button("chat-file", "选择文件…")
                                .tooltip(tr("通过文件共享直接发送给主设备，独立于文字消息。"))
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    let live = app.runtime.snapshot();
                                    if file_target.picker.read(cx).active(None)
                                        && app.page == Page::Chat
                                        && live.session == epoch
                                        && local(&live)
                                        && live.chat.ready()
                                        && live.settings.send_files
                                    {
                                        app.choose(
                                            Choose::Files(crate::delivery::Recipient::Primary(
                                                epoch,
                                            )),
                                            cx,
                                        );
                                    }
                                }))
                        } else {
                            button("chat-file", "文件共享").on_click(
                                cx.listener(|app, _, _, cx| app.navigate(Page::Files, cx)),
                            )
                        })
                    })
                    .child(send),
            );
        if v.items.is_empty() {
            return page.child(pane);
        }
        let more = window.use_keyed_state(format!("chat-count-{scope}"), cx, |_, _| 8usize);
        let count = *more.read(cx);
        let mut list = card(dark).child(
            line()
                .flex_wrap()
                .child(
                    div()
                        .flex_1()
                        .child(format!("{} · {}", tr("随手发"), v.items.len())),
                )
                .when(v.unread > 0, |l| {
                    l.child(control(cx, button("chat-read", "标为已读"), Op::Read))
                })
                .child(control(cx, button("chat-clear", "清空本机消息"), Op::Clear)),
        );
        for item in v.items.iter().take(count) {
            let key = item.key as usize;
            let title = if item.outgoing() {
                tr(if v.delivered(item) {
                    "我 · 已送达"
                } else {
                    "我 · 等待送达"
                })
            } else {
                peer.as_str()
            };
            let age = i18n::age(item.at.elapsed().unwrap_or_default().as_secs());
            let preview = preview(&item.text);
            let expanded = preview.map(|short| {
                window.use_keyed_state(format!("chat-text-{scope}-{key}"), cx, |_, _| {
                    (false, SharedString::from(format!("{short}…")))
                })
            });
            let text = match expanded.as_ref().map(|s| s.read(cx)) {
                Some((false, text)) => text.clone(),
                _ => SharedString::from(item.text.to_string()),
            };
            let mut row = line().child(
                literal_hint(dark, format!("{title} · {age}"))
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            );
            if let Some(expanded) = expanded {
                let open = expanded.read(cx).0;
                row = row.child(
                    button(("chat-expand", key), if open { "收起" } else { "查看" }).on_click(
                        cx.listener(move |_, _, _, cx| {
                            expanded.update(cx, |b, _| b.0 = !b.0);
                            cx.notify();
                        }),
                    ),
                );
            }
            list = list
                .child(divider(dark))
                .child(row.when(!selected, |row| {
                    row.child(control(
                        cx,
                        button(("chat-copy", key), "仅复制到本机"),
                        Op::Copy(item.key),
                    ))
                }))
                .child(div().min_w_0().pb(px(12.)).child(text));
        }
        if count < v.items.len() {
            list = list.child(line().child(button("chat-more", "显示更早消息").on_click(
                cx.listener(move |_, _, _, cx| {
                    more.update(cx, |n, _| *n += 8);
                    cx.notify();
                }),
            )));
        }
        page.child(pane).child(list)
    }
}

// Only inspect the visible prefix, even for a long unbroken URL.
fn preview(text: &str) -> Option<&str> {
    let mut lines = 1;
    for (i, (offset, c)) in text.char_indices().enumerate() {
        if c == '\n' {
            lines += 1;
        }
        if i == 80 || lines > 2 {
            return Some(&text[..offset]);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{Picker, Tablet, preview};

    #[test]
    fn tablet_replacement_needs_an_explicit_new_selection() {
        let (_, channel) = flume::bounded(1);
        let first = Tablet { epoch: 1, channel };
        let later = Tablet {
            epoch: 2,
            channel: first.channel.clone(),
        };
        let (_, channel) = flume::bounded(1);
        let replacement = Tablet { epoch: 1, channel };
        let mut picker = Picker::default();
        assert!(picker.active(None));
        picker.choose(Some(first.clone()));
        assert!(picker.active(Some(&first)));
        assert!(!picker.active(None));
        assert!(!picker.active(Some(&later)));
        assert!(!picker.active(Some(&replacement)));
        let previous = picker.revision;
        picker.choose(None);
        assert!(!picker.active(Some(&first)));
        picker.choose(Some(first.clone()));
        assert_eq!(picker.revision, previous);
        picker.choose(Some(replacement.clone()));
        assert!(picker.active(Some(&replacement)));
        assert!(!picker.active(Some(&first)));
        assert_ne!(picker.revision, previous);
    }

    #[test]
    fn collapse_by_character_and_line_not_utf8_bytes() {
        let s = "录".repeat(80);
        assert!(preview(&s).is_none());
        assert_eq!(preview(&format!("{s}🚀")), Some(s.as_str()));
        assert_eq!(preview("A\nB\nC"), Some("A\nB"));
    }
}
