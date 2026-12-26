use super::companion::Layout;
use super::*;
use crate::shortcuts::Shortcut;
use gpui_kit::component::{
    menu::{DropdownMenu, PopupMenuItem},
    slider::{Slider, SliderEvent, SliderState},
};
use twindesk_runtime::{Bluetooth, DirectPad, InputAction};

#[derive(Clone, Copy)]
struct DraggedPeer {
    screen: PeerScreen,
    layout: Layout,
}

#[derive(Clone, Copy)]
enum PeerScreen {
    Main,
    Extra,
}

impl PeerScreen {
    fn place(self, settings: &mut Preferences, side: Side, paired: bool) {
        let (source, other) = match self {
            Self::Main => (&mut settings.side, &mut settings.companion_side),
            Self::Extra => (&mut settings.companion_side, &mut settings.side),
        };
        // Two independent settings writes would transiently overlap both targets.
        if paired && *other == side {
            *other = *source;
        }
        *source = side;
    }

    fn tile(self, name: Option<&str>, paired: bool) -> Div {
        let (label, color) = match self {
            Self::Main if paired => ("主设备", 0x456281),
            Self::Main => ("对方", 0x737379),
            Self::Extra => ("第三台", 0x287668),
        };
        screen_tile()
            .v_flex()
            .items_center()
            .bg(rgb(color))
            .text_color(rgb(0xffffff))
            .child(tr(label))
            .when_some(name.filter(|_| paired), |tile, name| {
                tile.child(
                    div()
                        .w_full()
                        .px(px(5.))
                        .text_center()
                        .truncate()
                        .text_size(px(11.))
                        .font_weight(FontWeight::NORMAL)
                        .child(name.to_owned()),
                )
            })
    }
}

// Highlight only the middle third of the edge facing this computer.
fn return_strip(side: Side) -> Div {
    let mark = div().absolute().rounded_full().bg(rgb(0xffd76a));
    let third = relative(1.0 / 3.0);
    match side {
        Side::Left => mark.right(px(1.)).top(third).w(px(4.)).h(third),
        Side::Right => mark.left(px(1.)).top(third).w(px(4.)).h(third),
        Side::Top => mark.bottom(px(1.)).left(third).h(px(4.)).w(third),
        Side::Bottom => mark.top(px(1.)).left(third).h(px(4.)).w(third),
    }
}

fn screen_tile() -> Div {
    div()
        .h_flex()
        .justify_center()
        .w(px(96.))
        .h(px(50.))
        .rounded(px(6.))
        .border_1()
        .border_color(rgba(0xffffff66))
        .font_weight(FontWeight::SEMIBOLD)
}

impl Render for PeerScreen {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.tile(None, true)
    }
}

const KEYS: [&str; 4] = if cfg!(windows) {
    ["Alt", "Ctrl", "Shift", "Win"]
} else if cfg!(target_os = "linux") {
    ["Alt", "Ctrl", "Shift", "Super"]
} else {
    ["Option", "Control", "Shift", "Command"]
};
const SIDES: [&str; 3] = ["右侧", "左侧", "左右均可"];
const MODIFIERS: [&str; 8] = if cfg!(windows) {
    [
        "左 Ctrl",
        "右 Ctrl",
        "左 Win",
        "右 Win",
        "左 Alt",
        "右 Alt",
        "左 Shift",
        "右 Shift",
    ]
} else if cfg!(target_os = "linux") {
    [
        "左 Ctrl",
        "右 Ctrl",
        "左 Super",
        "右 Super",
        "左 Alt",
        "右 Alt",
        "左 Shift",
        "右 Shift",
    ]
} else {
    [
        "左 Control",
        "右 Control",
        "左 Command",
        "右 Command",
        "左 Option",
        "右 Option",
        "左 Shift",
        "右 Shift",
    ]
};

#[derive(Clone, Copy)]
enum Scale {
    Pointer,
    Wheel,
    Resistance,
}

impl Scale {
    fn field(self, p: &mut Preferences) -> &mut u16 {
        match self {
            Self::Pointer => &mut p.speed,
            Self::Wheel => &mut p.scroll_speed,
            Self::Resistance => &mut p.resistance_px,
        }
    }
}

