//! An extra, independently paired, send-only file session.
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
                        if matches!(app.page, Page::Connection | Page::Files) {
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
            "独立配对另一台电脑，只发送暂存架中的文件。键鼠和剪贴板仍由主连接使用。",
        ));
        let Some(runtime) = &self.file_peer else {
            return body.child(
                line().child(
                    button("start-file-peer", "添加电脑")
                        .disabled(disabled || !self.state.settings.send_files)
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
