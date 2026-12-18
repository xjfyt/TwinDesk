use super::*;
use twindesk_runtime::outbox::{Edit, all_files};

const PAGE: usize = 8;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutboxSelection {
    page: usize,
    mask: u64,
    confirming: bool,
}

fn editable(state: &twindesk_runtime::View) -> bool {
    state.paired.is_some()
        && state.port != 0
        && state.mode == Mode::Home
        && !state.alternate_input
        && state.code.is_none()
        && !state.outbox.busy()
}

impl Desktop {
    fn outbox_header(&self, dark: bool, text: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let box_ = &state.outbox;
        let revision = box_.revision;
        let ready = editable(state);
        let peer = state
            .paired
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let mut head = line()
            .child(dot(
                if state.peer.is_some() {
                    good(dark)
                } else {
                    muted(dark)
                },
                7.,
            ))
            .child(div().min_w_0().flex_1().truncate().child(peer))
            .child(hint(
                dark,
                if box_.busy() {
                    "正在处理…"
                } else if cfg!(any(windows, target_os = "macos")) {
                    "本机加密保存"
                } else {
                    "仅本次运行"
                },
            ));
        if box_.unreadable {
            let confirm = self.discard_outbox == Some(revision);
            head = head
                .child(
                    button("retry-outbox", "重试")
                        .disabled(!ready)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.submit(Command::Outbox(revision, Edit::Retry), cx)
                        })),
                )
                .child(
                    button(
                        "reset-outbox",
                        if confirm {
                            "确认清除文件清单与草稿"
                        } else {
                            "清除待发箱…"
                        },
                    )
                    .disabled(!ready)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if confirm && app.discard_outbox == Some(revision) {
                            app.discard_outbox = None;
                            app.submit(Command::Outbox(revision, Edit::DiscardUnreadable), cx)
                        } else {
                            app.discard_outbox = Some(revision);
                            cx.notify();
                        }
                    })),
                );
        } else if text {
            head = head.child(
                button("save-draft", "保存上方文字")
                    .disabled(!ready)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        let text = app.draft.read(cx).value();
                        if text.len() > 16 * 1024 || text.trim().is_empty() {
                            app.message = "请输入非空文字，最多 16 KiB".into();
                            cx.notify();
                            return;
                        }
                        app.submit(
                            Command::Outbox(revision, Edit::AddText(text.to_string())),
                            cx,
                        )
                    })),
            );
        } else {
            head = head.child(
                button("save-shelf", "添加暂存架内容")
                    .disabled(!ready || self.shelf.is_empty())
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.submit(
                            Command::Outbox(revision, Edit::AddFiles(app.shelf.clone())),
                            cx,
                        )
                    })),
            );
        }
        card(dark)
            .pb(px(10.))
            .child(head)
            .when_some(box_.error, |el, msg| el.child(note(msg, true)))
    }

    pub(super) fn text_outbox(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        if self.state.paired.is_none() {
            return div();
        }
        let outbox = &self.state.outbox;
        let revision = outbox.revision;
        let ready = editable(&self.state);
        let mut body = self.outbox_header(dark, true, cx).child(hint(
            dark,
            "最多 8 条。载入后可编辑，重连时不会自动写入剪贴板。",
        ));
        for (i, text) in outbox.items.texts.iter().enumerate() {
            let preview: String = text
                .chars()
                .take(90)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            body = body.child(divider(dark)).child(
                line()
                    .child(div().flex_1().min_w_0().truncate().child(preview))
                    .child(button(("load-draft", i), "载入").disabled(!ready).on_click(
                        cx.listener(move |app, _, window, cx| {
                            let current = app.runtime.snapshot();
                            if !editable(&current) || current.outbox.revision != revision {
                                return;
                            }
                            if !app.draft.read(cx).value().is_empty() {
                                app.message = "请先清空上方输入框，以免覆盖正在编辑的文字".into();
                                cx.notify();
                                return;
                            }
                            if let Some(value) = current.outbox.items.texts.get(i) {
                                app.draft.update(cx, |input, cx| {
                                    input.set_value(value.clone(), window, cx)
                                });
                                app.message.clear();
                                cx.notify();
                            }
                        }),
                    ))
                    .child(
                        button(("remove-draft", i), "移除")
                            .disabled(!ready)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.submit(Command::Outbox(revision, Edit::RemoveText(i)), cx)
                            })),
                    ),
            );
        }
        titled("离线草稿", body)
    }

    fn send_outbox(&mut self, session: u64, revision: u64, selected: u64, cx: &mut Context<Self>) {
        let current = self.runtime.snapshot();
        if !editable(&current)
            || current.peer.is_none()
            || current.session != session
            || self.state.session != session
            || current.outbox.revision != revision
            || !current.settings.send_files
            || current.sending
        {
            self.message = "连接已改变，请核对接收设备后再发送".into();
            cx.notify();
            return;
        }
        let paths = &current.outbox.items.paths;
        if selected != 0 && selected & !all_files(paths.len()) == 0 {
            let chosen = paths
                .iter()
                .enumerate()
                .filter(|(index, _)| selected & (1u64 << index) != 0)
                .map(|(_, path)| path.clone())
                .collect();
            self.send(chosen, cx);
        }
    }

    pub(super) fn file_outbox(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let revision = state.outbox.revision;
        let session = state.session;
        let paths = &state.outbox.items.paths;
        let ready = editable(state);
        let mut body = self.outbox_header(dark, false, cx).child(hint(
            dark,
            "仅保存路径。重连后请核对原件再发送，确认收到后可移除。",
        ));
        let disabled =
            !ready || state.peer.is_none() || !state.settings.send_files || state.sending;
        body = body.child(
            div()
                .id("outbox-drop")
                .mt(px(10.))
                .py(px(14.))
                .rounded(px(8.))
                .border_dashed()
                .border_1()
                .border_color(muted(dark).alpha(0.4))
                .flex()
                .justify_center()
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    if ready {
                        style.bg(rgba(0x0a84ff22)).border_color(rgb(ACCENT))
                    } else {
                        style
                    }
                })
                .on_drop(cx.listener(move |app, paths: &ExternalPaths, _, cx| {
                    if ready {
                        if paths.paths().len() > 64 {
                            app.message = "待发箱最多 64 项，请检查路径或分批添加".into();
                            cx.notify();
                            return;
                        }
                        app.submit(
                            Command::Outbox(revision, Edit::AddFiles(paths.paths().to_vec())),
                            cx,
                        )
                    }
                }))
                .child(hint(dark, "拖到这里加入待发箱，或从暂存架添加")),
        );
        let selection = self.outbox_selection;
        let selected = selection.mask;
        let total = paths.len();
        let pages = total.div_ceil(PAGE);
        let page = selection.page.min(pages.saturating_sub(1));
        if total > 0 {
            let all = all_files(total);
            let label = if selected == 0 {
                tr("全部发给主设备").to_owned()
            } else {
                format!("{} ({})", tr("发送所选"), selected.count_ones())
            };
            body = body.child(
                line()
                    .gap(px(6.))
                    .flex_wrap()
                    .child(literal_hint(dark, format!("{total} / 64")))
                    .child(
                        button(
                            "outbox-all",
                            if selected == all {
                                "取消全选"
                            } else {
                                "全选"
                            },
                        )
                        .disabled(!ready)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.outbox_selection.mask = if selected == all { 0 } else { all };
                            app.outbox_selection.confirming = false;
                            cx.notify();
                        })),
                    )
                    .when(selected != 0, |el| {
                        el.child(
                            button(
                                "outbox-remove-selection",
                                if selection.confirming {
                                    "确认移除"
                                } else {
                                    "移除所选"
                                },
                            )
                            .when(selection.confirming, |b| b.danger())
                            .disabled(!ready)
                            .on_click(cx.listener(
                                move |app, _, _, cx| {
                                    if selection != app.outbox_selection
                                        || app.state.outbox.revision != revision
                                    {
                                        return;
                                    }
                                    if selection.confirming {
                                        app.outbox_selection.confirming = false;
                                        app.submit(
                                            Command::Outbox(revision, Edit::RemoveFiles(selected)),
                                            cx,
                                        );
                                    } else {
                                        app.outbox_selection.confirming = true;
                                        cx.notify();
                                    }
                                },
                            )),
                        )
                    })
                    .child(div().flex_1())
                    .when(state.peer.is_none(), |el| {
                        el.child(button("outbox-connect", "前往连接").on_click(
                            cx.listener(|app, _, _, cx| app.navigate(Page::Connection, cx)),
                        ))
                    })
                    .child(
                        primary("send-outbox", label)
                            .disabled(disabled || selection.confirming)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if selection == app.outbox_selection {
                                    app.send_outbox(
                                        session,
                                        revision,
                                        if selected == 0 { all } else { selected },
                                        cx,
                                    );
                                }
                            })),
                    ),
            );
            if pages > 1 {
                body = body.child(
                    line()
                        .justify_center()
                        .child(
                            button("previous-outbox", "上一页")
                                .disabled(page == 0 || !ready)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.outbox_selection.page = page.saturating_sub(1);
                                    app.outbox_selection.confirming = false;
                                    cx.notify();
                                })),
                        )
                        .child(literal_hint(dark, format!("{} / {pages}", page + 1)))
                        .child(
                            button("next-outbox", "下一页")
                                .disabled(page + 1 >= pages || !ready)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.outbox_selection.page = (page + 1).min(pages - 1);
                                    app.outbox_selection.confirming = false;
                                    cx.notify();
                                })),
                        ),
                );
            }
        }
        for (i, path) in paths.iter().enumerate().skip(page * PAGE).take(PAGE) {
            let bit = 1u64 << i;
            let checked = selected & bit != 0;
            body = body.child(divider(dark)).child(
                line()
                    .gap(px(8.))
                    .child(
                        button(("select-outbox", i), if checked { "已选" } else { "选择" })
                            .aria_selected(checked)
                            .when(checked, |b| b.primary())
                            .disabled(!ready)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if app.state.outbox.revision == revision {
                                    app.outbox_selection.mask ^= bit;
                                    app.outbox_selection.confirming = false;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div().truncate().child(
                                    path.file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy()
                                        .into_owned(),
                                ),
                            )
                            .child(literal_hint(dark, path.display().to_string()).truncate()),
                    )
                    .child(
                        button(("send-outbox-one", i), "发送")
                            .disabled(disabled)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.send_outbox(session, revision, bit, cx)
                            })),
                    )
                    .child(
                        button(("remove-outbox", i), "移除")
                            .disabled(!ready)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.submit(Command::Outbox(revision, Edit::RemoveFiles(bit)), cx)
                            })),
                    ),
            );
        }
        titled("离线待发箱", body)
    }
}
