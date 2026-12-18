use super::*;
use twindesk_runtime::device::{self, Action as Quick, Status};

fn facts(s: Status) -> String {
    let mut parts = vec![if s.windows { "Windows" } else { "macOS" }.to_owned()];
    parts.push(
        tr(match (s.plugged, s.charging) {
            (_, Some(true)) => "充电中",
            (Some(true), _) => "外接电源",
            (Some(false), _) => "电池供电",
            _ => "电源未知",
        })
        .into(),
    );
    if let Some(n) = s.battery {
        parts.push(format!("{n}%"));
    }
    parts.push(match (s.volume, s.muted) {
        (Some(n), Some(true)) => format!("{} ({n}%)", tr("静音")),
        (_, Some(true)) => tr("静音").into(),
        (Some(n), _) => format!("{} {n}%", tr("音量")),
        _ => tr("音量不可用").into(),
    });
    parts.join(" · ")
}

impl Desktop {
    // A stale render or remote input driving this window cannot grant access.
    pub(super) fn device_toggle(
        &self,
        label: &'static str,
        field: Flag,
        cx: &mut Context<Self>,
    ) -> Div {
        let epoch = self.state.session;
        let on = *field(&mut self.state.settings.clone());
        row(label).child(
            Switch::new(label)
                .accessibility_label(tr(label))
                .color(rgb(ACCENT))
                .checked(on)
                .disabled(
                    self.saving
                        || self.state.port == 0
                        || self.state.mode != Mode::Home
                        || (!on && !self.state.device.ready),
                )
                .on_click(cx.listener(move |app, enabled: &bool, _, cx| {
                    if epoch == app.state.session
                        && app.state.mode == Mode::Home
                        && (!*enabled || app.state.device.ready)
                    {
                        app.save(|p| *field(p) = *enabled, cx);
                    }
                })),
        )
    }

