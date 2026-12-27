use super::*;
use gpui_kit::component::input::{Input, InputEvent};

// The small OS marks and the two larger silhouettes on the connected card
// share the same outline. A laptop has a full-width base; a PC has a stand.
pub(super) fn device(dark: bool, laptop: bool, large: bool) -> Div {
    let (width, height, stroke, radius, base, gap) = if large && laptop {
        (92., 58., 3., 6., 114., 1.)
    } else if large {
        (84., 56., 3., 4., 20., 6.)
    } else if laptop {
        (22., 14., 2., 3., 28., 1.)
    } else {
        (22., 14., 2., 3., 6., 2.)
    };
    let color = if large {
        foreground(dark).alpha(0.85)
    } else {
        muted(dark)
    };
    div()
        .v_flex()
        .flex_none()
        .items_center()
        .gap(px(gap))
        .child(
            div()
                .w(px(width))
                .h(px(height))
                .rounded(px(radius))
                .border(px(stroke))
                .border_color(color),
        )
        .child(
            div()
                .rounded_b(px(radius))
                .bg(color)
                .h(px(if large && laptop { 5. } else { stroke }))
                .w(px(base)),
        )
}

// The same bounded dash / pulse as control-pages.css. One clipped strip rather
// than an independently animated element for each dash.
fn link_line(dark: bool, online: bool) -> Div {
    let track = div()
        .relative()
        .w_full()
        .h(px(3.))
        .rounded_full()
        .overflow_hidden();
    if !online {
        let dash = rgb(if dark { 0x6c6c70 } else { 0xa1a1a6 });
        return track.child(
            div()
                .absolute()
                .h_full()
                .h_flex()
                .gap(px(6.))
                .children((0..32).map(|_| div().flex_none().h_full().w(px(6.)).bg(dash)))
                .with_animation(
                    "search-line",
                    Animation::new(Duration::from_millis(9600)),
                    |el, t| el.left(px(-24. + (t * 6.).fract() * 24.)),
                ),
        );
    }
    let half = |angle| {
        div().w(px(20.)).h_full().bg(linear_gradient(
            angle,
            linear_color_stop(rgba(0xffffff00), 0.),
            linear_color_stop(rgba(0xffffffe6), 1.),
        ))
    };
    track
        .bg(gradient(
            if dark { 0x32d74b } else { 0x30b94d },
            ACCENT,
            90.,
        ))
        .shadow(vec![
            BoxShadow::new(px(0.), px(0.), good(dark).alpha(0.35).into()).blur_radius(px(8.)),
        ])
        .child(
            div()
                .absolute()
                .h_flex()
                .h_full()
                .child(half(90.))
                .child(half(270.))
                .with_animation(
                    "link-pulse",
                    Animation::new(Duration::from_millis(6600)),
                    |el, t| {
                        let x = 1. - (1. - (t * 3.).fract()).powi(4);
                        el.left(relative(x)).ml(px(-40. * (1. - x)))
                    },
                ),
        )
}

impl Desktop {
    fn peer_is_mac(&self) -> bool {
        if let Some(remote) = self.state.device.remote {
            return !remote.windows;
        }
        if let Some(addr) = self.state.paired.as_ref().and_then(|p| p.address)
            && let Some(device) = self
                .state
                .nearby
                .iter()
                .find(|d| d.addresses.contains(&addr))
        {
            return device.platform == Platform::Mac;
        }
        cfg!(windows)
    }

