mod quiet;

use super::*;
use twindesk_runtime::device;

impl Desktop {
    pub(super) fn notifications(
        &self,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.state;
        let p = &state.settings.device;
        let v = &state.device;
        let original = v.original_notifications
            || (!v.notification_ready() && p.receive_original_notifications);
        let can_send = v.can_send_notifications()
            || (!v.notification_ready() && device::SUPPORTED && !original);
        let can_receive = v.can_receive_notifications() || !v.notification_ready();
        let receiving = can_receive
            && if original {
                p.receive_original_notifications
            } else {
                p.receive_notifications
            };
        let mut directions = div().h_flex().w_full().gap(px(14.));
        let mut options = Vec::new();
        if can_send {
            directions = directions.child(self.sharing_direction(
                dark,
                true,
                self.capability_toggle(
                    "发送本机的新通知",
                    flag!(device.send_notifications),
                    device::View::can_send_notifications,
                    cx,
                ),
            ));
            options.push(self.capability_toggle(
                "发送通知预览",
                flag!(device.send_preview),
                device::View::can_send_notifications,
                cx,
            ));
        }
        if can_receive {
            let receive = if original {
                self.capability_toggle(
                    "接收原版客户端的通知",
                    flag!(device.receive_original_notifications),
                    |v| v.original_notifications,
                    cx,
                )
            } else {
                self.capability_toggle(
                    "接收对方的新通知",
                    flag!(device.receive_notifications),
                    |v| !v.original_notifications && v.can_receive_notifications(),
                    cx,
                )
            };
            directions = directions.child(self.sharing_direction(dark, false, receive));
            options.push(if original {
                self.capability_toggle(
                    "显示原版通知预览",
                    flag!(device.receive_original_preview),
                    |v| v.original_notifications,
                    cx,
                )
            } else {
                self.capability_toggle(
                    "显示对方的通知预览",
                    flag!(device.receive_preview),
                    |v| !v.original_notifications && v.can_receive_notifications(),
                    cx,
                )
            });
            options.push(self.capability_toggle(
                "只接收优先应用",
                flag!(device.priority_only),
                device::View::can_receive_notifications,
                cx,
            ));
            if device::SUPPORTED && !original {
                options.push(self.device_toggle("勿扰 · 仅在这里显示", flag!(device.quiet), cx));
            }
        }
        let mut body = stack().child(directions).child(rows(dark, options));
        if can_receive && device::SUPPORTED && !original {
            body = body.child(self.quiet_hours(dark, window, cx));
        }
        if original {
            body = body.child(note("原版客户端可能发送所有通知正文。请先在对方设备排除敏感应用。这里只显示已选应用的新通知，不发送本机通知。", true));
        } else {
            body = body.child(hint(dark,
                "双方都选中同一应用后才同步。双方开启预览后，标题和正文可能含验证码，最多显示 180 个字符。"));
        }
        if !v.notification_ready() {
            body = body.child(note(
                if state.peer.is_none() {
                    "连接要授权的设备后即可开启同步。"
                } else {
                    "等待对方声明通知同步能力。"
                },
                false,
            ));
        } else if state.mode != Mode::Home {
            body = body.child(hint(dark, "将键鼠切回本机后才能更改授权。"));
        }
        if can_send && p.send_notifications {
            let status = if state.presentation_until.is_some() {
                "演示勿扰期间暂停通知发送。"
            } else if !v.notification_ready() {
                "连接后开始监听。"
            } else if !state.helper_installed {
                "未安装系统助手，无法读取通知。"
            } else if v.readable == Some(false) {
                if cfg!(target_os = "macos") {
                    "无法读取通知中心。请检查「系统设置 → 隐私与安全性 → 完全磁盘访问权限」并重新连接。"
                } else {
                    "无法读取 Windows 通知列表，请检查当前用户权限并重新连接。"
                }
            } else if v.readable.is_none() {
                "系统助手尚未确认通知访问权限。"
            } else if !v.peer_receives {
                "正在监听。请在对方电脑上开启接收。"
            } else {
                "正在监听。应用收到新通知后会出现在下面，勾选才会向对方提供应用标识。"
            };
            body = body.child(titled(
                "本机发送",
                self.notification_apps(true, dark, cx)
                    .child(hint(dark, status).py(px(10.))),
            ));
        } else if can_send && cfg!(target_os = "macos") {
            body = body.child(hint(
                dark,
                "发送时，系统助手需要完全磁盘访问权限来只读查询通知中心。仅接收无需此权限。",
            ));
        } else if can_send {
            body = body.child(hint(
                dark,
                "发送时，系统助手只读查询当前用户的 Windows 通知列表。",
            ));
        }
        if receiving {
            body = body.child(titled(
                "本机接收",
                self.notification_apps(false, dark, cx).child(
                    hint(
                        dark,
                        if original {
                            "初次收到时只列出应用标识。选中后，后续通知才会出现在这里，不显示系统横幅。"
                        } else if !device::SUPPORTED {
                            "请在对方设备选择发送应用。Linux 仅在此窗口显示通知。"
                        } else if state.presentation_until.is_some() {
                            "演示勿扰期间仅在此窗口显示对方通知。"
                        } else {
                            "请先在对方电脑上选择要发送的应用。系统横幅受通知权限与勿扰设置影响。"
                        },
                    )
                    .py(px(10.)),
                ),
            ));
        }
        if v.notification_ready() && ((can_send && p.send_notifications) || receiving) {
            let mut recent = card(dark).child(row("本次连接").child(hint(
                dark,
                format!(
                    "{} {} · {} {}",
                    tr("已发送"),
                    v.sent,
                    tr("已接收"),
                    v.received
                ),
            )));
            for (id, body, _) in v.visible_notices(p) {
                recent = recent.child(divider(dark)).child(
                    line()
                        .child(dot(rgb(ACCENT), 6.))
                        .child(div().flex_1().min_w_0().truncate().child(id.to_owned()))
                        .child(if body.is_empty() {
                            hint(dark, "有新通知")
                        } else {
                            literal_hint(dark, body.to_owned()).flex_1().min_w_0()
                        }),
                );
            }
            body = body.child(titled("最近通知", recent));
            if !v.notice.is_empty() {
                body = body.child(hint(dark, v.notice));
            }
        }
        body
    }