    fn handoff(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        use gpui_kit::component::input::{Input, InputState};
        let state = &self.state;
        let epoch = state.session;
        let draft = window.use_keyed_state(("handoff", epoch as usize), cx, |window, cx| {
            InputState::new(window, cx).placeholder(tr("粘贴网页、在线文档或带进度的视频链接"))
        });
        let mut pane = card(dark)
            .child(self.device_toggle("允许接收链接", |p| &mut p.device.receive_links, cx))
            .child(
                line()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&draft).small().cleanable(true)),
                    )
                    .child(
                        button("send-link", "发送链接")
                            .disabled(!state.device.peer_links || state.mode != Mode::Home)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                let current = app.runtime.snapshot();
                                if current.session != epoch
                                    || current.mode != Mode::Home
                                    || !current.device.peer_links
                                {
                                    return;
                                }
                                let Some(url) = device::web_link(&draft.read(cx).value()) else {
                                    app.message = "请使用有效的 HTTP 或 HTTPS 链接".into();
                                    cx.notify();
                                    return;
                                };
                                app.action(Action::Handoff(Some(url)), cx);
                                draft.update(cx, |input, cx| input.set_value("", window, cx));
                            })),
                    ),
            );
        if !state.device.peer_links {
            pane = pane.child(hint(dark, "请让对方开启「允许接收链接」。"));
        } else if !state.device.link_status.is_empty() {
            pane = pane.child(hint(dark, state.device.link_status));
        }
        if let Some(url) = state.device.link.clone() {
            let host = url.split('/').nth(2).unwrap_or_default().to_owned();
            pane = pane
                .child(divider(dark))
                .child(literal_hint(dark, url.clone()))
                .child(
                    line()
                        .child(div().flex_1().min_w_0().truncate().child(host))
                        .child(button("drop-link", "忽略").on_click(cx.listener(
                            move |app, _, _, cx| {
                                if app.state.session == epoch {
                                    app.action(Action::Handoff(None), cx);
                                }
                            },
                        )))
                        .child(
                            button("open-link", "在浏览器打开")
                                .disabled(state.mode != Mode::Home)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    let current = app.runtime.snapshot();
                                    if current.mode == Mode::Home
                                        && current.session == epoch
                                        && current.device.link.as_ref() == Some(&url)
                                        && current.settings.device.receive_links
                                        && current.peer.is_some()
                                    {
                                        cx.open_url(&url);
                                        app.action(Action::Handoff(None), cx);
                                    }
                                })),
                        ),
                );
        }
        pane
    }

    pub(super) fn overview(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let v = &state.device;
        let p = &state.settings.device;
        if !device::SUPPORTED {
            return stack().child(note("设备功能仅支持 macOS 和 Windows 桌面版。", true));
        }
        let local = if v.ready && p.needs_helper() {
            facts(v.local)
        } else {
            let snapshot = window.use_keyed_state("local-device", cx, |_, cx| {
                cx.spawn(async move |this, cx| {
                    loop {
                        let status = cx
                            .background_executor()
                            .spawn(async { device::probe() })
                            .await;
                        if this
                            .update(cx, |s, cx| {
                                *s = Some(status);
                                cx.notify();
                            })
                            .is_err()
                        {
                            return;
                        }
                        cx.background_executor()
                            .timer(Duration::from_secs(15))
                            .await;
                        if this.upgrade().is_none() {
                            return;
                        }
                    }
                })
                .detach();
                None::<Status>
            });
            snapshot
                .read(cx)
                .map(facts)
                .unwrap_or_else(|| tr("读取本机状态…").into())
        };
        let peer_name = state
            .peer
            .as_deref()
            .or_else(|| state.paired.as_ref().map(|p| p.name.as_str()));
        let remote = if let Some(s) = v.remote {
            facts(s)
        } else if v.status_disabled {
            tr("已连接 · 对方已关闭状态共享").into()
        } else if v.status_received {
            tr("已连接 · 暂时无法读取对方状态").into()
        } else if v.ready {
            tr("已连接 · 正在读取对方状态…").into()
        } else if state.peer.is_some() {
            tr("等待桌面响应 · 登录节点和旧版不支持").into()
        } else if peer_name.is_some() {
            tr("未连接").into()
        } else {
            tr("请先连接另一台电脑").into()
        };
        let peer = line()
            .child(dot(
                if state.peer.is_some() {
                    good(dark)
                } else {
                    muted(dark)
                },
                7.,
            ))
            .child(literal_details(
                dark,
                peer_name.unwrap_or(tr("对方")).to_owned(),
                remote,
            ))
            .child(
                button(
                    "device-connection",
                    if state.peer.is_some() {
                        "连接设置"
                    } else {
                        "连接"
                    },
                )
                .on_click(cx.listener(|app, _, _, cx| app.navigate(Page::Connection, cx))),
            );
        let mut computers = card(dark)
            .child(
                line()
                    .child(dot(good(dark), 7.))
                    .child(literal_details(dark, state.name.clone(), local))
                    .child(hint(dark, "本机")),
            )
            .child(divider(dark))
            .child(peer);
        if state.peer.is_some() {
            let mut link = i18n::transport(&state.transport);
            if let Some(ms) = state.stats.rtt_ms {
                link.push_str(&format!(" · {ms} ms"));
            }
            computers = computers.child(hint(dark, link).pb(px(10.)));
        }
        let mut body = stack()
            .child(computers)
            .child(titled("任务接续", self.handoff(dark, window, cx)));
        if v.ready {
            body = body.child(titled("操作对方电脑", self.quick_actions(dark, window, cx)));
        }
        let grants = rows(
            dark,
            [
                self.device_toggle(
                    "共享本机系统、电源和音量",
                    |p| &mut p.device.share_status,
                    cx,
                ),
                self.device_toggle(
                    "允许对方调节本机音量和静音",
                    |p| &mut p.device.allow_audio,
                    cx,
                ),
                self.device_toggle(
                    "允许对方锁屏、息屏和睡眠",
                    |p| &mut p.device.allow_power,
                    cx,
                ),
            ],
        );
        body = body.child(titled("本机授权", grants));
        if !state.helper_installed || (v.ready && p.needs_helper() && !v.helper) {
            body = body.child(hint(dark, "本机助手尚未就绪，音量和快捷操作可能不可用。"));
        }
        if state.mode != Mode::Home {
            body = body.child(hint(dark, "请先将键鼠切回本机。"));
        }
        let epoch = state.session;
        let mut wake = card(dark)
            .child(self.device_toggle(
                "共享本机网卡地址供对方唤醒",
                |p| &mut p.device.share_wake,
                cx,
            ))
            .child(divider(dark));
        let saved = !p.wake_addresses.is_empty();
        let mut target = row(if saved {
            "已保存对方网卡地址"
        } else {
            "尚未保存唤醒地址"
        });
        if !v.wake_addresses.is_empty() && v.wake_addresses != p.wake_addresses {
            target = target.child(
                button(
                    "save-wake",
                    if saved {
                        "更新地址"
                    } else {
                        "保存地址"
                    },
                )
                .disabled(self.saving || state.mode != Mode::Home)
                .on_click(cx.listener(move |app, _, _, cx| {
                    if epoch == app.state.session
                        && app.state.mode == Mode::Home
                        && app.state.device.ready
                    {
                        let macs = app.state.device.wake_addresses.clone();
                        app.save(|p| p.device.wake_addresses = macs, cx);
                    }
                })),
            );
        }
        if saved {
            target = target.child(
                button("forget-wake", "移除")
                    .disabled(self.saving)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if epoch == app.state.session {
                            app.save(|p| p.device.wake_addresses.clear(), cx);
                        }
                    })),
            );
            if state.peer.is_none() && state.paired.is_some() {
                let result = window.use_keyed_state("wake-result", cx, |_, _| "");
                let text = *result.read(cx);
                if !text.is_empty() {
                    wake = wake.child(hint(dark, text).pt(px(8.)));
                }
                target = target.child(
                    primary("wake", "唤醒")
                        .disabled(self.saving || text == "正在发送…")
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if epoch != app.state.session
                                || app.state.peer.is_some()
                                || app.state.paired.is_none()
                            {
                                return;
                            }
                            let macs = app.state.settings.device.wake_addresses.clone();
                            result.update(cx, |s, cx| {
                                *s = "正在发送…";
                                cx.notify();
                            });
                            let result = result.downgrade();
                            cx.spawn(async move |_, cx| {
                                let ok = cx
                                    .background_executor()
                                    .spawn(async move { device::wake(&macs).is_ok() })
                                    .await;
                                let _ = result.update(cx, |s, cx| {
                                    *s = if ok {
                                        "已发送广播，等待设备上线。"
                                    } else {
                                        "无法发送广播，请检查本机网络。"
                                    };
                                    cx.notify();
                                });
                            })
                            .detach();
                        })),
                );
            }
        }
        wake = wake.child(target)
            .child(hint(dark, "连接时让对方共享网卡地址，在这里保存。断开后可向本地网络广播唤醒包。需对方硬件和系统已开启网络唤醒。").pb(px(10.)));
        if v.no_adapter {
            wake = wake.child(hint(dark, "本机未找到可共享的活动网卡。").pb(px(10.)));
        }
        body.child(titled("网络唤醒", wake))
    }

    fn quick_actions(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let v = &self.state.device;
        let epoch = self.state.session;
        let busy = v.pending || self.state.mode != Mode::Home;
        let mut audio = row("音量");
        let muted = v.remote.and_then(|s| s.muted);
        let mut panel = card(dark);
        for (label, action) in [
            ("−5%", Quick::Quieter),
            ("+5%", Quick::Louder),
            ("静音", Quick::Mute),
            ("取消静音", Quick::Unmute),
        ] {
            if matches!(
                (muted, action),
                (Some(true), Quick::Mute) | (Some(false), Quick::Unmute)
            ) {
                continue;
            }
            audio = audio.child(
                button(label, label)
                    .disabled(busy || !v.can_audio)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if app.state.mode == Mode::Home && epoch == app.state.session {
                            app.action(Action::Device(action), cx);
                        }
                    })),
            );
        }
        let confirm =
            window.use_keyed_state(("power-action", epoch as usize), cx, |_, _| None::<Quick>);
        let pending = *confirm.read(cx);
        let mut power = row("屏幕与电源");
        for (label, action) in [
            ("息屏", Quick::ScreenOff),
            ("锁屏", Quick::Lock),
            ("睡眠", Quick::Sleep),
        ] {
            let confirm = confirm.clone();
            let selected = pending == Some(action);
            power = power.child(
                button(
                    label,
                    if selected && self.state.settings.language == 1 {
                        format!("Confirm {}", tr(label))
                    } else if selected {
                        format!("确认{label}")
                    } else {
                        label.to_owned()
                    },
                )
                .disabled(busy || !v.can_power)
                .on_click(cx.listener(move |app, _, _, cx| {
                    if app.state.mode == Mode::Home
                        && app.state.session == epoch
                        && app.state.device.can_power
                    {
                        confirm.update(cx, |s, cx| {
                            *s = (!selected).then_some(action);
                            cx.notify();
                        });
                        if selected {
                            app.action(Action::Device(action), cx);
                        }
                    }
                })),
            );
        }
        panel = panel.child(audio).child(divider(dark)).child(power);
        if pending.is_some() {
            panel = panel.child(
                line()
                    .child(hint(dark, "再次点击确认操作。睡眠可能中断连接。").flex_1())
                    .child(button("cancel-power", "取消").on_click(move |_, _, cx| {
                        confirm.update(cx, |s, cx| {
                            *s = None;
                            cx.notify();
                        });
                    })),
            );
        }
        if !v.can_audio || !v.can_power {
            panel = panel.child(hint(dark, "不可用的操作需要对方授权并启动系统助手。").pb(px(10.)));
        }
        if !v.result.is_empty() {
            panel = panel.child(hint(dark, v.result).pb(px(10.)));
        }
        panel
    }
}
