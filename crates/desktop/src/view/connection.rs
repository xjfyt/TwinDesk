use super::*;
use gpui_kit::component::input::{Input, InputEvent};
use std::time::Duration;

// The small OS marks and the two larger silhouettes on the connected card
// share the same outline. A laptop has a full-width base; a PC has a stand.
pub(super) fn device(dark: bool, laptop: bool, large: bool) -> Div {
    let (width, height, stroke) = if large {
        (88., 55., 3.)
    } else {
        (22., 14., 2.)
    };
    let color = muted(dark);
    div()
        .v_flex()
        .flex_none()
        .items_center()
        .gap(px(if large { 4. } else { 2. }))
        .child(
            div()
                .w(px(width))
                .h(px(height))
                .rounded(px(if large { 6. } else { 3. }))
                .border(px(stroke))
                .border_color(color),
        )
        .child(
            div()
                .rounded_full()
                .bg(color)
                .h(px(stroke))
                .w(px(width * if laptop { 1.23 } else { 0.38 })),
        )
}

impl Desktop {
    pub(super) fn pairing(
        &self,
        dark: bool,
        name: &str,
        code: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = &self.state.settings;
        let mut info = div()
            .v_flex()
            .min_w_0()
            .flex_1()
            .gap(px(2.))
            .child(
                div()
                    .truncate()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("与 {name} 配对")),
            )
            .child(
                div()
                    .h_flex()
                    .gap(px(10.))
                    .child(hint(dark, "配对码"))
                    .child(
                        div()
                            .text_size(px(22.))
                            .line_height(px(30.))
                            .font_weight(FontWeight::BOLD)
                            .font_family(if cfg!(windows) { "Consolas" } else { "Menlo" })
                            .child(code.to_owned()),
                    ),
            )
            .child(hint(dark, "请核对两台电脑上的六位数字，相同才在两端确认。"));
        if p.mouse && p.driven {
            info = info.child(hint(
                dark,
                if self.state.professional.active {
                    "配对后对方可控制本机，包括管理员窗口和 UAC 提示。"
                } else if p.keyboard {
                    "配对后对方可使用键鼠控制本机。"
                } else {
                    "配对后对方可使用鼠标控制本机。"
                },
            ));
        }
        if p.receive_files {
            info = info.child(hint(dark, "配对后对方可发送文件到本机接收目录。"));
        }
        let shown = code.to_owned();
        div()
            .h_flex()
            .flex_none()
            .gap(px(8.))
            .py(px(14.))
            .px(px(16.))
            .rounded(px(12.))
            .border_1()
            .border_color(rgb(if dark { 0xffb340 } else { 0xe8a10c }))
            .bg(rgb(if dark { 0x222226 } else { 0xf8f8fb }))
            .shadow_md()
            .child(info)
            .child(
                button("reject", "拒绝")
                    .on_click(cx.listener(|app, _, _, cx| app.submit(Command::Cancel, cx))),
            )
            .child(primary("confirm", "数字相同").on_click(
                cx.listener(move |app, _, _, cx| app.submit(Command::Confirm(shown.clone()), cx)),
            ))
    }

    fn addresses(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let mut local = line()
            .child(device(dark, !cfg!(windows), false))
            .child(details(
                dark,
                state.name.clone(),
                if state.port == 0 {
                    "这台电脑".to_owned()
                } else {
                    format!("本机地址 · 端口 {}", state.port)
                },
            ));
        if state.port != 0 {
            let mut addresses = div().v_flex().flex_none().gap(px(4.));
            for (i, ip) in state.addresses.iter().enumerate() {
                let addr = if state.port == 47800 {
                    ip.to_string()
                } else {
                    format!("{ip}:{}", state.port)
                };
                addresses = addresses.child(
                    div()
                        .h_flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(
                            div()
                                .font_family(if cfg!(windows) { "Consolas" } else { "Menlo" })
                                .text_size(px(12.))
                                .child(addr.clone()),
                        )
                        .child(
                            button(("copy-address", i), "复制")
                                .tooltip("复制本机连接地址")
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(addr.clone()))
                                }),
                        ),
                );
            }
            local = local.child(addresses);
        }
        let mut panel = card(dark).child(local);
        if state.peer.is_none() && state.code.is_none() {
            // Subscribe for the lifetime of the field on screen. IME confirmation
            // is handled by the input before it emits PressEnter.
            let app = cx.weak_entity();
            window.use_keyed_state(
                "address-submit",
                cx,
                |_, binding: &mut Context<Subscription>| {
                    binding.subscribe(&self.address, move |_, _, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::PressEnter { .. }) {
                            let _ = app.update(cx, |app, cx| {
                                if app.state.port != 0
                                    && app.state.peer.is_none()
                                    && app.state.code.is_none()
                                {
                                    app.connect(cx);
                                }
                            });
                        }
                    })
                },
            );
            panel = panel.child(divider(dark)).child(
                line()
                    .gap(px(8.))
                    .child("按地址连接")
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.address)
                                .small()
                                .aria_label("对方的 IP 地址或 IP:端口"),
                        ),
                    )
                    .child(
                        primary("dial", "连接")
                            .disabled(state.port == 0)
                            .on_click(cx.listener(|app, _, _, cx| app.connect(cx))),
                    )
                    .child(
                        button("cancel", "取消")
                            .disabled(state.port == 0)
                            .tooltip("取消正在进行的连接或配对")
                            .on_click(cx.listener(|app, _, _, cx| app.submit(Command::Cancel, cx))),
                    ),
            );
        }
        panel
    }

    fn nearby(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let busy = window.use_keyed_state("refreshing", cx, |_, _| false);
        let looking = *busy.read(cx);
        let refresh = button("refresh", if looking { "查找中…" } else { "刷新" })
            .disabled(looking || state.port == 0)
            .on_click(cx.listener(move |app, _, _, cx| {
                app.submit(Command::Refresh, cx);
                busy.update(cx, |value, cx| {
                    *value = true;
                    cx.notify();
                });
                let busy = busy.downgrade();
                cx.spawn(async move |_, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(1500))
                        .await;
                    let _ = busy.update(cx, |value, cx| {
                        *value = false;
                        cx.notify();
                    });
                })
                .detach();
            }));
        let mut panel = card(dark).child(row("附近的设备").child(refresh));
        if let Some(reason) = &state.discovery_error {
            panel = panel
                .child(divider(dark))
                .child(line().child(hint(dark, reason.clone())));
        } else if state.nearby.is_empty() {
            panel = panel
                .child(divider(dark))
                .child(line().child(hint(dark, "请在同一网络中的另一台电脑上打开 TwinDesk。")));
        }
        let mut index = 0usize;
        for d in &state.nearby {
            let (os, mac) = match d.platform {
                Platform::Mac => ("macOS", true),
                Platform::Windows => ("Windows", false),
            };
            for &addr in &d.addresses {
                let connect = if d.invited {
                    primary(("connect", index), "接受邀请")
                } else {
                    button(("connect", index), "连接")
                };
                panel = panel.child(divider(dark)).child(
                    line()
                        .child(device(dark, mac, false))
                        .child(details(dark, d.name.clone(), format!("{os} · {addr}")))
                        .child(connect.disabled(state.port == 0).on_click(cx.listener(
                            move |app, _, _, cx| app.submit(Command::Connect(addr), cx),
                        ))),
                );
                index += 1;
            }
        }
        panel
    }

    fn connected(&self, dark: bool, name: &str, cx: &mut Context<Self>) -> Div {
        let host = |label: &str, laptop| {
            div()
                .v_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(8.))
                .child(device(dark, laptop, true))
                .child(
                    div()
                        .max_w_full()
                        .truncate()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(label.to_owned()),
                )
        };
        let status = match self.state.mode {
            Mode::Home => "键鼠在本机",
            Mode::Driving => "正在控制对方",
            Mode::Driven => "由对方控制",
        };
        card(dark)
            .pt(px(20.))
            .pb(px(10.))
            .gap(px(12.))
            .child(
                div()
                    .h_flex()
                    .gap(px(10.))
                    .child(host(&self.state.name, !cfg!(windows)))
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .w_full()
                                    .h(px(3.))
                                    .rounded_full()
                                    .bg(gradient(0x30b94d, ACCENT, 90.)),
                            )
                            .child(hint(dark, "已连接")),
                    )
                    .child(host(name, cfg!(windows))),
            )
            .child(divider(dark))
            .child(hint(dark, self.state.transport.clone()).text_center())
            .child(
                div()
                    .h_flex()
                    .justify_center()
                    .gap(px(12.))
                    .child(hint(dark, status))
                    .child(button("disconnect", "断开连接").on_click(
                        cx.listener(|app, _, _, cx| app.submit(Command::Disconnect, cx)),
                    )),
            )
    }

    pub(super) fn connection(
        &self,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Sections {
        let state = &self.state;
        let mut first = stack().child(self.addresses(dark, window, cx));
        let title = if let Some(name) = &state.peer {
            first = first.child(self.connected(dark, name, cx));
            "当前连接"
        } else {
            if state.code.is_none() {
                first = first.child(self.nearby(dark, window, cx));
            }
            "附近"
        };
        let mut sections = vec![(title, first)];
        if state.port == 0 || state.code.is_some() {
            return sections;
        }
        if let Some(saved) = &state.paired {
            let mut forget = row(if self.forget {
                format!("确认忘记 {}？", saved.name)
            } else {
                saved.name.clone()
            });
            if !self.forget
                && state.peer.is_none()
                && let Some(addr) = saved.address
            {
                forget = forget.child(button("redial", "重新连接").on_click(
                    cx.listener(move |app, _, _, cx| app.submit(Command::Connect(addr), cx)),
                ));
            }
            if self.forget {
                forget = forget.child(button("keep", "取消").on_click(cx.listener(
                    |app, _, _, cx| {
                        app.forget = false;
                        cx.notify();
                    },
                )));
            }
            forget = forget.child(
                button(
                    "forget",
                    if self.forget {
                        "确认移除"
                    } else {
                        "忘记设备"
                    },
                )
                .when(self.forget, |b| b.danger())
                .on_click(cx.listener(|app, _, _, cx| {
                    if app.forget {
                        app.submit(Command::Forget, cx);
                    }
                    app.forget = !app.forget;
                    cx.notify();
                })),
            );
            sections.push(("已配对", card(dark).child(forget)));
        }
        let p = &state.settings;
        let sharing = row("双向键鼠、文件收发与跨屏拖放");
        let sharing = if p.recommended_sharing() {
            sharing.child(hint(dark, "已开启"))
        } else if !p.directory.is_absolute() {
            sharing.child(
                button("go-directory", "选择接收目录…")
                    .disabled(self.saving)
                    .on_click(cx.listener(|app, _, _, cx| app.choose(Choose::Destination, cx))),
            )
        } else {
            sharing.child(
                button("recommended-sharing", "一键开启")
                    .disabled(self.saving)
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.save(Preferences::enable_recommended_sharing, cx)
                    })),
            )
        };
        let helper = row("原生助手").child(hint(
            dark,
            if state.helper_installed {
                "已安装"
            } else {
                "未安装 · 键鼠与跨屏拖放不可用"
            },
        ));
        sections.push(("设置", rows(dark, [sharing, helper])));
        sections
    }
}
