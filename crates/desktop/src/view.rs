use super::{Choose, Desktop, Page};
use gpui_kit::{
    component::{
        Disableable, StyledExt,
        button::*,
        input::{Input, Textarea},
        switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};
use std::sync::{Arc, LazyLock};
use twindesk_core::{Mode, crossing::Side};
use twindesk_runtime::{Action, Command, Preferences, ProOperation, RETURN_KEYS};
use twindesk_session::discovery::Platform;

// Original paths and tile colours: mac/control.js and mac/ui-*.js.
const TABS: [(Page, &str, u32, u32, &str); 6] = [
    (
        Page::Connection,
        "连接",
        0x5ac8fa,
        0x007aff,
        "M8.5 11.5a3.2 3.2 0 0 0 4.5 0l2.5-2.5a3.2 3.2 0 0 0-4.5-4.5l-.8.8 M11.5 8.5a3.2 3.2 0 0 0-4.5 0L4.5 11a3.2 3.2 0 0 0 4.5 4.5l.8-.8",
    ),
    (
        Page::Mouse,
        "鼠标",
        0xffb340,
        0xff9500,
        "M5 3l10 6-4.5 1.2L8.5 15z",
    ),
    (
        Page::Keyboard,
        "键盘",
        0xd1d1d6,
        0x8e8e93,
        "M2.5 6h15v8h-15z M5.5 9h1 M8.5 9h1 M11.5 9h1 M14.5 9h0 M6.5 11.5h7",
    ),
    (
        Page::Professional,
        "登录与 UAC",
        0x5ac8fa,
        0x007aff,
        "M10 2.5l6 2v5q0 5-6 8-6-3-6-8v-5z M7.5 9.5l2 2 3.5-4",
    ),
    (
        Page::Clipboard,
        "剪贴板",
        0x64d2ff,
        0x30b0c7,
        "M6 4h8v13H6z M8 3h4v2.5H8z M8 9h4 M8 12h4",
    ),
    (
        Page::Files,
        "文件共享",
        0x64d2ff,
        0x0a84ff,
        "M10 2.5a7.5 7.5 0 1 0 0 15 7.5 7.5 0 0 0 0-15z M2.5 10h15 M10 2.5c-2.2 2.3-2.2 12.7 0 15 M10 2.5c2.2 2.3 2.2 12.7 0 15",
    ),
];

fn gradient(a: u32, b: u32, angle: f32) -> Background {
    linear_gradient(
        angle,
        linear_color_stop(rgb(a), 0.),
        linear_color_stop(rgb(b), 1.),
    )
}

fn icon(path: &str) -> Arc<Image> {
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="28" height="28" viewBox="0 0 20 20"><path d="{path}" fill="none" stroke="white" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"#
    );
    Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes()))
}

// Transfer progress can repaint the whole window many times a second.
// Reuse the decoded image identities instead of invalidating GPUI's cache.
static TAB_ICONS: LazyLock<[Arc<Image>; 6]> = LazyLock::new(|| TABS.map(|tab| icon(tab.4)));
static LOGOS: LazyLock<[Arc<Image>; 2]> = LazyLock::new(|| {
    let bytes: [&[u8]; 2] = [
        include_bytes!("../assets/sidebar-icon-light@2x.png"),
        include_bytes!("../assets/sidebar-icon@2x.png"),
    ];
    bytes.map(|png| Arc::new(Image::from_bytes(ImageFormat::Png, png.to_vec())))
});

#[derive(Clone)]
struct PeerScreen;

fn screen_tile() -> Div {
    div()
        .h_flex()
        .justify_center()
        .w(px(106.))
        .h(px(40.))
        .rounded(px(6.))
        .border_1()
        .border_color(rgba(0x80808055))
}

impl Render for PeerScreen {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        screen_tile()
            .bg(rgb(0x0874d1))
            .text_color(rgb(0xffffff))
            .child("对方")
    }
}