    pub(super) fn peer_tile(
        &self,
        dark: bool,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let state = &self.state;
        let saved = state.paired.as_ref();
        let peer = state.peer.as_ref().or_else(|| saved.map(|p| &p.name))?;
        let online = state.peer.is_some();
        // Discovery is not an identity check. Only dial the stored endpoint;
        // session authentication and pairing still run in the runtime.
        let address = saved
            .and_then(|p| p.address)
            .filter(|addr| !state.settings.direct_only || addr.ip().is_link_local())
            .filter(|_| !online && !state.usb_opening && state.port != 0 && state.code.is_none());
        let status = if online {
            state
                .stats
                .rtt_ms
                .map(|ms| format!("{ms} ms"))
                .unwrap_or_else(|| tr("已连接").to_owned())
        } else if address.is_some() {
            tr("重新连接").to_owned()
        } else {
            tr("未连接").to_owned()
        };
        let tile = if online {
            glass(dark, true)
        } else {
            div().bg(rgba(if dark { 0xffffff10 } else { 0x0000000d }))
        };
        Some(
            tile.id("paired-computer")
                .h_flex()
                .flex_none()
                .mt(px(-6.))
                .mb(px(12.))
                .h(px(if compact { 46. } else { 58. }))
                .px(px(8.))
                .gap(px(10.))
                .rounded(px(9.))
                .cursor_pointer()
                .when(!online, |tile| {
                    tile.hover(|s| s.bg(rgb(ACCENT).alpha(0.15)))
                })
                .on_click(cx.listener(move |app, _, _, cx| {
                    if app.state.peer.is_some() && visible_page(Page::Overview) {
                        app.navigate(Page::Overview, cx);
                    } else {
                        app.navigate(Page::Connection, cx);
                        if let Some(address) = address
                            && app.state.code.is_none()
                        {
                            app.submit(Command::Connect(address), cx);
                        }
                    }
                }))
                .child(
                    div()
                        .h_flex()
                        .flex_none()
                        .w(px(26.))
                        .justify_center()
                        .child(device(dark, self.peer_is_mac(), false)),
                )
                .child(
                    div()
                        .v_flex()
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(peer.clone()),
                        )
                        .child(
                            literal_hint(dark, status)
                                .truncate()
                                .text_size(px(11.))
                                .line_height(px(15.)),
                        ),
                )
                .when(online, |tile| {
                    tile.child(dot(good(dark), 7.).with_animation(
                        ("peer-signal", state.session as usize),
                        Animation::new(Duration::from_millis(8400)),
                        move |el, t| {
                            let pulse = (t * std::f32::consts::PI * 3.).sin().abs();
                            el.shadow(vec![
                                BoxShadow::new(
                                    px(0.),
                                    px(0.),
                                    good(dark).alpha(0.45 * (1. - pulse)).into(),
                                )
                                .spread_radius(px(3. * pulse)),
                            ])
                        },
                    ))
                }),
        )
    }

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
                    .child(format!("{} · {name}", tr("请核对配对码"))),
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
            .bg(rgb(if dark { 0x18181c } else { 0xf2f2f5 }))
            .shadow(vec![
                BoxShadow::new(px(0.), px(6.), rgba(0x0000002e).into()).blur_radius(px(24.)),
            ])
            .child(info)
            .child(
                button("reject", "拒绝")
                    .on_click(cx.listener(|app, _, _, cx| app.submit(Command::Cancel, cx))),
            )
            .child(primary("confirm", "数字相同").on_click(
                cx.listener(move |app, _, _, cx| app.submit(Command::Confirm(shown.clone()), cx)),
            ))
    }

    fn direct_mode(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let locked = state.peer.is_some()
            || state.code.is_some()
            || state.professional.busy
            || state.usb_opening;
        let direct = state.settings.direct_only;
        let help = if locked {
            "切换前请先断开主连接或取消配对。"
        } else if !direct {
            "用 USB4、雷雳或网线连接两台电脑。开启后仅用直连地址，自动查找附近设备。"
        } else if !state.addresses.iter().any(|ip| ip.is_link_local()) {
            "等待 169.254 地址。请检查雷雳网桥或 USB4 网络适配器，普通充电线无法直连。"
        } else {
            "已检测到本机直连地址。请选择下方设备，或在另一台电脑上输入本机地址。"
        };
        card(dark).child(
            line()
                .child(details(dark, "网线或 USB4 网络直连", help))
                .child(
                    self.switch("网线或 USB4 网络直连", flag!(direct_only), cx)
                        .disabled(locked || self.saving || state.port == 0),
                ),
        )
    }

    fn addresses(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let direct = state.settings.direct_only;
        let mut local = line().child(literal_details(
            dark,
            state.name.clone(),
            tr(if state.port == 0 {
                "未就绪"
            } else if direct {
                "本机直连地址"
            } else {
                "本机地址"
            }),
        ));
        if state.port != 0 {
            let mut addresses = div().v_flex().flex_none().gap(px(4.)).when(
                !state
                    .addresses
                    .iter()
                    .any(|ip| !direct || ip.is_link_local()),
                |el| {
                    el.child(hint(
                        dark,
                        if direct {
                            "等待直连网卡"
                        } else {
                            "无网络连接"
                        },
                    ))
                },
            );
            for (i, ip) in state.addresses.iter().enumerate() {
                if direct && !ip.is_link_local() {
                    continue;
                }
                let addr = if state.port == 47800 {
                    ip.to_string()
                } else {
                    format!("{ip}:{}", state.port)
                };
                let label = state
                    .direct_adapters
                    .iter()
                    .find(|(local, name)| direct && local == ip && !name.is_empty())
                    .map_or_else(|| addr.clone(), |(_, name)| format!("{name} · {addr}"));
                addresses = addresses.child(
                    div()
                        .h_flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(
                            div()
                                .font_family(if cfg!(windows) { "Consolas" } else { "Menlo" })
                                .text_size(px(12.))
                                .child(label),
                        )
                        .child(
                            button(("copy-address", i), "复制")
                                .tooltip(tr("复制本机连接地址"))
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
                    .child(tr("按地址连接"))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.address)
                                .small()
                                .aria_label(tr("对方的 IP 地址或 IP:端口")),
                        ),
                    )
                    .child(
                        primary("dial", "连接")
                            .disabled(state.port == 0)
                            .on_click(cx.listener(|app, _, _, cx| app.connect(cx))),
                    ),
            );
            if !state.connection.is_empty() && state.connection != "等待连接" {
                panel = panel.child(
                    line()
                        .min_h(px(30.))
                        .pt_0()
                        .child(hint(dark, state.connection.clone()).flex_1().min_w_0())
                        .child(
                            button("cancel", "取消")
                                .disabled(state.port == 0)
                                .tooltip(tr("取消正在进行的连接或配对"))
                                .on_click(
                                    cx.listener(|app, _, _, cx| app.submit(Command::Cancel, cx)),
                                ),
                        ),
                );
            }
        }
        panel
    }

    fn nearby(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let english = self.state.settings.language == 1;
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
        let mut panel = card(dark);
        if let Some(reason) = &state.discovery_error {
            panel = panel.child(line().child(hint(dark, reason.clone())));
        } else if state.settings.direct_only
            && !state
                .nearby
                .iter()
                .any(|d| !d.platform.mobile() && d.addresses.iter().any(|a| a.ip().is_link_local()))
        {
            panel = panel.child(line().child(details(
                dark,
                "正在查找直连电脑…",
                "两端都显示 169.254 地址后，可手动连接。若使用 Windows 和 Mac，建议从 Windows 输入 Mac 的地址。",
            )));
        } else if state.nearby.is_empty() {
            panel = panel.child(line().child(details(
                dark,
                if english {
                    "Looking for devices…"
                } else {
                    "正在查找设备…"
                },
                if english {
                    "Open TwinDesk on a computer or phone on the same network."
                } else {
                    "请在同一网络中的另一台电脑或手机上打开 TwinDesk。"
                },
            )));
        }
        let mut index = 0usize;
        for d in &state.nearby {
            let (os, mac) = match d.platform {
                Platform::Mac => ("macOS", true),
                Platform::Windows => ("Windows", false),
                Platform::Linux => ("Linux", false),
                Platform::Android => ("Android", false),
                Platform::Ios => ("iOS", false),
            };
            let mobile = d.platform.mobile();
            let busy = mobile
                && (state.paired.as_ref().is_some_and(|p| p.id != d.id)
                    || state.phone.active
                    || state.phone.paired.as_ref().is_some_and(|p| p.id == d.id));
            for &addr in &d.addresses {
                if state.settings.direct_only && (mobile || !addr.ip().is_link_local()) {
                    continue;
                }
                let id = d.id.clone();
                let connect = if mobile {
                    let title = if d.invitation_sent && !busy {
                        "已邀请"
                    } else {
                        "用作主连接"
                    };
                    button(("connect", index), title)
                } else if d.invited {
                    primary(("connect", index), "接受邀请")
                } else {
                    button(("connect", index), "连接")
                };
                panel = panel
                    .when(index > 0 || state.discovery_error.is_some(), |el| {
                        el.child(divider(dark))
                    })
                    .child(
                        line()
                            .child(if mobile {
                                div()
                                    .w(px(28.))
                                    .flex_none()
                                    .h_flex()
                                    .justify_center()
                                    .child(
                                        div()
                                            .w(px(13.))
                                            .h(px(21.))
                                            .rounded(px(3.))
                                            .border(px(2.))
                                            .border_color(muted(dark)),
                                    )
                            } else {
                                device(dark, mac, false)
                            })
                            .child(literal_details(
                                dark,
                                d.name.clone(),
                                if busy {
                                    tr("请在「手机与平板」中连接，保留主配对。").to_owned()
                                } else if mobile {
                                    let tip = tr("仅传文件可用下方「手机与平板」");
                                    format!("{os} · {} · {tip}", addr.ip())
                                } else {
                                    format!("{os} · {addr}")
                                },
                            ))
                            .child(
                                connect
                                    .disabled(
                                        state.port == 0
                                            || busy
                                            || d.invitation_sent
                                            || (mobile
                                                && (state.professional.busy
                                                    || state.mode != Mode::Home
                                                    || state.alternate_input)),
                                    )
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        app.submit(
                                            if mobile {
                                                Command::InviteMobile(id.clone(), addr)
                                            } else {
                                                Command::Connect(addr)
                                            },
                                            cx,
                                        )
                                    })),
                            ),
                    );
                index += 1;
            }
        }
        div()
            .v_flex()
            .flex_none()
            .gap(px(6.))
            .child(
                div()
                    .h_flex()
                    .justify_between()
                    .px(px(2.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr("附近的设备")),
                    )
                    .child(refresh),
            )
            .child(panel)
    }

    fn connection_hero(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let online = state.peer.is_some();
        let name = state
            .peer
            .as_deref()
            .or_else(|| state.code.as_ref().map(|(name, _)| name.as_str()))
            .or_else(|| state.paired.as_ref().map(|p| p.name.as_str()))
            .unwrap_or(tr("对方"));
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
        let (caption, status) = if online {
            let caption = state
                .stats
                .rtt_ms
                .map(|ms| format!("{ms} ms"))
                .unwrap_or_else(|| tr("已连接").to_owned());
            let status = match state.mode {
                Mode::Home => "键鼠在本机",
                Mode::Driving => "正在控制对方",
                Mode::Driven => "由对方控制",
            };
            (caption, status)
        } else if state.code.is_some() {
            (tr("配对码").to_owned(), "请核对配对码")
        } else if state.port == 0 {
            (tr("未连接").to_owned(), "未就绪")
        } else if state.paired.is_some() {
            (
                tr("未连接").to_owned(),
                "请在同一网络中的另一台电脑上打开 TwinDesk。",
            )
        } else {
            (
                tr("未连接").to_owned(),
                "在上方选择一台电脑，或按地址连接。",
            )
        };
        card(dark)
            .px(px(20.))
            .pt(px(22.))
            .pb(px(16.))
            .child(
                div()
                    .h_flex()
                    .mb(px(18.))
                    .child(host(&state.name, cfg!(target_os = "macos")))
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .flex_grow(1.2)
                            .min_w_0()
                            .px(px(8.))
                            .items_center()
                            .gap(px(6.))
                            .child(link_line(dark, online))
                            .child(literal_hint(dark, caption).text_center()),
                    )
                    .child(host(name, self.peer_is_mac())),
            )
            .child(divider(dark))
            .child(
                div()
                    .mt(px(12.))
                    .text_center()
                    .text_color(muted(dark))
                    .child(tr(status)),
            )
            .when(online, |el| {
                el.child(hint(dark, i18n::transport(&state.transport)).text_center())
                    .child(div().h_flex().justify_center().mt(px(10.)).child(
                        button("disconnect", "断开连接").on_click(
                            cx.listener(|app, _, _, cx| app.submit(Command::Disconnect, cx)),
                        ),
                    ))
            })
    }

    pub(super) fn devices(
        &self,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Sections {
        let mut sections = Vec::new();
        let state = &self.state;
        let extra = self.file_peer.as_ref().map(|runtime| runtime.snapshot());
        let heading = if let Some(target) = companion::targets::input_target(state, extra.as_ref())
        {
            self.devices_heading(dark, target, extra.as_ref(), window, cx)
        } else {
            self.disconnected_devices_heading(dark, extra.as_ref(), cx)
        };
        sections.push(("当前键鼠目标", card(dark).child(heading)));
        sections.extend(self.device_sections(dark, extra.as_ref(), window, cx));
        sections
    }

    fn device_sections(
        &self,
        dark: bool,
        extra: Option<&twindesk_runtime::View>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Sections {
        let state = &self.state;
        let mut sections = Vec::new();
        let tablet = extra.is_some_and(|v| v.tablet);
        let show_controls =
            state.port != 0 && (state.code.is_none() || state.phone.active || tablet);
        if !show_controls && self.page != Page::Devices {
            return sections;
        }
        // Share the same per-worker views across the matrix and cards in
        // this frame. Click handlers still validate the live sessions.
        let secondary = self.secondary_pc.as_ref().map(|r| r.snapshot());
        if self.page == Page::Devices
            && let Some(matrix) =
                self.sharing_directions(dark, extra, secondary.as_ref(), window, cx)
        {
            sections.push(("共享方向", matrix));
        }
        if show_controls {
            let busy = state.phone.active
                || state.tablet_active
                || extra.is_some()
                || self.secondary_pc.is_some()
                || self.pc_closing;
            let help = if busy {
                "关闭额外连接后可停用。主连接和独立设备分别配对。"
            } else {
                "自动查找电脑、手机和平板。选择设备后才连接，键鼠需要单独切换。"
            };
            let toggle = card(dark).child(line().child(hint(dark, help).flex_1().min_w_0()).child(
                self.switch("多设备连接", flag!(multi_device), cx).disabled(
                    busy || self.saving || state.mode != Mode::Home || state.professional.busy,
                ),
            ));
            sections.push(("多设备连接", toggle));
            if self.page == Page::Devices {
                sections.push(("剪贴板发送目标", self.clip_targets(dark, extra, cx)));
            }
            if state.settings.multi_device || busy {
                let mobile = if tablet {
                    let panel = self.companion(dark, false, extra, cx);
                    if state.tablet_connected || state.phone.active {
                        stack()
                            .child(panel)
                            .child(self.phone_files(dark, window, cx))
                    } else {
                        panel
                    }
                } else {
                    self.phone_files(dark, window, cx)
                };
                let mobile = match qr::invitation(state, extra) {
                    Some(invite) => stack().child(mobile).child(invite.panel(dark, window, cx)),
                    None => mobile,
                };
                sections.push(("手机与平板", mobile));
                if self.page == Page::Devices && (tablet || extra.is_none()) {
                    sections.push(("平板共享范围", self.tablet_sharing(dark, extra, cx)));
                }
                let (parked, pc) = companion::pc_slot(extra, secondary.as_ref());
                sections.push(("额外设备", self.companion(dark, parked, pc, cx)));
            }
        }
        sections
    }

    pub(super) fn connection(
        &self,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Sections {
        let state = &self.state;
        let mut first = stack();
        if state.usb_opening {
            first = first.child(self.usb_panel(dark, cx));
        } else {
            first = first
                .child(self.direct_mode(dark, cx))
                .child(self.addresses(dark, window, cx));
        }
        if state.peer.is_none() && state.code.is_none() && !state.usb_opening {
            first = first
                .child(self.nearby(dark, window, cx))
                .child(self.usb_panel(dark, cx));
        }
        first = first.child(self.connection_hero(dark, cx));
        let mut sections = vec![(
            if state.peer.is_some() {
                "当前连接"
            } else {
                "附近"
            },
            first,
        )];
        if let Some(pair) = qr::primary(state) {
            sections.push(("扫码配对", pair.panel(dark, window, cx)));
        }
        let extra = self.file_peer.as_ref().map(|runtime| runtime.snapshot());
        sections.extend(self.device_sections(dark, extra.as_ref(), window, cx));
        if state.port == 0 || state.code.is_some() || state.usb_opening {
            return sections;
        }
        if let Some(saved) = &state.paired {
            let status = if self.forget {
                "确认移除"
            } else if state.peer.is_some() {
                "已连接"
            } else {
                "未连接"
            };
            let mut forget = line()
                .child(device(dark, self.peer_is_mac(), false))
                .child(literal_details(dark, saved.name.clone(), tr(status)));
            if !self.forget
                && state.peer.is_none()
                && let Some(addr) = saved.address
                && (!state.settings.direct_only || addr.ip().is_link_local())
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
            let paired = card(dark).child(forget).when(self.forget, |el| {
                el.child(
                    hint(
                        dark,
                        "移除配对也会清除离线待发箱和文字草稿，原文件不受影响。",
                    )
                    .pb(px(10.)),
                )
            });
            sections.push(("已配对", paired));
        } else {
            sections.push((
                "已配对",
                card(dark).child(line().child(details(
                    dark,
                    "未配对",
                    "在「附近」选择一台电脑进行配对。",
                ))),
            ));
        }
        let p = &state.settings;
        let sharing = row(if cfg!(target_os = "linux") {
            "双向键鼠与文件收发"
        } else {
            "双向键鼠、文件收发与跨屏拖放"
        });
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
            } else if cfg!(target_os = "linux") {
                "未安装 · 键鼠不可用"
            } else {
                "未安装 · 键鼠与跨屏拖放不可用"
            },
        ));
        sections.push(("设置", rows(dark, [sharing, helper])));
        sections
    }
}
