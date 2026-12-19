//! A deliberately short-lived conversation between the two main desktops.
use super::*;
use gpui_kit::component::input::{Textarea, TextareaState};
pub(super) use twindesk_runtime::chat::local;
use twindesk_runtime::chat::{self, Command as Op};

impl Desktop {
    pub(super) fn chat(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let Some(peer) = &state.peer else {
            return card(dark).child(
                line()
                    .flex_wrap()
                    .child(
                        hint(
                            dark,
                            "先连接一台支持随手发的电脑。手机、平板和额外设备不会收到消息。",
                        )
                        .flex_1(),
                    )
                    .child(
                        button("chat-connect", "连接").on_click(
                            cx.listener(|app, _, _, cx| app.navigate(Page::Connection, cx)),
                        ),
                    ),
            );
        };
        if !local(state) {
            return note(
                "演示或远程控制期间隐藏消息。结束演示并将键鼠切回本机后再操作。",
                false,
            );
        }
        let epoch = state.session;
        let v = &state.chat;
        if !v.supported {
            return card(dark).child(line().child(literal_details(
                dark,
                peer.clone(),
                tr("对方尚未声明随手发能力。请在两台电脑使用支持此功能的桌面版。"),
            )));
        }
        let control = |cx: &Context<Self>, b: Button, op: Op| {
            let action = v.action(op);
            b.on_click(cx.listener(move |app, _, _, cx| {
                let live = app.runtime.snapshot();
                if app.page == Page::Chat && live.session == epoch && local(&live) {
                    app.submit(Command::Act(epoch, Action::Chat(action.clone())), cx);
                }
            }))
        };
        let help = match (v.open(), v.invited()) {
            (true, true) => "本次会话已开启，最多保留 64 条。关闭或断线后清空。",
            (true, false) => "等待对方在「随手发」中开启。两台电脑都需要支持此功能。",
            (false, true) => "对方已开启，确认后即可互发文字。",
            (false, false) => "双方开启后即可发送。仅本次连接有效，任一端关闭或断线后清空。",
        };
        let toggle = if v.open() {
            control(cx, button("chat-close", "结束会话"), Op::Close)
        } else {
            control(cx, primary("chat-open", "开启本次会话"), Op::Open)
        };
        let mut pane = card(dark).child(
            line()
                .child(literal_details(dark, peer.clone(), tr(help)))
                .child(toggle),
        );
        if !v.ready() {
            return pane;
        }
        // Clear only once the runtime accepted the send. A full queue leaves
        // the field in place. Changing either grant retires the old draft.
        let draft = window.use_keyed_state(
            format!("chat-draft-{epoch}-{}", v.draft_revision()),
            cx,
            |window, cx| {
                TextareaState::new(window, cx)
                    .placeholder(tr("输入文字或链接，最多 8 KiB"))
                    .rows(3)
                    .submit_on_enter(false)
            },
        );
        let origin = v.clone();
        let editor = Textarea::new(&draft)
            .aria_label(tr("输入文字或链接，最多 8 KiB"))
            .h(px(76.));
        let send = primary("chat-send", "发送").on_click(cx.listener(move |app, _, _, cx| {
            let live = app.runtime.snapshot();
            if app.page != Page::Chat
                || live.session != epoch
                || !local(&live)
                || !origin.same_draft(&live.chat)
            {
                return;
            }
            let text = draft.read(cx).value().to_string();
            if !chat::valid(&text) {
                app.message = "请输入 8 KiB 以内的有效文字或链接。".to_string();
                cx.notify();
                return;
            }
            app.submit(
                Command::Act(epoch, Action::Chat(origin.action(Op::Post(text)))),
                cx,
            );
        }));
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
                            } else {
                                "仅发送文字，链接不会自动打开。"
                            },
                        )
                        .flex_1(),
                    )
                    .child(if state.settings.send_files {
                        button("chat-file", "选择文件…")
                            .tooltip(tr("通过文件共享直接发送给主设备，独立于文字消息。"))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                let live = app.runtime.snapshot();
                                if app.page == Page::Chat
                                    && live.session == epoch
                                    && local(&live)
                                    && live.chat.ready()
                                    && live.settings.send_files
                                {
                                    app.choose(
                                        Choose::Files(crate::delivery::Recipient::Primary(epoch)),
                                        cx,
                                    );
                                }
                            }))
                    } else {
                        button("chat-file", "文件共享")
                            .on_click(cx.listener(|app, _, _, cx| app.navigate(Page::Files, cx)))
                    })
                    .child(send),
            );
        if v.items.is_empty() {
            return pane;
        }
        let more = window.use_keyed_state(("chat-count", epoch as usize), cx, |_, _| 8usize);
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
                window.use_keyed_state(format!("chat-text-{epoch}-{key}"), cx, |_, _| {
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
                .child(row.child(control(
                    cx,
                    button(("chat-copy", key), "仅复制到本机"),
                    Op::Copy(item.key),
                )))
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
        stack().child(pane).child(list)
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
    use super::preview;
    #[test]
    fn collapse_by_character_and_line_not_utf8_bytes() {
        let s = "录".repeat(80);
        assert!(preview(&s).is_none());
        assert_eq!(preview(&format!("{s}🚀")), Some(s.as_str()));
        assert_eq!(preview("A\nB\nC"), Some("A\nB"));
    }
}