fn card(dark: bool) -> Div {
    div()
        .v_flex()
        .w_full()
        .rounded(px(10.))
        .border_1()
        .border_color(rgba(if dark { 0xffffff22 } else { 0xffffffcc }))
        .bg(rgba(if dark { 0xffffff0e } else { 0xffffff88 }))
        .shadow_sm()
        .px(px(14.))
        .py(px(4.))
}

fn row(label: impl Into<SharedString>) -> Div {
    div()
        .h_flex()
        .min_h(px(44.))
        .gap(px(12.))
        .justify_between()
        .child(div().flex_1().min_w_0().child(label.into()))
}

impl Desktop {
    fn toggle(
        &self,
        label: &'static str,
        field: fn(&mut Preferences) -> &mut bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let value = *field(&mut self.state.settings.clone());
        row(label).child(
            Switch::new(label)
                .accessibility_label(label)
                .checked(value)
                .disabled(self.saving || self.state.port == 0)
                .on_click(
                    cx.listener(move |app, on: &bool, _, cx| app.save(|p| *field(p) = *on, cx)),
                ),
        )
    }

    fn connection(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let mut body = div().v_flex().gap(px(14.));
        if let Some((name, code)) = &state.code {
            let code = code.clone();
            return body.child(
                card(dark)
                    .gap(px(12.))
                    .py(px(16.))
                    .child(format!("与 {name} 配对"))
                    .child("请核对两台电脑上显示的六位数字。如果数字相同，在两边确认。")
                    .when(state.settings.mouse && state.settings.driven, |card| {
                        card.child(if state.professional.active {
                            "配对后对方可控制本机，包括管理员窗口和 UAC 提示。"
                        } else if !state.settings.keyboard {
                            "配对后对方可使用鼠标控制本机。"
                        } else {
                            "配对后对方可使用键鼠控制本机。"
                        })
                    })
                    .when(state.settings.receive_files, |card| {
                        card.child("配对后对方可发送文件到本机接收目录。")
                    })
                    .child(
                        div()
                            .text_size(px(32.))
                            .font_weight(FontWeight::BOLD)
                            .child(code.clone()),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap(px(8.))
                            .child(Button::new("confirm").primary().label("数字相同").on_click(
                                cx.listener(move |app, _, _, cx| {
                                    app.submit(Command::Confirm(code.clone()), cx)
                                }),
                            ))
                            .child(Button::new("reject").label("拒绝").on_click(
                                cx.listener(|app, _, _, cx| app.submit(Command::Cancel, cx)),
                            )),
                    ),
            );
        }
        if let Some(name) = &state.peer {
            body =
                body.child(card(dark).child(
                    row(name.clone()).child(Button::new("disconnect").label("断开连接").on_click(
                        cx.listener(|app, _, _, cx| app.submit(Command::Disconnect, cx)),
                    )),
                ));
        } else {
            let mut nearby = card(dark).child(
                row("附近的设备").child(
                    Button::new("refresh")
                        .label("刷新")
                        .disabled(state.port == 0)
                        .on_click(cx.listener(|app, _, _, cx| app.submit(Command::Refresh, cx))),
                ),
            );
            if let Some(reason) = &state.discovery_error {
                nearby = nearby.child(row(reason.clone()));
            } else if state.nearby.is_empty() {
                nearby = nearby.child(row("请在同一网络中的另一台电脑上打开 TwinDesk。"));
            }
            let mut index = 0usize;
            for d in &state.nearby {
                let os = match d.platform {
                    Platform::Mac => "macOS",
                    Platform::Windows => "Windows",
                };
                for &addr in &d.addresses {
                    nearby = nearby.child(
                        row(format!(
                            "{} · {os}{}",
                            d.name,
                            if d.invited { " · 邀请你连接" } else { "" }
                        ))
                        .child(addr.to_string())
                        .child(
                            Button::new(("connect", index))
                                .label("连接")
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.submit(Command::Connect(addr), cx)
                                })),
                        ),
                    );
                    index += 1;
                }
            }
            body = body.child(nearby).child(
                card(dark).child(row("按地址连接")).child(
                    div()
                        .h_flex()
                        .gap(px(8.))
                        .pb(px(10.))
                        .child(div().flex_1().min_w_0().child(Input::new(&self.address)))
                        .child(
                            Button::new("dial")
                                .primary()
                                .label("连接")
                                .disabled(state.port == 0)
                                .on_click(cx.listener(|app, _, _, cx| app.connect(cx))),
                        )
                        .child(Button::new("cancel").label("取消").on_click(
                            cx.listener(|app, _, _, cx| app.submit(Command::Cancel, cx)),
                        )),
                ),
            );
        }
        if state.port > 0 {
            let p = &state.settings;
            let sharing = if p.recommended_sharing() {
                row("双向键鼠、文件收发与跨屏拖放").child("已开启")
            } else if !p.directory.is_absolute() {
                row("请先在「文件共享」中选择接收目录")
            } else {
                row("双向键鼠、文件收发与跨屏拖放").child(
                    Button::new("recommended-sharing")
                        .label("一键开启")
                        .disabled(self.saving)
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.save(Preferences::enable_recommended_sharing, cx)
                        })),
                )
            };
            body = body.child(card(dark).child(sharing));
        }
        let mut local = card(dark).child(row("这台电脑").child(state.name.clone()));
        if state.port > 0 {
            if !state.addresses.is_empty() {
                local = local.child(
                    row("本机 IP 地址").child(
                        state
                            .addresses
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(" · "),
                    ),
                );
            }
            local = local
                .child(row("连接端口").child(state.port.to_string()))
                .child(row("原生助手").child(if state.helper_installed {
                    "已安装"
                } else {
                    "未安装 · 键鼠与跨屏拖放不可用"
                }));
            let Some(saved) = &state.paired else {
                return body.child(local);
            };
            let mut forget = row(if self.forget {
                format!("确认忘记 {}？", saved.name)
            } else {
                format!("已配对 · {}", saved.name)
            });
            if !self.forget
                && state.peer.is_none()
                && let Some(addr) = saved.address
            {
                forget = forget.child(Button::new("redial").label("重新连接").on_click(
                    cx.listener(move |app, _, _, cx| app.submit(Command::Connect(addr), cx)),
                ));
            }
            if self.forget {
                forget = forget.child(Button::new("keep").label("取消").on_click(cx.listener(
                    |app, _, _, cx| {
                        app.forget = false;
                        cx.notify()
                    },
                )));
            }
            local = local.child(
                forget.child(
                    Button::new("forget")
                        .label(if self.forget {
                            "确认移除"
                        } else {
                            "忘记设备"
                        })
                        .on_click(cx.listener(|app, _, _, cx| {
                            if app.forget {
                                app.submit(Command::Forget, cx);
                            }
                            app.forget = !app.forget;
                            cx.notify();
                        })),
                ),
            );
        }
        body.child(local)
    }

    fn speed(
        &self,
        label: &'static str,
        field: fn(&mut Preferences) -> &mut u16,
        cx: &mut Context<Self>,
    ) -> Div {
        let value = *field(&mut self.state.settings.clone());
        let mut control = row(format!("{label} · {value}%"));
        for (id, title, percent) in [
            (0, "−", value.saturating_sub(25).max(25)),
            (1, "默认", 100),
            (2, "+", (value + 25).min(400)),
        ] {
            control = control.child(
                Button::new((label, id as usize))
                    .label(title)
                    .disabled(self.saving || value == percent || self.state.port == 0)
                    .on_click(
                        cx.listener(move |app, _, _, cx| app.save(|p| *field(p) = percent, cx)),
                    ),
            );
        }
        control
    }

    fn arrangement(&self, cx: &mut Context<Self>) -> Div {
        let enabled = !self.saving && self.state.port != 0;
        let slot = |side: Side, label: &'static str| {
            let tile = screen_tile().id(label);
            if side == self.state.settings.side {
                tile.bg(rgb(0x0874d1))
                    .text_color(rgb(0xffffff))
                    .child(format!("对方 · {label}"))
                    .when(enabled, |tile| {
                        tile.cursor_move()
                            .on_drag(PeerScreen, |_, _, _, cx| cx.new(|_| PeerScreen))
                    })
            } else {
                tile.child(label).when(enabled, |tile| {
                    tile.cursor_pointer()
                        .hover(|style| style.bg(rgba(0x0a84ff22)))
                        .drag_over::<PeerScreen>(|style, _, _, _| style.bg(rgba(0x0a84ff44)))
                        .on_click(cx.listener(move |app, _, _, cx| app.save(|p| p.side = side, cx)))
                        .on_drop(cx.listener(move |app, _: &PeerScreen, _, cx| {
                            app.save(|p| p.side = side, cx)
                        }))
                })
            }
        };
        div()
            .v_flex()
            .items_center()
            .gap(px(6.))
            .child(slot(Side::Top, "上方"))
            .child(
                div()
                    .h_flex()
                    .gap(px(6.))
                    .child(slot(Side::Left, "左侧"))
                    .child(screen_tile().bg(rgba(0x80808022)).child("本机"))
                    .child(slot(Side::Right, "右侧")),
            )
            .child(slot(Side::Bottom, "下方"))
    }

    fn choices<T: Copy + Eq + 'static>(
        &self,
        label: &'static str,
        current: T,
        options: impl IntoIterator<Item = (&'static str, T)>,
        apply: impl Fn(&mut Preferences, T) + Copy + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut line = row(label);
        for (index, (title, option)) in options.into_iter().enumerate() {
            line = line.child(
                Button::new((label, index))
                    .label(title)
                    .when(current == option, |button| button.primary())
                    .disabled(self.saving || self.state.port == 0)
                    .on_click(cx.listener(move |app, _, _, cx| app.save(|p| apply(p, option), cx))),
            );
        }
        line
    }

    fn control(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let p = &state.settings;
        let (family, side) = p.return_key().unwrap_or_default();
        let keys = if cfg!(windows) {
            ["Alt", "Ctrl", "Shift", "Win"]
        } else {
            ["Option", "Control", "Shift", "Command"]
        };
        let sides = ["右侧", "左侧", "左右均可"];
        let mut body = div().v_flex().gap(px(14.));
        if self.page == Page::Mouse {
            body = body.child("将指针移出屏幕边缘，切换到另一台电脑。").child(
                card(dark)
                    .child(self.toggle("共享鼠标", |p| &mut p.mouse, cx))
                    .child(self.toggle("使用本机控制对方", |p| &mut p.drive, cx))
                    .child(self.toggle("允许对方控制本机", |p| &mut p.driven, cx)),
            );
            let axis = match p.side {
                Side::Left | Side::Right => "垂直偏移（向下为正）",
                Side::Top | Side::Bottom => "水平偏移（向右为正）",
            };
            let mut offset = row(format!("{axis} · {}", p.along));
            for (label, step) in [("− 20", -20), ("归零", 0), ("+ 20", 20)] {
                offset = offset.child(
                    Button::new(label)
                        .label(label)
                        .disabled(self.saving || state.port == 0)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.save(
                                |p| {
                                    p.along = if step == 0 {
                                        0
                                    } else {
                                        (p.along + step).clamp(-100000, 100000)
                                    }
                                },
                                cx,
                            )
                        })),
                );
            }
            body = body.child(
                card(dark)
                    .child(row("拖动蓝色屏幕或点击方位，设置对方电脑的位置。"))
                    .child(self.arrangement(cx))
                    .child(offset),
            );
            body = body.child(
                card(dark)
                    .child(self.choices(
                        "边缘阻力",
                        p.resistance_px,
                        [("无", 0), ("轻", 60), ("默认", 120), ("强", 240)],
                        |p, value| p.resistance_px = value,
                        cx,
                    ))
                    .child(self.speed("本机指针速度", |p| &mut p.speed, cx))
                    .child(self.speed("本机滚动速度", |p| &mut p.scroll_speed, cx))
                    .child(self.toggle("反转滚动方向", |p| &mut p.reverse_scroll, cx))
                    .child(self.toggle("全屏时停留在本机", |p| &mut p.stay_fullscreen, cx))
                    .child(self.toggle("操作本机鼠标时收回控制权", |p| &mut p.take_back, cx)),
            );
        } else {
            body = body
                .child("在指针所在的电脑上输入。")
                .child(
                    card(dark)
                        .child(self.toggle("共享键盘", |p| &mut p.keyboard, cx))
                        .child(self.toggle(
                            "跨系统时交换 Ctrl 与 Command",
                            |p| &mut p.swap_ctrl_cmd,
                            cx,
                        ))
                        .child(row("鼠标共享").child(if p.mouse {
                            "已开启"
                        } else {
                            "请在「鼠标」中开启"
                        })),
                )
                .child(
                    card(dark)
                        .child(self.choices(
                            "双击返回本机",
                            family,
                            keys.into_iter().zip(0..),
                            move |p, i| p.hotkey = RETURN_KEYS[i][side].into(),
                            cx,
                        ))
                        .child(self.choices(
                            "返回键位置",
                            side,
                            sides.into_iter().zip(0..),
                            move |p, i| p.hotkey = RETURN_KEYS[family][i].into(),
                            cx,
                        )),
                );
        }
        let mode = match state.mode {
            Mode::Home => "在本机",
            Mode::Driving => "正在控制对方",
            Mode::Driven => "由对方控制",
        };
        body = body.child(
            card(dark).child(row("键盘和鼠标").child(mode)).child(
                row("收回鼠标和键盘控制权").child(
                    Button::new("home")
                        .label("返回本机")
                        .disabled(state.peer.is_none())
                        .on_click(cx.listener(|app, _, _, cx| app.action(Action::Home, cx))),
                ),
            ),
        );
        if !state.helper_installed {
            body = body.child("请安装原生助手，并在系统设置中授予输入控制权限。");
        } else if p.mouse {
            let emergency = if cfg!(windows) {
                "Ctrl+Alt+Win+Esc"
            } else {
                "Control+Option+Command+Esc"
            };
            body = body.child(format!(
                "双击 {} 键（{}）返回本机；紧急停止请按 {emergency}。",
                keys[family], sides[side]
            ));
        }
        body.child(state.input.clone())
    }

    fn professional(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let pro = &state.professional;
        let connected = state.peer.is_some() || state.code.is_some();
        let (operation, label) = if pro.enabled {
            (ProOperation::Disable, "关闭并移除服务")
        } else {
            (ProOperation::Enable, "启用已登录模式")
        };
        let route = if state.via_service {
            "已连接 Full KVM"
        } else if state.peer.is_none() {
            "等待设备连接"
        } else if !state.settings.mouse || !(state.settings.drive || state.settings.driven) {
            "未开启鼠标共享或控制方向"
        } else if pro.active {
            "尚未接通服务，请检查状态后重连"
        } else {
            "普通模式"
        };
        let refresh = Button::new("pro-refresh")
            .label("刷新")
            .disabled(pro.busy || state.port == 0)
            .on_click(cx.listener(|app, _, _, cx| {
                app.submit(Command::Professional(ProOperation::Refresh), cx)
            }));
        let change = Button::new("pro-change")
            .label(label)
            .disabled(pro.busy || !pro.available || connected || state.port == 0)
            .on_click(
                cx.listener(move |app, _, _, cx| app.submit(Command::Professional(operation), cx)),
            );
        let mut body = div().v_flex().gap(px(14.))
            .child("TwinDesk Professional · Windows")
            .child("登录 Windows 后，使用另一台电脑的键鼠操作管理员窗口、UAC 提示和锁屏，或按 Ctrl+Alt+Del。")
            .child(card(dark)
                .child(row(pro.message.clone()).child(refresh))
                .child(row("当前键鼠通道").child(route)))
            .child("开启后，允许控制本机的已配对电脑也能确认管理员提示。启用和关闭都需要在本机获得管理员批准。")
            .child(card(dark).child(row("已登录模式").child(change)));
        if connected {
            body = body.child("更改模式前，请先到「连接」页断开连接或取消配对。");
        }
        if !state.input.is_empty() {
            body = body.child(state.input.clone());
        }
        body.child("重启或注销后，需先在本机登录 Windows 并打开 TwinDesk。")
    }

    fn clipboard(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let p = &self.state.settings;
        div()
            .v_flex()
            .gap(px(14.))
            .child("在一台电脑上复制，在另一台电脑上粘贴。")
            .child(
                card(dark)
                    .child(self.toggle("共享剪贴板", |p| &mut p.clipboard, cx))
                    .child(self.toggle("发送本机剪贴板", |p| &mut p.send_clip, cx))
                    .child(self.toggle("接收对方的剪贴板", |p| &mut p.receive_clip, cx)),
            )
            .child(
                card(dark)
                    .child(self.toggle("同步图片", |p| &mut p.pictures, cx))
                    .child(self.toggle(
                        "立即同步（关闭时仅在切换电脑时同步）",
                        |p| &mut p.instant,
                        cx,
                    )),
            )
            .child(Textarea::new(&self.draft).h(px(80.)))
            .child(
                div()
                    .h_flex()
                    .gap(px(8.))
                    .child(div().flex_1().child(self.state.clipboard.clone()))
                    .child(
                        Button::new("copy")
                            .label("写入本机剪贴板")
                            .primary()
                            .disabled(self.state.peer.is_none() || !p.clipboard)
                            .on_click(cx.listener(|app, _, _, cx| {
                                let text = app.draft.read(cx).value().to_string();
                                app.action(Action::Copy(text), cx);
                            })),
                    ),
            )
    }

    fn files(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let p = &state.settings;
        let disabled = state.peer.is_none() || !p.send_files;
        let mut paste = row("文件剪贴板").child(
            Button::new("copy-files")
                .label("复制给对方")
                .disabled(disabled || !p.clipboard || !p.send_clip)
                .on_click(cx.listener(|app, _, _, cx| app.copy_files(cx))),
        );
        if let Some((token, count)) = &state.paste {
            let token = token.clone();
            paste = paste.child(
                Button::new("paste-files")
                    .primary()
                    .label(format!("粘贴 {count} 个文件"))
                    .disabled(
                        !p.clipboard || !p.receive_clip || !p.receive_files || state.peer.is_none(),
                    )
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.action(Action::PasteFiles(token.clone()), cx)
                    })),
            );
        }
        div()
            .v_flex()
            .gap(px(14.))
            .child(
                div()
                    .id("send-zone")
                    .v_flex()
                    .items_center()
                    .justify_center()
                    .w_full()
                    .min_h(px(132.))
                    .gap(px(16.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(rgba(0x0a84ff77))
                    .drag_over::<ExternalPaths>(move |style, _, _, _| {
                        if disabled {
                            style
                        } else {
                            style.bg(rgba(0x0a84ff22)).border_color(rgb(0x0a84ff))
                        }
                    })
                    .on_drop(cx.listener(|app, paths: &ExternalPaths, _, cx| {
                        app.send(paths.paths().to_vec(), cx)
                    }))
                    .child(if state.peer.is_none() {
                        "连接后即可发送文件"
                    } else if !p.send_files {
                        "请开启发送文件"
                    } else {
                        "将文件或文件夹拖到这里发送"
                    })
                    .child(
                        div().h_flex().gap(px(8.)).children(
                            [
                                ("选择文件…", Choose::Files),
                                ("选择文件夹…", Choose::Folders),
                            ]
                            .map(|(label, kind)| {
                                Button::new(label).label(label).disabled(disabled).on_click(
                                    cx.listener(move |app, _, _, cx| app.choose(kind, cx)),
                                )
                            }),
                        ),
                    ),
            )
            .child(
                card(dark)
                    .child(self.toggle("发送文件", |p| &mut p.send_files, cx))
                    .child(if p.directory.is_absolute() {
                        self.toggle("接收对方的文件", |p| &mut p.receive_files, cx)
                    } else {
                        row("请先选择接收文件夹，再开启文件接收")
                    })
                    .child(row(format!("保存到：{}", p.directory.display())).child(
                        Button::new("directory").label("更改…").disabled(self.saving || state.port == 0).on_click(
                            cx.listener(|app, _, _, cx| app.choose(Choose::Destination, cx)),
                        ),
                    ))
                    .child(self.toggle("在电脑间拖动文件", |p| &mut p.edge_drag, cx)),
            )
            .child(card(dark).child(paste)
                .child(self.toggle("使用系统文件快捷键", |p| &mut p.file_shortcuts, cx))
                .child(div().pb(px(10.)).text_size(px(12.)).child(if !p.clipboard {
                    "请先在「剪贴板」开启共享，并允许相应的文件和剪贴板方向。"
                } else if p.file_shortcuts {
                    "在本机复制文件后，按 Ctrl+Alt+C 共享清单；收到清单后，按 Ctrl+Alt+V 粘贴到接收目录。Mac 上 Alt 为 Option。仅在键鼠位于本机时生效。"
                } else {
                    "先在系统中复制文件，再点「复制给对方」。对方点击粘贴后，文件才传到接收目录。"
                }))
                .when_some(self.shortcuts.error, |card, message| card.child(row(message))))
            .child(if !p.edge_drag {
                "跨屏拖放已关闭，仍可使用上方发送区。"
            } else if !p.mouse || !(p.drive || p.driven) {
                "请开启共享鼠标，并至少选择一个控制方向。"
            } else if !p.send_files {
                "拖到对方需开启发送文件。"
            } else if !state.helper_installed {
                "跨屏拖放需要安装原生助手。"
            } else if state.peer.is_none() {
                "连接后，按住文件拖过屏幕边缘即可发送。"
            } else if !state.can_drag_to_peer {
                "对方尚未允许拖入，请检查对方的鼠标控制、接收文件和跨屏拖放设置。"
            } else if !p.drive {
                "对方控制本机时，可以选中本机文件并拖回对方屏幕。"
            } else {
                "对方已允许拖入。按住文件拖过屏幕边缘，在目标文件夹松开。"
            })
            .child(
                card(dark).child(
                    row(if state.files.is_empty() {
                        "文件传输".to_owned()
                    } else {
                        state.files.clone()
                    })
                    .when(state.sending, |row| {
                        let pause = !state.paused;
                        row.child(Button::new("pause-files")
                            .label(if pause { "暂停发送" } else { "继续发送" })
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.action(Action::PauseFiles(pause), cx)
                            })))
                    })
                    .child(
                        Button::new("cancel-files")
                            .label("取消全部传输")
                            .disabled(state.peer.is_none())
                            .on_click(
                                cx.listener(|app, _, _, cx| app.action(Action::CancelFiles, cx)),
                            ),
                    ),
                ).when_some(state.last_received.clone(), |card, path| {
                    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    card.child(row(format!("最近接收：{name}")).child(
                        Button::new("reveal-received")
                            .label("在文件夹中显示")
                            .on_click(cx.listener(move |_, _, _, cx| cx.reveal_path(&path))),
                    ))
                }),
            )
            .child(state.drag.clone())
    }

    fn content(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let title = TABS.iter().find(|t| t.0 == self.page).unwrap().1;
        let mut content = div()
            .v_flex()
            .w_full()
            .max_w(px(980.))
            .px(px(28.))
            .pt(px(if cfg!(windows) { 24. } else { 42. }))
            .pb(px(28.))
            .gap(px(16.))
            .child(
                div()
                    .h_flex()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(FontWeight::BOLD)
                            .child(title),
                    )
                    .child(div().text_size(px(12.)).child(state.connection.clone())),
            );
        for message in [&state.warning, &self.message] {
            if !message.is_empty() {
                content = content.child(card(dark).child(row(message.clone())));
            }
        }
        content.child(match self.page {
            Page::Connection => self.connection(dark, cx),
            Page::Mouse | Page::Keyboard => self.control(dark, cx),
            Page::Professional => self.professional(dark, cx),
            Page::Clipboard => self.clipboard(dark, cx),
            Page::Files => self.files(dark, cx),
        })
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let mut sidebar = div()
            .v_flex()
            .flex_shrink_0()
            .w(px(220.))
            .h_full()
            .px(px(10.))
            .bg(rgba(if dark { 0xffffff08 } else { 0xffffff55 }))
            .border_r_1()
            .border_color(rgba(0x80808025))
            .child(
                div()
                    .h(px(if cfg!(windows) { 16. } else { 46. }))
                    .w_full()
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move()),
            )
            .child(
                div()
                    .h_flex()
                    .gap(px(14.))
                    .pl(px(4.))
                    .pt(px(6.))
                    .pb(px(20.))
                    .child(img(LOGOS[usize::from(dark)].clone()).size(px(60.)))
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::BOLD)
                                    .child("TwinDesk"),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .gap(px(6.))
                                    .child(div().size(px(7.)).rounded_full().bg(rgb(
                                        if self.state.peer.is_some() {
                                            0x30b94d
                                        } else {
                                            0xa1a1a6
                                        },
                                    )))
                                    .child(div().text_size(px(12.)).truncate().child(
                                        self.state.peer.as_deref().unwrap_or("未连接").to_string(),
                                    )),
                            ),
                    ),
            );
        for (index, (page, label, a, b, _)) in TABS.into_iter().enumerate() {
            if page == Page::Professional && !cfg!(windows) {
                continue;
            }
            if matches!(page, Page::Mouse | Page::Clipboard) {
                sidebar = sidebar.child(div().h(px(10.)));
            }
            let active = self.page == page;
            sidebar = sidebar.child(
                div()
                    .id(label)
                    .h_flex()
                    .h(px(30.))
                    .gap(px(8.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .bg(rgba(if active { 0x0a84ff55 } else { 0 }))
                    .hover(move |s| if active { s } else { s.bg(rgba(0x80808020)) })
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.page = page;
                        app.forget = false;
                        app.message.clear();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .h_flex()
                            .justify_center()
                            .size(px(22.))
                            .rounded(px(6.))
                            .bg(gradient(a, b, 180.))
                            .child(img(TAB_ICONS[index].clone()).size(px(14.))),
                    )
                    .child(label),
            );
        }
        div()
            .flex()
            .size_full()
            .text_size(px(13.))
            .text_color(rgb(if dark { 0xf5f5f7 } else { 0x1d1d1f }))
            .bg(if dark {
                gradient(0x162435, 0x21202c, 135.)
            } else {
                gradient(0xc6e1ff, 0xf0effc, 135.)
            })
            .child(sidebar)
            .child(
                div()
                    .id(("content", self.page as usize))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .child(self.content(dark, cx)),
            )
    }
}
