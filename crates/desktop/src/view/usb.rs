//! Only local, explicitly selected USB serial devices can start a session.
use super::*;
use twindesk_runtime::tablet_usb;
use twindesk_session::link::usb::{self, Port, RATES};

#[derive(Default)]
pub(crate) struct UsbPanel {
    ports: Option<Vec<Port>>,
    scanning: bool,
    rate: usize,
    android: Option<([u8; 32], Vec<tablet_usb::Device>)>,
    checking: bool,
}

impl Desktop {
    pub(super) fn android_cable(
        &self,
        dark: bool,
        binding: [u8; 32],
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut row = div().v_flex().flex_none().child(
            line().child(details(dark,"Android 有线连接","普通 USB 数据线即可。电脑需安装 adb，平板需打开 TwinDesk 并授权这台电脑进行 USB 调试。"))
            .child(button("scan-android-usb", if self.usb.checking { "扫描中…" } else { "查找 USB 平板" })
                .disabled(!enabled || self.usb.checking)
                .on_click(cx.listener(move |app,_,_,cx| {
                    app.usb.checking = true;
                    app.usb.android = None;
                    app.message.clear();
                    cx.notify();
                    let scan = cx.background_executor().spawn(async { tablet_usb::devices() });
                    cx.spawn(async move |this,cx| {
                        let result = scan.await;
                        let _ = this.update(cx, |app,cx|{
                            app.usb.checking=false;
                            match result {
                                Ok(devices)=>app.usb.android=Some((binding,devices)),
                                Err(e)=>app.message=e.to_string(),
                            }
                            cx.notify();
                        });
                    }).detach();
                }))));
        if let Some((saved, devices)) = &self.usb.android
            && *saved == binding
        {
            if devices.is_empty() {
                row = row.child(
                    hint(
                        dark,
                        "未发现已授权的 USB 平板。请解锁平板，确认 USB 调试授权后重新查找。",
                    )
                    .pb(px(10.)),
                );
            }
            for (i, device) in devices.iter().enumerate() {
                let device = device.clone();
                row = row.child(
                    line()
                        .child(literal_hint(dark, device.label()).min_w_0().flex_1())
                        .child(
                            button(("connect-android-usb", i), "通过 USB 连接")
                                .disabled(!enabled)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if app.saving || app.file_peer.is_some() {
                                        return;
                                    }
                                    match app.runtime.start_tablet_usb(device.clone(), binding) {
                                        Ok(peer) => {
                                            app.usb.android = None;
                                            app.message.clear();
                                            app.watch_extra(peer, cx);
                                        }
                                        Err(e) => app.message = e.to_string(),
                                    }
                                    cx.notify();
                                })),
                        ),
                );
            }
        }
        row
    }

    fn scan_usb(&mut self, cx: &mut Context<Self>) {
        if self.usb.scanning {
            return;
        }
        self.usb.scanning = true;
        self.usb.ports = None;
        self.message.clear();
        cx.notify();
        let scan = cx.background_executor().spawn(async { usb::ports() });
        cx.spawn(async move |this, cx| {
            let result = scan.await;
            let _ = this.update(cx, |app, cx| {
                app.usb.scanning = false;
                match result {
                    Ok(ports) => app.usb.ports = Some(ports),
                    Err(err) => app.message = err.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn usb_panel(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        if self.state.usb_opening {
            return card(dark).child(
                line()
                    .child(details(dark, "USB 串口直连", self.state.connection.clone()))
                    .child(
                        button("cancel-usb", "取消")
                            .on_click(cx.listener(|app, _, _, cx| app.submit(Command::Cancel, cx))),
                    ),
            );
        }
        let disabled = self.state.professional.busy
            || self.state.alternate_input
            || self.state.port == 0
            || self.saving;
        let title = if self.usb.scanning {
            "扫描中…"
        } else if self.usb.ports.is_some() {
            "重新扫描"
        } else {
            "扫描串口"
        };
        let mut panel = card(dark).child(
            line()
                .child(details(
                    dark,
                    "USB 串口直连",
                    "支持 USB 2.0 桥接线或已配置的 USB 串口设备模式。普通数据线无法连接两个 USB 主机。",
                ))
                .child(
                    button("scan-usb", title)
                        .disabled(disabled || self.usb.scanning)
                        .on_click(cx.listener(|app, _, _, cx| app.scan_usb(cx))),
                ),
        );
        let Some(ports) = &self.usb.ports else {
            return panel;
        };
        if ports.is_empty() {
            return panel.child(divider(dark)).child(line().child(hint(
                dark,
                "未发现串口。USB4 电脑请用上方的网络直连，Android 平板请在「手机与平板」配对。",
            )));
        }
        let rate = RATES[self.usb.rate];
        let mut rates = div().h_flex().flex_wrap().gap(px(4.));
        for (i, speed) in RATES.iter().enumerate() {
            let label = if *speed == usb::CDC_NATIVE {
                tr("CDC 原生").to_owned()
            } else {
                speed.to_string()
            };
            let b = if i == self.usb.rate {
                primary(("usb-speed", i), label)
            } else {
                button(("usb-speed", i), label)
            };
            rates = rates.child(b.on_click(cx.listener(move |app, _, _, cx| {
                app.usb.rate = i;
                cx.notify();
            })));
        }
        panel = panel
            .child(divider(dark))
            .child(
                line()
                    .child(details(
                        dark,
                        "波特率",
                        "两端选择相同速率。先在一端等待，再从另一端发起连接。",
                    ))
                    .child(rates),
            )
            .child(line().child(hint(
                dark,
                "仅原生 USB CDC 两端可选「CDC 原生」。请勿选择调试器、控制板或其他外设。",
            )));
        for (i, port) in ports.iter().enumerate() {
            let mut entry = line().child(literal_hint(dark, port.label()).flex_1().min_w_0());
            for (guest, label) in [(false, "等待连接"), (true, "发起连接")] {
                let port = port.clone();
                let id = if guest { "usb-connect" } else { "usb-listen" };
                entry = entry.child(button((id, i), label).disabled(disabled).on_click(
                    cx.listener(move |app, _, _, cx| {
                        app.submit(
                            Command::Usb(usb::Request::new(port.clone(), guest, rate)),
                            cx,
                        );
                    }),
                ));
            }
            panel = panel.child(divider(dark)).child(entry);
        }
        panel
    }
}
