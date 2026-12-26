mod handoff;
mod permissions;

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
        self.capability_toggle(label, field, |v| v.ready, cx)
    }

    pub(super) fn capability_toggle(
        &self,
        label: &'static str,
        field: Flag,
        supported: fn(&device::View) -> bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let epoch = self.state.session;
        let on = (field.get)(&self.state.settings);
        row(label).child(
            Switch::new(label)
                .accessibility_label(tr(label))
                .color(rgb(ACCENT))
                .checked(on)
                .disabled(
                    self.saving
                        || self.state.port == 0
                        || self.state.mode != Mode::Home
                        || (!on && !supported(&self.state.device)),
                )
                .on_click(cx.listener(move |app, enabled: &bool, _, cx| {
                    let current = app.runtime.snapshot();
                    if epoch == app.state.session
                        && current.session == epoch
                        && current.mode == Mode::Home
                        && (!*enabled || supported(&current.device))
                    {
                        app.save(|p| (field.set)(p, *enabled), cx);
                    }
                })),
        )
    }

    pub(super) fn overview(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let v = &state.device;
        let p = &state.settings.device;
        let local = if !device::SUPPORTED {
            String::from("Linux")
        } else if v.ready && p.needs_helper() {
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
        } else if v.rezume {
            tr("已连接 · ReZume 网页接续").into()
        } else if v.notification_ready() {
            tr("已连接 · 通知同步").into()
        } else if state.peer.is_some() {
            tr("已连接 · 等待对方声明可用功能").into()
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
            computers = computers
                .child(hint(dark, i18n::transport(&state.transport)).pb(px(10.)))
                .child(divider(dark))
                .child(diagnostics::network_status(dark, &state.stats).child(
                    button("overview-network", "连接诊断").on_click(cx.listener(
                        |app, _, _, cx| {
                            app.jump_to_section(Page::Diagnostics, "连接诊断", cx);
                        },
                    )),
                ));
        }
        let mut body = stack()
            .child(computers)
            .child(self.sharing_review(dark, window, cx))
            .child(titled("任务接续", self.handoff(dark, window, cx)));
        if !device::SUPPORTED || v.rezume || v.original_notifications || v.notification_only {
            return body;
        }
        if v.ready {
            body = body.child(titled("操作对方电脑", self.quick_actions(dark, window, cx)));
        }
        let grants = rows(
            dark,
            [
                self.device_toggle("共享本机系统、电源和音量", flag!(device.share_status), cx),
                self.device_toggle("允许对方调节本机音量和静音", flag!(device.allow_audio), cx),
                self.device_toggle("允许对方锁屏、息屏和睡眠", flag!(device.allow_power), cx),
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
            .child(self.device_toggle("共享本机网卡地址供对方唤醒", flag!(device.share_wake), cx))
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