    fn notification_apps(&self, sending: bool, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let v = &state.device;
        let p = &state.settings.device;
        let original = v.original_notifications
            || (!v.notification_ready() && p.receive_original_notifications);
        let (seen, selected, key) = if sending {
            (&v.discovered, &p.send_apps, "send-app")
        } else if original {
            (&v.offered, &p.original_apps, "original-app")
        } else {
            (&v.offered, &p.receive_apps, "receive-app")
        };
        let epoch = state.session;
        let mut panel = card(dark);
        for (index, id) in seen.union(selected).enumerate() {
            let on = selected.contains(id);
            let app_id = id.clone();
            let toggle = Switch::new((key, index))
                .color(rgb(ACCENT))
                .checked(on)
                .accessibility_label(id.clone())
                .disabled(
                    self.saving
                        || state.port == 0
                        || state.mode != Mode::Home
                        || (!on && (!v.notification_ready() || selected.len() >= device::MAX_APPS)),
                )
                .on_click(cx.listener(move |app, checked: &bool, _, cx| {
                    let current = app.runtime.snapshot();
                    let view = &current.device;
                    let known = if sending {
                        &view.discovered
                    } else {
                        &view.offered
                    };
                    if app.state.session != epoch
                        || current.session != epoch
                        || current.mode != Mode::Home
                        || (*checked
                            && (!view.notification_ready()
                                || original != view.original_notifications
                                || !known.contains(&app_id)))
                    {
                        return;
                    }
                    app.save(
                        |prefs| {
                            let set = if sending {
                                &mut prefs.device.send_apps
                            } else if original {
                                &mut prefs.device.original_apps
                            } else {
                                &mut prefs.device.receive_apps
                            };
                            if !*checked {
                                set.remove(&app_id);
                                if !sending {
                                    prefs.device.priority_apps.remove(&app_id);
                                    if !original {
                                        prefs.device.quiet_apps.remove(&app_id);
                                    }
                                }
                            } else if set.len() < device::MAX_APPS {
                                set.insert(app_id.clone());
                            }
                        },
                        cx,
                    );
                }));
            let mut item = line().child(div().flex_1().min_w_0().child(id.clone()));
            if !sending && on {
                if device::SUPPORTED && !original {
                    item = item.flex_wrap().child(self.mute_app(id, index, cx));
                }
                let priority = p.priority_apps.contains(id);
                let app_id = id.clone();
                item = item.child(
                    button(
                        ("mark-priority", index),
                        if priority {
                            "取消优先"
                        } else {
                            "设为优先"
                        },
                    )
                    .disabled(self.saving || state.mode != Mode::Home)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if app.state.session == epoch && app.state.mode == Mode::Home {
                            app.save(
                                |p| {
                                    if priority {
                                        p.device.priority_apps.remove(&app_id);
                                    } else if (original && p.device.original_apps.contains(&app_id))
                                        || (!original && p.device.receive_apps.contains(&app_id))
                                    {
                                        p.device.priority_apps.insert(app_id.clone());
                                    }
                                },
                                cx,
                            );
                        }
                    })),
                );
            }
            if sending && on {
                item = item.child(hint(
                    dark,
                    if state.presentation_until.is_some() {
                        "演示勿扰"
                    } else if v.allowed.contains(id) {
                        "对方已接收"
                    } else {
                        "待对方允许"
                    },
                ));
            }
            panel = panel.child(item.child(toggle)).child(divider(dark));
        }
        if selected.len() >= device::MAX_APPS {
            panel = panel.child(hint(dark, "已达应用上限，请先取消部分授权。").pt(px(8.)));
        }
        panel
    }
}
