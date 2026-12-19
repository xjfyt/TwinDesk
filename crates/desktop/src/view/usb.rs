//! Only local, explicitly selected USB serial devices can start a session.
use super::*;
use twindesk_session::link::usb::{self, Port, RATES};

#[derive(Default)]
pub(crate) struct UsbPanel {
    ports: Option<Vec<Port>>,
    scanning: bool,
    rate: usize,
}

impl Desktop {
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
                    "无需网络。使用两端均提供串口的 USB 桥接线，普通双头数据线无法连接两台主机。",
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
                "未发现 USB 串口。请检查桥接线和驱动，确认两端均已出现串口。",
            )));
        }
        let rate = RATES[self.usb.rate];
        let mut rates = div().h_flex().gap(px(4.));
        for (i, speed) in RATES.iter().enumerate() {
            let label = speed.to_string();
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
                "只选连接两台电脑的桥接线。请勿选择调试器、控制板或其他外设。",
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