impl Desktop {
    fn scale(&self, dark: bool, scale: Scale, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = &self.state.settings;
        let (label, value, min, increment, default, unit) = match scale {
            Scale::Pointer => ("本机指针速度", p.speed, 25, 25, 100, "%"),
            Scale::Wheel => ("本机滚动速度", p.scroll_speed, 25, 25, 100, "%"),
            Scale::Resistance => ("边缘阻力", p.resistance_px, 0, 10, 120, " px"),
        };
        let app = cx.weak_entity();
        // Moving the thumb previews the value; only release writes preferences.
        let slider = window.use_keyed_state(
            (label, value as usize),
            cx,
            |_, cx: &mut Context<SliderState>| {
                cx.subscribe_self(move |_, event: &SliderEvent, cx| {
                    if let SliderEvent::Release(new) = event {
                        let _ = app.update(cx, |app, cx| {
                            app.save(|p| *scale.field(p) = new.end() as u16, cx)
                        });
                    }
                })
                .detach();
                SliderState::new()
                    .min(min as f32)
                    .max(400.)
                    .step(increment as f32)
                    .default_value(value as f32)
            },
        );
        let disabled = self.saving || self.state.port == 0;
        let step = |id, title: &'static str, next| {
            button((label, id as usize), title)
                .disabled(disabled || value == next)
                .on_click(
                    cx.listener(move |app, _, _, cx| app.save(|p| *scale.field(p) = next, cx)),
                )
        };
        line()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().child(tr(label)))
            .child(step(0, "−", value.saturating_sub(increment).max(min)))
            .child(
                div().w(relative(0.28)).max_w(px(180.)).child(
                    Slider::new(&slider)
                        .accessibility_label(label)
                        .disabled(disabled),
                ),
            )
            .child(step(1, "+", (value + increment).min(400)))
            .child(
                hint(dark, format!("{:.0}{unit}", slider.read(cx).value().end()))
                    .w(px(44.))
                    .text_right(),
            )
            .child(step(2, "默认", default))
    }

    fn arrangement(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let extra = self
            .file_peer
            .as_ref()
            .map(|runtime| runtime.snapshot())
            .filter(|view| view.peer.is_some());
        let layout = Layout::read(&self.state, extra.as_ref());
        let paired = extra.is_some();
        let through = paired && self.state.peer_through;
        let enabled = !self.saving
            && self.state.port != 0
            && self.state.mode == Mode::Home
            && !self.state.professional.busy
            && !self.state.alternate_input;
        let p = &self.state.settings;
        let controlling_extra = self.state.alternate_input
            && extra
                .as_ref()
                .is_some_and(|peer| peer.mode == Mode::Driving);
        let slot = |side: Side, label: &'static str| {
            let primary = p.side == side;
            let secondary = paired && p.companion_side == side;
            let tile = |screen: PeerScreen, name: Option<&str>| {
                let active = match screen {
                    PeerScreen::Main => self.state.mode == Mode::Driving,
                    PeerScreen::Extra => controlling_extra,
                };
                screen
                    .tile(name, paired)
                    .when(through, |tile| tile.relative().child(return_strip(side)))
                    .when(active, |tile| tile.border_2().border_color(rgb(ACCENT)))
                    .id(("layout-tile", screen as usize))
                    .when(enabled, |tile| {
                        tile.cursor_move()
                            .hover(|s| s.opacity(0.85))
                            .on_drag(DraggedPeer { screen, layout }, |drag, _, _, cx| {
                                cx.new(|_| drag.screen)
                            })
                    })
            };
            let group = if primary && secondary && matches!(side, Side::Top | Side::Bottom) {
                div().h_flex()
            } else {
                div().v_flex()
            };
            group
                .gap(px(4.))
                .rounded(px(6.))
                .id(label)
                .when(primary, |el| {
                    el.child(tile(
                        PeerScreen::Main,
                        Some(self.state.peer.as_deref().unwrap_or_else(|| tr("未连接"))),
                    ))
                })
                .when(secondary, |el| {
                    el.child(tile(
                        PeerScreen::Extra,
                        extra.as_ref().and_then(|peer| peer.peer.as_deref()),
                    ))
                })
                .when(!primary && !secondary, |el| {
                    el.child(
                        screen_tile()
                            .id(("layout-empty", side as usize))
                            .border_dashed()
                            .border_color(rgba(0x80808060))
                            .text_color(muted(dark))
                            .text_size(px(12.))
                            .font_weight(FontWeight::NORMAL)
                            .child(tr(label))
                            .when(enabled, |tile| {
                                tile.cursor_pointer()
                                    .hover(|style| style.bg(rgba(0x0a84ff22)))
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        app.edit_layout(
                                            layout,
                                            |p| PeerScreen::Main.place(p, side, paired),
                                            cx,
                                        )
                                    }))
                            }),
                    )
                })
                .when(enabled, |el| {
                    el.drag_over::<DraggedPeer>(|style, _, _, _| {
                        style.bg(rgba(0x0a84ff44)).opacity(0.75)
                    })
                    .on_drop(cx.listener(
                        move |app, drag: &DraggedPeer, _, cx| {
                            app.edit_layout(drag.layout, |p| drag.screen.place(p, side, paired), cx)
                        },
                    ))
                })
        };
        let axis = match p.side {
            Side::Left | Side::Right => "垂直偏移（向下为正）",
            Side::Top | Side::Bottom => "水平偏移（向右为正）",
        };
        let mut offset = row(format!("{} · {}", tr(axis), p.along)).gap(px(6.));
        for (label, step) in [("− 20", -20), ("归零", 0), ("+ 20", 20)] {
            let next = if step == 0 {
                0
            } else {
                (p.along + step).clamp(-100000, 100000)
            };
            offset = offset.child(
                button(label, label)
                    .disabled(!enabled || next == p.along)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.edit_layout(layout, |p| p.along = next, cx)
                    })),
            );
        }
        let map = div()
            .v_flex()
            .items_center()
            .gap(px(5.))
            .pt(px(14.))
            .pb(px(10.))
            .child(slot(Side::Top, "上方"))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap(px(5.))
                    .child(slot(Side::Left, "左侧"))
                    .child(
                        screen_tile()
                            .bg(if controlling_extra || self.state.mode == Mode::Driving {
                                rgb(0x737379)
                            } else {
                                rgb(ACCENT)
                            })
                            .text_color(rgb(0xffffff))
                            .child(tr("本机")),
                    )
                    .child(slot(Side::Right, "右侧")),
            )
            .child(slot(Side::Bottom, "下方"))
            .when(through, |el| el.child(hint(dark, "黄色短线标出快速穿屏区域。").mt(px(5.))))
            .when(paired && self.state.peer.is_some() && p.side==p.companion_side, |el| {
                el.child(hint(dark,companion::split_hint(p.side,self.state.edge_enabled)).mt(px(5.)))
            })
            .child(hint(dark, if self.state.alternate_input || self.state.mode != Mode::Home {
                "请先返回本机再调整布局。"
            } else if paired {
                "拖动任一设备调整方位，拖到另一台上可交换位置。点按空位移动主设备。偏移只影响主设备。"
            } else {
                "拖动灰色屏幕或点按方位，设置对方电脑的位置。"
            }).mt(px(5.)));
        rows(dark, [map, offset]).when_some(extra, |panel, peer| {
            panel
                .child(divider(dark))
                .child(self.companion_controls(dark, &peer, cx))
                .when(!peer.warning.is_empty(), |panel| {
                    panel.child(note(peer.warning, true))
                })
        })
    }

    pub(crate) fn choices<T: Copy + Eq + 'static>(
        &self,
        dark: bool,
        label: &'static str,
        current: T,
        options: impl IntoIterator<Item = (&'static str, T)>,
        apply: impl Fn(&mut Preferences, T) + Copy + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut group = segments(dark);
        for (index, (title, option)) in options.into_iter().enumerate() {
            group = group.child(
                segment((label, index), title, current == option, dark)
                    .disabled(self.saving || self.state.port == 0)
                    .on_click(cx.listener(move |app, _, _, cx| app.save(|p| apply(p, option), cx))),
            );
        }
        row(label).child(group)
    }

    fn input_status(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let p = &state.settings;
        let (family, side) = p.return_key().unwrap_or_default();
        let mode = match state.mode {
            _ if state.alternate_input && p.language == 1 => "Input assigned to another connection",
            _ if state.alternate_input => "键鼠已切换到其他连接",
            Mode::Home => "键鼠在本机",
            Mode::Driving => "正在控制对方",
            Mode::Driven => "由对方控制",
        };
        let emergency = if state.via_service && state.mode == Mode::Driven {
            "Ctrl+Alt+Win+Esc".into()
        } else {
            Shortcut::Emergency.label(p)
        };
        let help = if !state.helper_installed {
            "请安装原生助手，并在系统设置中授予输入控制权限。".to_owned()
        } else if !(p.mouse || p.keyboard && p.hotkey_switch == 2) {
            "请开启共享鼠标，或在「键盘」页选择仅切换键盘。".to_owned()
        } else if p.language == 1 {
            let side = ["right", "left", "either side"][side];
            format!(
                "Double-tap {} ({side}) to return. Emergency stop: {emergency}.",
                KEYS[family]
            )
        } else {
            format!(
                "双击 {} 键（{}）返回本机。紧急停止：{emergency}。",
                KEYS[family], SIDES[side]
            )
        };
        let status = details(dark, mode, help).when(!state.input.is_empty(), |el| {
            el.child(hint(dark, state.input.clone()))
        });
        let locked = state.controls.locked;
        let lock_label = match (locked, p.language == 1) {
            (true, true) => "Unlock",
            (false, true) => "Stay here",
            (true, false) => "解除锁定",
            (false, false) => "锁定在本机",
        };
        card(dark).child(
            line().child(status).child(
                button("local-lock", lock_label)
                    .disabled(state.peer.is_none() || state.alternate_input)
                    .on_click(cx.listener(move |app, _, _, cx| app.action(Action::Input(InputAction::Lock(!locked)), cx))),
            ).child(
                button("home", "返回本机")
                    .disabled(state.peer.is_none())
                    .on_click(cx.listener(|app, _, _, cx| app.action(Action::Home, cx))),
            ),
        ).when(locked, |card| card.child(hint(dark, if p.language == 1 {
            "Input stays on this computer until you unlock or disconnect. Clipboard and files remain available."
        } else {
            "已暂停双向键鼠切换，文件和剪贴板仍可共享。解除锁定或断开连接后恢复。"
        }).pb(px(8.))))
    }

    fn direct_pad(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let controls = &self.state.controls;
        let english = self.state.settings.language == 1;
        let title = if english {
            "Gamepad forwarding"
        } else {
            "手柄直通"
        };
        let help = match (controls.direct, english) {
            (DirectPad::Idle, false) if cfg!(windows) => {
                "发送 XInput 手柄。对方要在本页同意接收。Windows 接收端需已有 ViGEmBus，Linux 需有 uinput 权限。"
            }
            (DirectPad::Idle, true) if cfg!(windows) => {
                "Forward XInput after approval on this page. Receiving requires ViGEmBus on Windows or uinput access on Linux."
            }
            (DirectPad::Idle, false) => "等待 Windows 端发起直通。接收时需有 /dev/uinput 权限。",
            (DirectPad::Idle, true) => {
                "Waiting for a Windows controller. Receiving requires /dev/uinput access."
            }
            (DirectPad::Waiting, false) => "已请求直通，等待对方确认。25 秒内未确认将自动取消。",
            (DirectPad::Waiting, true) => {
                "Waiting for peer approval. This request expires in 25 seconds."
            }
            (DirectPad::Incoming, false) if controls.feedback_requested => {
                "如需回传振动，请先允许，再选择模拟设备。授权仅在本次直通有效。"
            }
            (DirectPad::Incoming, true) if controls.feedback_requested => {
                "To send rumble back, allow it before choosing a device. Permission applies once."
            }
            (DirectPad::Incoming, false) => {
                "对方申请使用本机虚拟手柄。选择模拟的设备，仅允许本次连接。"
            }
            (DirectPad::Incoming, true) => {
                "The peer wants to control a virtual gamepad here. Choose a device to allow once."
            }
            (DirectPad::Starting, false) => "正在等待本机虚拟手柄就绪…",
            (DirectPad::Starting, true) => "Waiting for the local virtual gamepad…",
            (DirectPad::Sending, false) => "正在发送按键、摇杆和扳机状态。键鼠留在本机。",
            (DirectPad::Sending, true) => {
                "Sending buttons, sticks and triggers. Mouse and keyboard stay here."
            }
            (DirectPad::Receiving, false) => "正在接收对方的手柄输入。停止时会移除虚拟设备。",
            (DirectPad::Receiving, true) => {
                "Receiving gamepad input. Stop to remove the virtual device."
            }
        };
        let mut item = line().child(details(dark, title, help));
        let token = controls.pad_token;
        if controls.feedback_enabled && controls.direct != DirectPad::Incoming {
            item = item.child(hint(
                dark,
                if english {
                    "Rumble on"
                } else {
                    "振动已开启"
                },
            ));
        }
        if controls.direct == DirectPad::Idle {
            if cfg!(windows) {
                if controls.pad_feedback {
                    item = item.child(
                        button(
                            "pad-rumble",
                            if english {
                                "Send with rumble"
                            } else {
                                "发送并允许振动"
                            },
                        )
                        .disabled(
                            !controls.pad_peer
                                || !controls.can_take
                                || self.state.mode != Mode::Home,
                        )
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.action(Action::Input(InputAction::SendPadWithFeedback), cx)
                        })),
                    );
                }
                item = item.child(
                    button(
                        "pad-forward",
                        if english {
                            "Send gamepad"
                        } else {
                            "发送手柄"
                        },
                    )
                    .disabled(
                        !controls.pad_peer || !controls.can_take || self.state.mode != Mode::Home,
                    )
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.action(Action::Input(InputAction::SendPad), cx)
                    })),
                );
            }
            return item;
        }
        if controls.direct == DirectPad::Incoming {
            if controls.feedback_requested {
                let enabled = controls.feedback_enabled;
                let label = match (enabled, english) {
                    (false, false) => "允许振动回传",
                    (true, false) => "取消振动回传",
                    (false, true) => "Allow rumble",
                    (true, true) => "Disable rumble",
                };
                item = item.child(
                    button("pad-allow-rumble", label)
                        .disabled(self.state.mode != Mode::Home)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.action(
                                Action::Input(InputAction::PadFeedback {
                                    token,
                                    enabled: !enabled,
                                }),
                                cx,
                            )
                        })),
                );
            }
            for (id, label, ds4) in [("pad-xbox", "Xbox 360", false), ("pad-ds4", "DS4", true)] {
                item = item.child(
                    button(id, label)
                        .disabled(self.state.mode != Mode::Home)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.action(Action::Input(InputAction::ApprovePad { token, ds4 }), cx)
                        })),
                );
            }
        }
        let stop = match (controls.direct, english) {
            (DirectPad::Incoming, false) => "拒绝",
            (DirectPad::Incoming, true) => "Decline",
            (_, false) => "停止",
            (_, true) => "Stop",
        };
        item.child(
            button("pad-stop", stop).on_click(cx.listener(move |app, _, _, cx| {
                app.action(Action::Input(InputAction::StopPad(token)), cx)
            })),
        )
    }

    fn display_routes(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let controls = &self.state.controls;
        let english = self.state.settings.language == 1;
        let can_take =
            controls.can_take && self.state.mode == Mode::Home && !self.state.alternate_input;
        let generation = controls.generation;
        let mut items = vec![
            row(if english {
                "Control this peer"
            } else {
                "直接控制对方"
            })
            .child(
                button("take-peer", if english { "Switch" } else { "切换到对方" })
                    .disabled(!can_take)
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.action(Action::Input(InputAction::Take), cx)
                    })),
            ),
        ];
        #[cfg(windows)]
        items.push(line()
            .child(details(dark, if english { "Gamepad pointer" } else { "手柄控制指针" },
                if english { "XInput · Left stick to move, A/B to click, Back to return. Local mouse and keyboard stay here." }
                else { "XInput 手柄左摇杆移动，A / B 左右点击，Back 返回。本机键鼠仍可使用。" }))
            .child(button("gamepad-control", if english { "Use gamepad" } else { "用手柄控制" })
                .disabled(!can_take || self.state.via_service)
                .on_click(cx.listener(|app, _, _, cx| app.action(Action::Input(InputAction::Gamepad), cx)))));
        if cfg!(any(windows, target_os = "linux")) {
            items.push(self.direct_pad(dark, cx));
        }
        if !cfg!(target_os = "linux") {
            let active = !matches!(controls.bluetooth, Bluetooth::Off | Bluetooth::Failed);
            let help = match (controls.bluetooth, english) {
                (Bluetooth::Off, false) => {
                    "双方开启后下次跨屏使用蓝牙。限普通桌面，至少一端使用 Windows，文件仍走局域网。"
                }
                (Bluetooth::Off, true) => {
                    "Enable on both standard desktops, at least one on Windows. Files stay on the LAN."
                }
                (Bluetooth::Waiting, false) => "等待对方开启蓝牙键鼠，当前仍走局域网。",
                (Bluetooth::Waiting, true) => {
                    "Waiting for the peer to enable Bluetooth input. Input still uses the LAN."
                }
                (Bluetooth::Connecting, false) => "正在连接并验证蓝牙通道，当前仍走局域网。",
                (Bluetooth::Connecting, true) => {
                    "Connecting and verifying Bluetooth. Input still uses the LAN."
                }
                (Bluetooth::Ready, false) => {
                    "蓝牙通道已就绪，从下一次接管开始使用。关闭时将收回蓝牙控制。"
                }
                (Bluetooth::Ready, true) => {
                    "Bluetooth ready for the next switch. Turning it off ends Bluetooth control."
                }
                (Bluetooth::Failed, false) => {
                    "蓝牙不可用，已回退到局域网。请检查两端蓝牙权限和距离。"
                }
                (Bluetooth::Failed, true) => {
                    "Back on the LAN. Check Bluetooth permissions and range on both computers."
                }
            };
            let label = match (active, english) {
                (true, true) => "Turn off",
                (true, false) => "关闭",
                (false, true) => "Enable",
                (false, false) => "开启",
            };
            items.push(
                line()
                    .child(details(
                        dark,
                        if english {
                            "Bluetooth input · Experimental"
                        } else {
                            "蓝牙键鼠 · 实验性"
                        },
                        help,
                    ))
                    .child(
                        button("ble-input", label)
                            .disabled(
                                !active
                                    && (self.state.mode != Mode::Home
                                        || self.state.peer.is_none()
                                        || self.state.via_service
                                        || !self.state.settings.mouse
                                        || !controls.bluetooth_available
                                        || controls.locked),
                            )
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.action(Action::Input(InputAction::Bluetooth(!active)), cx)
                            })),
                    ),
            );
        }
        if !controls.displays_available {
            items.push(hint(dark, if english {
                "Individual displays require two connected Windows or macOS desktops in standard mode."
            } else {
                "连接后，双方使用普通模式的 Windows 或 macOS 助手时，可指定显示器和跨屏边缘。"
            }).py(px(8.)));
            return rows(dark, items);
        }
        let peer = if english { "Peer" } else { "对方" };
        let here = if english { "Local" } else { "本机" };
        let disabled = self.state.mode != Mode::Home;
        for (target, d) in controls.remote.iter().enumerate() {
            items.push(
                row(format!(
                    "{peer} {} · {} × {}  ({}, {})",
                    target + 1,
                    d.w,
                    d.h,
                    d.x,
                    d.y
                ))
                .child(
                    button(
                        ("jump-screen", target),
                        if english { "Jump" } else { "跳转" },
                    )
                    .disabled(!can_take)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.action(Action::Input(InputAction::Jump { generation, target }), cx)
                    })),
                ),
            );
        }
        let side_name = |side| {
            tr(match side {
                Side::Left => "左侧",
                Side::Right => "右侧",
                Side::Top => "上方",
                Side::Bottom => "下方",
            })
        };
        let off = if english { "Off" } else { "未指定" };
        for (source, d) in controls.local.iter().enumerate() {
            let current = controls.edges[source];
            let (side, target) = current.unwrap_or((self.state.settings.side, 0));
            let app = cx.weak_entity();
            let choose_side = button(("screen-edge", source), format!("{} ▾", side_name(side)))
                .disabled(disabled || current.is_none())
                .dropdown_menu(move |mut menu, _, _| {
                    for next in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
                        let app = app.clone();
                        menu = menu.item(
                            PopupMenuItem::new(side_name(next))
                                .checked(next == side)
                                .on_click(move |_, _, cx| {
                                    let _ = app.update(cx, |app, cx| {
                                        app.action(
                                            Action::Input(InputAction::Map {
                                                generation,
                                                source,
                                                edge: Some((next, target)),
                                            }),
                                            cx,
                                        );
                                    });
                                }),
                        );
                    }
                    menu
                });
            let app = cx.weak_entity();
            let count = controls.remote.len();
            let title = move |target: Option<usize>| {
                target.map_or_else(|| off.to_owned(), |i| format!("{peer} {}", i + 1))
            };
            let choose_peer = button(
                ("screen-link", source),
                format!("{} ▾", title(current.map(|(_, t)| t))),
            )
            .disabled(disabled)
            .dropdown_menu(move |mut menu, _, _| {
                for next in std::iter::once(None).chain((0..count).map(Some)) {
                    let app = app.clone();
                    let edge = next.map(|index| (side, index));
                    menu = menu.item(
                        PopupMenuItem::new(title(next))
                            .checked(current == edge)
                            .on_click(move |_, _, cx| {
                                let _ = app.update(cx, |app, cx| {
                                    app.action(
                                        Action::Input(InputAction::Map {
                                            generation,
                                            source,
                                            edge,
                                        }),
                                        cx,
                                    );
                                });
                            }),
                    );
                }
                menu
            });
            items.push(
                line()
                    .child(details(
                        dark,
                        format!("{here} {}", source + 1),
                        format!("{} × {}  ({}, {})", d.w, d.h, d.x, d.y),
                    ))
                    .child(choose_side)
                    .child(choose_peer),
            );
        }
        items.push(hint(dark, if english {
            "Select a peer display, then a local edge. Only assigned edges cross until cleared, disconnected or displays change. Hold a modifier to cross a shared edge."
        } else {
            "先选对方显示器，再选本机边缘。指定后仅映射的边缘可跨屏。全部取消、断开连接或屏幕变化后恢复整体布局。相邻屏幕间的边缘需设置并按住跨屏键。"
        }).py(px(8.)));
        rows(dark, items)
    }

    fn choose_excluded(&self, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            directories: false,
            files: true,
            multiple: true,
            prompt: Some("添加应用".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = picker.await;
            let _ = this.update(cx, |app, cx| {
                let ext = if cfg!(windows) { "exe" } else { "app" };
                match result {
                    Ok(Ok(None)) => return,
                    Ok(Ok(Some(paths)))
                        if paths.iter().all(|path| {
                            path.extension()
                                .is_some_and(|e| e.eq_ignore_ascii_case(ext))
                        }) =>
                    {
                        let mut apps = app.state.settings.stay_apps.clone();
                        for path in paths {
                            if let Some(name) = path.file_name().and_then(|s| s.to_str())
                                && !apps.iter().any(|app| app.eq_ignore_ascii_case(name))
                            {
                                apps.push(name.to_owned());
                            }
                        }
                        if apps.len() > 64 {
                            app.message = "最多可以添加 64 个应用".into();
                        } else {
                            app.save(|p| p.stay_apps = apps, cx);
                        }
                    }
                    _ => app.message = format!("请选择 .{ext} 应用程序"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn exclusions(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        if cfg!(target_os = "linux") {
            return card(dark).child(self.toggle("全屏时停留在本机", flag!(stay_fullscreen), cx));
        }
        let disabled = self.saving || self.state.port == 0;
        let mut items = vec![
            self.toggle("全屏时停留在本机", flag!(stay_fullscreen), cx),
            line()
                .child(details(
                    dark,
                    "指定应用中停留在本机",
                    "当前台应用与列表中的文件名相同时，触边不切屏。",
                ))
                .child(
                    button("add-exclusion", "添加应用…")
                        .disabled(disabled)
                        .on_click(cx.listener(|app, _, _, cx| app.choose_excluded(cx))),
                ),
        ];
        for (i, name) in self.state.settings.stay_apps.iter().enumerate() {
            let name = name.clone();
            items.push(
                line()
                    .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                    .child(
                        button(("remove-exclusion", i), "移除")
                            .disabled(disabled)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.save(|p| p.stay_apps.retain(|s| s != &name), cx);
                            })),
                    ),
            );
        }
        rows(dark, items)
    }

    pub(super) fn mouse(
        &self,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Sections {
        let p = &self.state.settings;
        let directions = rows(
            dark,
            [
                self.toggle("使用本机控制对方", flag!(drive), cx),
                self.toggle("允许对方控制本机", flag!(driven), cx),
            ],
        );
        let edge = rows(
            dark,
            [
                self.scale(dark, Scale::Resistance, window, cx),
                if p.resistance_px == 0 {
                    row("推住边缘").child(hint(dark, "无阻力时立即切换"))
                } else {
                    self.choices(
                        dark,
                        "推住边缘",
                        p.dwell_ms,
                        [
                            ("立即", 0),
                            ("150 ms", 150),
                            ("300 ms", 300),
                            ("500 ms", 500),
                        ],
                        |p, v| p.dwell_ms = v,
                        cx,
                    )
                },
                self.choices(
                    dark,
                    "切换冷却",
                    p.cooldown_ms,
                    [("无", 0), ("250 ms", 250), ("500 ms", 500), ("1 秒", 1000)],
                    |p, v| p.cooldown_ms = v,
                    cx,
                ),
                self.choices(
                    dark,
                    "按住键跨屏",
                    p.crossing_modifier,
                    std::iter::once(("无", 0)).chain(KEYS.into_iter().zip(1..)),
                    |p, v| p.crossing_modifier = v,
                    cx,
                ),
                self.choices(
                    dark,
                    "两端预留边角",
                    p.corner_percent,
                    [("无", 0), ("3%", 3), ("5%", 5), ("10%", 10), ("20%", 20)],
                    |p, v| p.corner_percent = v,
                    cx,
                ),
            ],
        );
        let feel = rows(
            dark,
            [
                self.scale(dark, Scale::Pointer, window, cx),
                self.scale(dark, Scale::Wheel, window, cx),
                self.toggle("反转垂直滚动", flag!(reverse_scroll), cx),
                self.choices(
                    dark,
                    "水平滚动",
                    p.reverse_horizontal,
                    [
                        ("跟随垂直", None),
                        ("正常", Some(false)),
                        ("反转", Some(true)),
                    ],
                    |p, v| p.reverse_horizontal = v,
                    cx,
                ),
                self.toggle("共享触控板手势", flag!(gestures), cx),
            ],
        );
        let mut recovery = vec![
            self.toggle("操作本机鼠标时收回控制权", flag!(take_back), cx),
            self.toggle("左右摇动鼠标或触控板返回本机", flag!(shake_home), cx),
        ];
        if cfg!(windows) && p.shake_home {
            recovery.push(self.choices(
                dark,
                "摇动力度",
                p.shake_level,
                [("轻", 0), ("默认", 1), ("强", 2)],
                |p, v| p.shake_level = v,
                cx,
            ));
        }
        recovery.push(
            row("双击切屏与紧急停止").child(
                button("keys-page", "键盘设置")
                    .on_click(cx.listener(|app, _, _, cx| app.navigate(Page::Keyboard, cx))),
            ),
        );
        vec![
            (
                "共享",
                stack()
                    .child(directions)
                    .child(titled("当前状态", self.input_status(dark, cx))),
            ),
            ("屏幕", stack().child(titled("电脑布局", self.arrangement(dark, cx)))
                .child(titled(if p.language == 1 { "Display routing" } else { "指定显示器" }, self.display_routes(dark, cx)))),
            (
                "触边切换",
                stack().child(edge).when(p.crossing_modifier != 0, |el| {
                    el.child(hint(
                        dark,
                        "离开本机时按住指定键。双方共享键盘且助手支持时，从本机边缘返回也需要按住它。",
                    ))
                }),
            ),
            ("停留本机", self.exclusions(dark, cx)),
            ("操作手感", titled("使用对方的鼠标或触控板时", feel)),
            ("收回控制", rows(dark, recovery)),
        ]
    }

    fn shortcut_row(&self, shortcut: Shortcut, cx: &mut Context<Self>) -> Div {
        let label = match shortcut {
            Shortcut::Copy => "共享所选文件",
            Shortcut::Paste => "粘贴对方文件",
            Shortcut::Emergency => "紧急停止",
        };
        if let Some(focus) = self.shortcuts.recording(shortcut) {
            return row(label)
                .track_focus(focus)
                .capture_key_down(cx.listener(move |app, event: &KeyDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    if !event.is_held {
                        app.save_shortcut(shortcut, &event.keystroke, cx);
                    }
                }))
                .child(div().text_color(rgb(ACCENT)).child(tr("按下组合键…")))
                .child(
                    button(("cancel-key", shortcut as usize), "取消")
                        .on_click(cx.listener(|app, _, _, cx| app.end_recording(cx))),
                );
        }
        row(label).child(
            button(label, shortcut.label(&self.state.settings))
                .disabled(self.saving || self.state.port == 0 || self.state.mode != Mode::Home)
                .tooltip(tr("点按后录入新的组合键"))
                .on_click(
                    cx.listener(move |app, _, window, cx| {
                        app.record_shortcut(shortcut, window, cx)
                    }),
                ),
        )
    }

    fn modifier_button(&self, source: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let app = cx.weak_entity();
        let current = usize::from(self.state.settings.modifier_map[source]);
        let label = |index| match index {
            1..=8 => MODIFIERS[index - 1],
            _ => "默认",
        };
        button(("map", source), format!("{}  ▾", tr(label(current))))
            .disabled(self.saving || self.state.port == 0)
            .w(px(115.))
            .dropdown_menu(move |mut menu, _, _| {
                for index in 0..=8 {
                    let app = app.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tr(label(index)))
                            .checked(current == index)
                            .on_click(move |_, _, cx| {
                                let _ = app.update(cx, |app, cx| {
                                    app.save(|p| p.modifier_map[source] = index as u8, cx);
                                });
                            }),
                    );
                }
                menu
            })
    }

    fn modifier_rows(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let mut items = vec![
            line()
                .child(details(
                    dark,
                    "跨系统时交换 Ctrl 与 Command",
                    "接收对方键盘输入时生效。单独指定的键优先于交换规则。",
                ))
                .child(self.switch("交换 Ctrl 与 Command", flag!(swap_ctrl_cmd), cx)),
            row("对方的修饰键")
                .child(hint(dark, "左键映射").w(px(115.)).text_center())
                .child(hint(dark, "右键映射").w(px(115.)).text_center()),
        ];
        for (index, family) in ["Ctrl", "Command / Win", "Option / Alt", "Shift"]
            .into_iter()
            .enumerate()
        {
            items.push(
                row(family)
                    .child(self.modifier_button(index * 2, cx))
                    .child(self.modifier_button(index * 2 + 1, cx)),
            );
        }
        if self.state.settings.modifier_map != [0; 8] {
            items.push(
                row("恢复默认修饰键映射").child(
                    button("reset-modifiers", "重置")
                        .disabled(self.saving || self.state.port == 0)
                        .on_click(
                            cx.listener(|app, _, _, cx| app.save(|p| p.modifier_map = [0; 8], cx)),
                        ),
                ),
            );
        }
        #[cfg(windows)]
        items.push(row("切回本机后按键异常").child(
            button("open-modifier-diagnostics", "前往诊断").on_click(cx.listener(
                |app, _, _, cx| {
                    app.jump_to_section(Page::Diagnostics, "修饰键", cx);
                },
            )),
        ));
        rows(dark, items)
    }

    pub(super) fn keyboard(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let p = &self.state.settings;
        let (family, side) = p.return_key().unwrap_or_default();
        let hotkey = rows(
            dark,
            [
                self.choices(
                    dark,
                    "双击返回键",
                    family,
                    KEYS.into_iter().zip(0..),
                    move |p, i| p.hotkey = RETURN_KEYS[i][side].into(),
                    cx,
                ),
                self.choices(
                    dark,
                    "返回键位置",
                    side,
                    SIDES.into_iter().zip(0..),
                    move |p, i| p.hotkey = RETURN_KEYS[family][i].into(),
                    cx,
                ),
                self.choices(
                    dark, "在本机双击时", p.hotkey_switch,
                    [("不切换", 0), ("切到对方", 1), ("仅切键盘", 2)],
                    |p, v| p.hotkey_switch = v,
                    cx,
                ),
                hint(dark, match p.hotkey_switch {
                    1 => "鼠标共享开启时，双击直接切到对方屏幕中央，再次双击返回。手动切换不受触边限制。",
                    2 => "双方开启键盘共享后，双击只切换键盘。关闭鼠标共享后仍可使用，控制方向沿用「鼠标」设置。",
                    _ => "正在控制对方或被对方控制时，双击均可收回键鼠。",
                }).py(px(8.)),
                self.shortcut_row(Shortcut::Emergency, cx),
                hint(dark, if self.state.via_service {
                    "登录与 UAC 服务被控时，普通桌面仍使用 Ctrl+Alt+Win+Esc。紧急停止后请关闭鼠标和键盘共享，再按需开启。"
                } else {
                    "紧急停止会中断控制。要恢复，请关闭鼠标和键盘共享后再开启。"
                }).pb(px(8.)),
            ],
        );
        let mouse = row("鼠标共享").child(
            button("mouse-page", if p.mouse { "已开启" } else { "前往开启" })
                .tooltip(tr("打开鼠标设置"))
                .on_click(cx.listener(|app, _, _, cx| app.navigate(Page::Mouse, cx))),
        );
        let files = rows(dark, [
            self.toggle("使用自定义文件快捷键", flag!(file_shortcuts), cx),
            self.shortcut_row(Shortcut::Copy, cx),
            self.shortcut_row(Shortcut::Paste, cx),
            if !p.clipboard {
                line().child(hint(dark, "请先开启共享剪贴板。").flex_1()).child(
                    button("shortcut-clipboard", "剪贴板")
                        .on_click(cx.listener(|app, _, _, cx| app.navigate(Page::Clipboard, cx))),
                )
            } else {
                hint(dark, "仅在连接后、键鼠位于本机且允许对应的文件和剪贴板方向时生效。收到文件后才注册粘贴快捷键。").py(px(8.))
            },
        ]).when_some(self.shortcuts.error, |el, message| el.child(note(message, true).mb(px(10.))));
        let reset = row(if cfg!(target_os = "linux") {
            "恢复紧急停止键"
        } else {
            "恢复文件快捷键与紧急停止键"
        })
        .child(
            button("reset-shortcuts", "重置")
                .disabled(self.saving || self.state.port == 0 || self.state.mode != Mode::Home)
                .on_click(cx.listener(|app, _, _, cx| {
                    app.save(
                        |p| {
                            let defaults = Preferences::default();
                            if !cfg!(target_os = "linux") {
                                p.copy_shortcut = defaults.copy_shortcut;
                                p.paste_shortcut = defaults.paste_shortcut;
                            }
                            p.emergency_keys = defaults.emergency_keys;
                        },
                        cx,
                    )
                })),
        );
        stack()
            .child(self.input_status(dark, cx))
            .child(rows(dark, [mouse, self.toggle("输入法跟随键盘", flag!(input_source), cx)]))
            .child(titled("键盘切换", hotkey))
            .when(!cfg!(target_os = "linux"), |el| el.child(titled("文件快捷键", files)))
            .child(hint(dark, "点按组合键后，按住至少两个修饰键并按字母、数字、F1–F12、空格或 Esc。单按 Esc 取消。"))
            .child(card(dark).child(reset))
            .child(titled("修饰键", self.modifier_rows(dark, cx)))
    }
}

#[cfg(test)]
mod layout_tests {
    use super::{PeerScreen, Preferences, Side};

    #[test]
    fn dropping_on_the_other_peer_swaps_without_changing_offset() {
        let mut p = Preferences::default();
        (p.side, p.companion_side, p.along) = (Side::Top, Side::Left, 40);
        PeerScreen::Extra.place(&mut p, Side::Top, true);
        assert_eq!((p.side, p.companion_side), (Side::Left, Side::Top));
        PeerScreen::Main.place(&mut p, Side::Bottom, true);
        assert_eq!((p.side, p.companion_side), (Side::Bottom, Side::Top));
        PeerScreen::Main.place(&mut p, Side::Top, false);
        assert_eq!(p.companion_side, Side::Top);
        assert_eq!(p.along, 40);
    }
}
