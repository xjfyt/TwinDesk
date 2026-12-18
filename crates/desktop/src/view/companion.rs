//! Independently paired file session with an optional outgoing input target.
use super::*;
use gpui_kit::component::input::Input;
use twindesk_runtime::Runtime;

impl Desktop {
    fn file_command(&mut self, command: Command, cx: &mut Context<Self>) {
        let primary = self.runtime.snapshot();
        if primary.mode != Mode::Home || primary.port == 0 || primary.professional.busy {
            return;
        }
        if !primary.settings.send_files
            && matches!(
                command,
                Command::Act(_, Action::Send(_) | Action::PauseFiles(false))
            )
        {
            return;
        }
        if let Some(runtime) = &self.file_peer {
            self.message = runtime
                .submit(command)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            cx.notify();
        }
    }

    fn start_companion(&mut self, cx: &mut Context<Self>) {
        if self.file_peer.is_some() || self.runtime.snapshot().mode != Mode::Home {
            return;
        }
        let peer = Runtime::start_file_peer();
        let updates = peer.updates.clone();
        self.file_peer = Some(peer);
        cx.spawn(async move |this, cx| {
            while updates.recv_async().await.is_ok() {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let _ = updates.try_recv();
                if this
                    .update(cx, |app, cx| {
                        if app.state.alternate_input
                            || matches!(app.page, Page::Connection | Page::Files)
                        {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn companion(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let disabled =
            self.state.mode != Mode::Home || self.state.port == 0 || self.state.professional.busy;
        let mut body = card(dark).child(hint(
            dark,
            "独立配对第三台电脑，可发送暂存文件或切换键鼠控制目标。剪贴板仍与主连接同步。",
        ));
        let Some(runtime) = &self.file_peer else {
            return body.child(
                line().child(
                    button("start-file-peer", "添加电脑")
                        .disabled(disabled)
                        .on_click(cx.listener(|app, _, _, cx| app.start_companion(cx))),
                ),
            );
        };
        let peer = runtime.snapshot();
        let epoch = peer.session;
        body = body.child(
            line()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(i18n::status(&peer.connection)),
                )
                .child(
                    button("stop-file-peer", "关闭连接")
                        .disabled(disabled)
                        .on_click(cx.listener(|app, _, _, cx| {
                            if app.runtime.snapshot().mode == Mode::Home
                                && let Some(mut slot) = app.file_peer.take()
                            {
                                if let Some(worker) = slot.shutdown() {
                                    cx.background_executor()
                                        .spawn(async move {
                                            let _ = worker.join();
                                        })
                                        .detach();
                                }
                                cx.notify();
                            }
                        })),
                ),
        );
        let disabled = disabled || peer.port == 0;
        if let Some((name, code)) = peer.code {
            body = body.child(
                line()
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(code.clone())
                    .child(
                        button("peer-confirm", "配对码一致")
                            .disabled(disabled)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.file_command(Command::Confirm(code.clone()), cx)
                            })),
                    )
                    .child(button("peer-cancel", "取消").disabled(disabled).on_click(
                        cx.listener(|app, _, _, cx| app.file_command(Command::Cancel, cx)),
                    )),
            );
        } else if let Some(name) = peer.peer {
            let paused = peer.paused;
            let session = self.state.session;
            if !self.state.alternate_input {
                let side = self.state.settings.companion_side;
                let can_switch = !disabled
                    && self.state.peer.is_some()
                    && self.state.settings.mouse
                    && self.state.settings.drive
                    && !self.state.controls.locked
                    && !self.state.controls.direct.exclusive()
                    && !self.saving;
                body = body
                    .child(self.choices(
                        dark,
                        "额外电脑的位置",
                        side,
                        [
                            ("左侧", Side::Left),
                            ("右侧", Side::Right),
                            ("上方", Side::Top),
                            ("下方", Side::Bottom),
                        ],
                        |p, s| p.companion_side = s,
                        cx,
                    ))
                    .child(
                        row("仅允许从本机控制额外电脑").child(
                            button("alternate-input", "切换键鼠目标")
                                .disabled(!can_switch)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if let Some(slot) = app.file_peer.as_ref() {
                                        app.message = app
                                            .runtime
                                            .select_input_target(session, Some((slot, epoch, side)))
                                            .err()
                                            .map(|e| e.to_string())
                                            .unwrap_or_default();
                                        cx.notify();
                                    }
                                })),
                        ),
                    );
                if !cfg!(target_os = "linux") {
                    let on = self.state.edge_enabled;
                    let available = can_switch
                        && side != self.state.settings.side
                        && self.state.controls.extra_available
                        && self.state.controls.can_take
                        && self.state.controls.bluetooth == twindesk_runtime::Bluetooth::Off;
                    body = body.child(
                        row("本次连接允许从另一侧触边").child(
                            button("alternate-edge", if on { "关闭触边" } else { "启用触边" })
                                .disabled(disabled || (!on && !available))
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if let Some(slot) = app.file_peer.as_ref() {
                                        app.message = app
                                            .runtime
                                            .arm_input_edge(
                                                session,
                                                (!on).then_some((slot, epoch, side)),
                                            )
                                            .err()
                                            .map(|e| e.to_string())
                                            .unwrap_or_default();
                                        cx.notify();
                                    }
                                })),
                        ),
                    );
                    let tip = if available {
                        "从指定方向的最外侧屏幕边缘进入额外电脑，屏幕接缝不会触发。回到本机后可从原方向进入主设备。"
                    } else {
                        "触边需要普通模式、两个不同方位和主设备的控制权限。请关闭蓝牙、手柄和逐屏映射，也可手动切换键鼠目标。"
                    };
                    body = body.child(hint(dark, tip));
                    let shortcut = self.state.peer_shortcut;
                    let label = if shortcut {
                        "关闭互切"
                    } else if on {
                        "启用互切"
                    } else {
                        "启用触边和互切"
                    };
                    let enable_shortcut = available && self.state.settings.keyboard;
                    body = body.child(
                        row("Ctrl+Shift+F12 互切两台远端").child(
                            button("alternate-shortcut", label)
                                .disabled(disabled || (!shortcut && !enable_shortcut))
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if let Some(slot) = app.file_peer.as_ref() {
                                        let target = (slot, epoch, side);
                                        let result = if shortcut {
                                            app.runtime.arm_input_edge(session, Some(target))
                                        } else {
                                            app.runtime.arm_peer_shortcut(session, target)
                                        };
                                        app.message =
                                            result.err().map(|e| e.to_string()).unwrap_or_default();
                                        cx.notify();
                                    }
                                })),
                        ),
                    );
                    body = body.child(hint(
                        dark,
                        "三台电脑都要开启键盘共享。控制任一远端时，按下并松开组合键即可切到另一台。拖放期间不可用。",
                    ));
                }
                if !can_switch {
                    body = body.child(hint(
                        dark,
                        "请连接主设备，开启鼠标和控制对方，停止手柄直通、解除锁定后再切换。",
                    ));
                }
            } else if peer.alternate_input {
                if self.state.peer_shortcut {
                    body = body.child(hint(dark, "按下并松开 Ctrl+Shift+F12 可直接控制主设备。"));
                }
                body = body.child(
                    row("当前键鼠目标").child(
                        button("alternate-take", "立即接管")
                            .disabled(!peer.controls.can_take || peer.mode != Mode::Home)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.file_command(
                                    Command::Act(
                                        epoch,
                                        Action::Input(twindesk_runtime::InputAction::Take),
                                    ),
                                    cx,
                                )
                            })),
                    ),
                );
                if !peer.input.is_empty() {
                    body = body.child(literal_hint(dark, peer.input));
                }
            }
            body = body.child(
                line()
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(
                        button("peer-send", "发送暂存架")
                            .disabled(
                                disabled
                                    || peer.sending
                                    || self.shelf.is_empty()
                                    || !self.state.settings.send_files
                                    || !peer.settings.send_files,
                            )
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.file_command(
                                    Command::Act(epoch, Action::Send(app.shelf.clone())),
                                    cx,
                                )
                            })),
                    )
                    .child(
                        button("peer-disconnect", "断开")
                            .disabled(disabled)
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.file_command(Command::Disconnect, cx)
                            })),
                    ),
            );
            if let Some((progress, _)) = &peer.progress[0] {
                body = body.child(literal_hint(dark, sharing::progress_text(progress, false)));
            }
            if peer.sending {
                body = body.child(
                    line()
                        .child(
                            button("peer-pause", if paused { "继续" } else { "暂停" })
                                .disabled(disabled)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.file_command(
                                        Command::Act(epoch, Action::PauseFiles(!paused)),
                                        cx,
                                    )
                                })),
                        )
                        .child(button("peer-stop", "取消传输").disabled(disabled).on_click(
                            cx.listener(move |app, _, _, cx| {
                                app.file_command(Command::Act(epoch, Action::CancelFiles), cx)
                            }),
                        )),
                );
            }
            if !peer.files.is_empty() {
                body = body.child(literal_hint(dark, peer.files));
            }
        } else {
            body = body.child(
                line()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.file_address).small().cleanable(true)),
                    )
                    .child(button("peer-connect", "连接").disabled(disabled).on_click(
                        cx.listener(|app, _, _, cx| {
                            if let Some(addr) =
                                Self::parse_address(&app.file_address.read(cx).value())
                            {
                                app.file_command(Command::Connect(addr), cx);
                            } else {
                                app.message = "请输入有效的 IPv4 地址，例如 192.168.1.8".into();
                                cx.notify();
                            }
                        }),
                    )),
            );
            if let Some(saved) = peer.paired {
                body = body.child(
                    line()
                        .child(div().flex_1().min_w_0().truncate().child(saved.name))
                        .when_some(saved.address, |el, addr| {
                            el.child(
                                button("peer-redial", "重新连接")
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        app.file_command(Command::Connect(addr), cx)
                                    })),
                            )
                        })
                        .child(
                            button("peer-forget", "忘记设备")
                                .disabled(disabled)
                                .on_click(cx.listener(|app, _, _, cx| {
                                    app.file_command(Command::Forget, cx)
                                })),
                        ),
                );
            }
        }
        if !peer.warning.is_empty() {
            body = body.child(note(peer.warning, true));
        }
        body
    }
}
