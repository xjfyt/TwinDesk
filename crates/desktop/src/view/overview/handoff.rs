use super::*;
use device::Handoff;
use gpui_kit::component::input::{Input, InputState};

#[derive(Default)]
struct Tools {
    expanded: bool,
    reading: bool,
    status: &'static str,
}

impl Desktop {
    fn can_prepare_link(&self, epoch: u64) -> bool {
        let current = self.runtime.snapshot();
        self.page == Page::Overview
            && self.state.session == epoch
            && current.session == epoch
            && current.mode == Mode::Home
            && !current.alternate_input
            && current.peer.is_some()
            && current.device.peer_links
    }

    pub(super) fn handoff(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let epoch = state.session;
        let v = &state.device;
        let home = state.mode == Mode::Home && !state.alternate_input;
        let mut pane = card(dark).child(self.capability_toggle(
            "允许接收链接",
            flag!(device.receive_links),
            |v| v.ready || v.rezume,
            cx,
        ));
        if state.peer.is_none() || !(v.ready || v.rezume) {
            return pane.child(
                hint(
                    dark,
                    if state.peer.is_none() {
                        "连接主设备后，可发送网页、在线文档和带进度的视频链接。"
                    } else {
                        "对方尚未声明链接接续能力。原版客户端请开启 ReZume。"
                    },
                )
                .pb(px(10.)),
            );
        }
        if !home {
            pane = pane.child(hint(dark, "请先将键鼠切回本机。").pb(px(10.)));
        }
        if v.peer_links {
            let draft = window.use_keyed_state(("handoff", epoch as usize), cx, |window, cx| {
                InputState::new(window, cx).placeholder(tr("粘贴网页、在线文档或带进度的视频链接"))
            });
            let paste = draft.clone();
            let tools = window.use_keyed_state(("handoff-tools", epoch as usize), cx, |_, _| {
                Tools::default()
            });
            let busy = tools.read(cx).reading;
            let extra = self.handoff_tools(draft.clone(), tools.clone(), dark, window, cx);
            let paste_tools = tools.clone();
            pane = pane.child(
                line()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&draft).small().cleanable(true)),
                    )
                    .child(
                        button("paste-link", "从剪贴板填入")
                            .disabled(!home || busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                if !app.can_prepare_link(epoch) {
                                    return;
                                }
                                if let Some(url) = cx
                                    .read_from_clipboard()
                                    .and_then(|item| item.text())
                                    .and_then(|text| device::web_link(&text))
                                {
                                    paste.update(cx, |input, cx| input.set_value(url, window, cx));
                                    paste_tools.update(cx, |s, _| s.status = "");
                                    app.message.clear();
                                } else {
                                    app.message =
                                        "剪贴板中需要一条完整的 HTTP 或 HTTPS 链接".into();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        primary("send-link", "发送链接")
                            .disabled(!home || busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                if !app.can_prepare_link(epoch) {
                                    return;
                                }
                                let Some(url) = device::web_link(&draft.read(cx).value()) else {
                                    app.message = "请使用有效的 HTTP 或 HTTPS 链接".into();
                                    cx.notify();
                                    return;
                                };
                                app.action(Action::Handoff(Handoff::Send(url)), cx);
                                if app.message.is_empty() {
                                    draft.update(cx, |input, cx| input.set_value("", window, cx));
                                    tools.update(cx, |s, _| s.status = "");
                                }
                            })),
                    ),
            );
            pane = pane.child(extra);
            if v.link_sent_at.is_some() {
                pane = pane.child(hint(dark, "链接已发送").pb(px(10.)));
            }
        } else {
            pane = pane.child(
                hint(
                    dark,
                    if v.rezume {
                        "请让对方在 ReZume 中开启接收网页。"
                    } else {
                        "请让对方开启「允许接收链接」。"
                    },
                )
                .pb(px(10.)),
            );
        }
        if !state.settings.device.receive_links {
            return pane;
        }
        let Some(latest) = v.links.first() else {
            return pane;
        };
        let through = latest.id;
        pane =
            pane.child(divider(dark)).child(
                line()
                    .child(hint(dark, "待打开 · 保留 10 分钟，断开即清空").flex_1())
                    .child(button("clear-links", "全部忽略").disabled(!home).on_click(
                        cx.listener(move |app, _, _, cx| {
                            if app.state.session == epoch && app.state.mode == Mode::Home {
                                app.action(Action::Handoff(Handoff::ClearThrough(through)), cx);
                            }
                        }),
                    )),
            );
        for link in &v.links {
            let id = link.id;
            let url = link.url.clone();
            let host = url.split('/').nth(2).unwrap_or_default().to_owned();
            pane = pane
                .child(divider(dark))
                .child(
                    line()
                        .child(div().flex_1().min_w_0().truncate().child(host))
                        .child(
                            button(("drop-link", id as usize), "忽略")
                                .disabled(!home)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if app.state.session == epoch && app.state.mode == Mode::Home {
                                        app.action(Action::Handoff(Handoff::Dismiss(id)), cx);
                                    }
                                })),
                        )
                        .child(
                            button(("open-link", id as usize), "在浏览器打开")
                                .disabled(!home)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    let current = app.runtime.snapshot();
                                    if current.session == epoch
                                        && current.mode == Mode::Home
                                        && !current.alternate_input
                                        && current.peer.is_some()
                                        && current.settings.device.receive_links
                                        && current
                                            .device
                                            .links
                                            .iter()
                                            .any(|l| l.id == id && l.current())
                                    {
                                        cx.open_url(&url);
                                        app.action(Action::Handoff(Handoff::Dismiss(id)), cx);
                                    }
                                })),
                        ),
                )
                .child(literal_hint(dark, link.url.clone()).pb(px(10.)));
        }
        pane
    }

    fn handoff_tools(
        &self,
        draft: Entity<InputState>,
        tools: Entity<Tools>,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let epoch = self.state.session;
        let home = self.state.mode == Mode::Home && !self.state.alternate_input;
        let expanded = tools.read(cx).expanded;
        let busy = tools.read(cx).reading;
        let status = tools.read(cx).status;
        let toggle = tools.clone();
        let mut panel = div().v_flex().gap(px(6.)).pb(px(10.)).child(
            div()
                .h_flex()
                .gap(px(8.))
                .child(
                    button(
                        "link-tools",
                        if expanded {
                            "收起工具"
                        } else {
                            "读取标签页与设置视频进度"
                        },
                    )
                    .ghost()
                    .disabled(!home || busy)
                    .on_click(move |_, _, cx| {
                        toggle.update(cx, |tools, cx| {
                            tools.expanded = !expanded;
                            tools.status = "";
                            cx.notify();
                        })
                    }),
                )
                .child(hint(dark, status).flex_1().min_w_0()),
        );
        if !expanded {
            return panel;
        }
        let mut choices = div().h_flex().gap(px(6.)).flex_wrap();
        for &browser in device::BROWSERS {
            let tools = tools.clone();
            let draft = draft.clone();
            choices = choices.child(
                button(browser.name(), browser.name())
                    .disabled(!home || busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if !app.can_prepare_link(epoch) || tools.read(cx).reading {
                            return;
                        }
                        if !draft.read(cx).value().is_empty() {
                            tools.update(cx, |s, cx| {
                                s.status = "请先清空链接，再读取标签页。";
                                cx.notify();
                            });
                            return;
                        }
                        tools.update(cx, |s, cx| {
                            s.reading = true;
                            s.status = "正在读取标签页…";
                            cx.notify();
                        });
                        let tools = tools.clone();
                        let draft = draft.clone();
                        let task = cx
                            .background_executor()
                            .spawn(async move { browser.current_url() });
                        cx.spawn_in(window, async move |this, cx| {
                            let result = task.await;
                            let _ = this.update_in(cx, |app, window, cx| {
                                let valid = app.can_prepare_link(epoch);
                                let status = if !valid || !draft.read(cx).value().is_empty() {
                                    "页面或链接已变化，未填入。"
                                } else if let Some(url) = result {
                                    draft.update(cx, |input, cx| input.set_value(url, window, cx));
                                    "已填入，请核对地址后发送。"
                                } else {
                                    "读取失败，请检查浏览器和权限，或粘贴链接。"
                                };
                                tools.update(cx, |s, cx| {
                                    s.reading = false;
                                    s.status = status;
                                    cx.notify();
                                });
                                cx.notify();
                            });
                        })
                        .detach();
                    })),
            );
        }
        let time = window.use_keyed_state(("video-position", epoch as usize), cx, |window, cx| {
            InputState::new(window, cx).placeholder("01:30")
        });
        panel = panel
            .child(hint(
                dark,
                "点击浏览器名称，仅读取一次当前标签的地址。请核对窗口和隐私标签。",
            ))
            .child(choices)
            .child(
                div()
                    .h_flex()
                    .gap(px(8.))
                    .child(hint(dark, "视频进度").flex_1())
                    .child(
                        div()
                            .w(px(100.))
                            .child(Input::new(&time).small().cleanable(true)),
                    )
                    .child(
                        button("video-position-apply", "写入链接")
                            .disabled(!home || busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                if !app.can_prepare_link(epoch) || tools.read(cx).reading {
                                    return;
                                }
                                let status = if let Some(url) = device::video_at(
                                    &draft.read(cx).value(),
                                    &time.read(cx).value(),
                                ) {
                                    draft.update(cx, |input, cx| input.set_value(url, window, cx));
                                    "已填入，请核对地址后发送。"
                                } else {
                                    "请检查视频地址和播放时间。"
                                };
                                tools.update(cx, |s, cx| {
                                    s.status = status;
                                    cx.notify();
                                });
                            })),
                    ),
            )
            .child(hint(
                dark,
                "输入秒数、分:秒或时:分:秒，支持哔哩哔哩、YouTube、Vimeo 等。",
            ));
        panel
    }
}
