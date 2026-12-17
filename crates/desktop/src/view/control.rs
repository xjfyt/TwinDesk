use super::*;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};

#[derive(Clone)]
struct PeerScreen;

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

fn peer_tile() -> Div {
    screen_tile()
        .bg(rgb(0x8e8e93))
        .text_color(rgb(0xffffff))
        .child("对方")
}

impl Render for PeerScreen {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        peer_tile()
    }
}

const KEYS: [&str; 4] = if cfg!(windows) {
    ["Alt", "Ctrl", "Shift", "Win"]
} else {
    ["Option", "Control", "Shift", "Command"]
};
const SIDES: [&str; 3] = ["右侧", "左侧", "左右均可"];

impl Desktop {
    fn speed(
        &self,
        dark: bool,
        label: &'static str,
        field: fn(&mut Preferences) -> &mut u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let value = *field(&mut self.state.settings.clone());
        let app = cx.weak_entity();
        // Moving the thumb previews the value; only release writes preferences.
        let slider = window.use_keyed_state(
            (label, value as usize),
            cx,
            |_, cx: &mut Context<SliderState>| {
                cx.subscribe_self(move |_, event: &SliderEvent, cx| {
                    if let SliderEvent::Release(new) = event {
                        let _ = app
                            .update(cx, |app, cx| app.save(|p| *field(p) = new.end() as u16, cx));
                    }
                })
                .detach();
                SliderState::new()
                    .min(25.)
                    .max(400.)
                    .step(25.)
                    .default_value(value as f32)
            },
        );
        let disabled = self.saving || self.state.port == 0;
        let step = |id, title: &'static str, percent| {
            button((label, id as usize), title)
                .disabled(disabled || value == percent)
                .on_click(cx.listener(move |app, _, _, cx| app.save(|p| *field(p) = percent, cx)))
        };
        line()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().child(label))
            .child(step(0, "−", value.saturating_sub(25).max(25)))
            .child(
                div().w(relative(0.28)).max_w(px(180.)).child(
                    Slider::new(&slider)
                        .accessibility_label(label)
                        .disabled(disabled),
                ),
            )
            .child(step(1, "+", (value + 25).min(400)))
            .child(
                hint(dark, format!("{:.0}%", slider.read(cx).value().end()))
                    .w(px(38.))
                    .text_right(),
            )
            .child(step(2, "默认", 100))
    }

    fn arrangement(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let enabled = !self.saving && self.state.port != 0;
        let p = &self.state.settings;
        let slot = |side: Side, label: &'static str| {
            if side == p.side {
                peer_tile().id(label).when(enabled, |tile| {
                    tile.cursor_move()
                        .hover(|s| s.bg(rgb(0x7c7c82)))
                        .on_drag(PeerScreen, |_, _, _, cx| cx.new(|_| PeerScreen))
                })
            } else {
                screen_tile()
                    .id(label)
                    .border_dashed()
                    .border_color(rgba(0x80808060))
                    .text_color(muted(dark))
                    .text_size(px(12.))
                    .font_weight(FontWeight::NORMAL)
                    .child(label)
                    .when(enabled, |tile| {
                        tile.cursor_pointer()
                            .hover(|style| style.bg(rgba(0x0a84ff22)))
                            .drag_over::<PeerScreen>(|style, _, _, _| {
                                style.bg(rgba(0x0a84ff44)).border_color(rgb(ACCENT))
                            })
                            .on_click(
                                cx.listener(move |app, _, _, cx| app.save(|p| p.side = side, cx)),
                            )
                            .on_drop(cx.listener(move |app, _: &PeerScreen, _, cx| {
                                app.save(|p| p.side = side, cx)
                            }))
                    })
            }
        };
        let axis = match p.side {
            Side::Left | Side::Right => "垂直偏移（向下为正）",
            Side::Top | Side::Bottom => "水平偏移（向右为正）",
        };
        let mut offset = row(format!("{axis} · {}", p.along)).gap(px(6.));
        for (label, step) in [("− 20", -20), ("归零", 0), ("+ 20", 20)] {
            let next = if step == 0 {
                0
            } else {
                (p.along + step).clamp(-100000, 100000)
            };
            offset = offset.child(
                button(label, label)
                    .disabled(!enabled || next == p.along)
                    .on_click(cx.listener(move |app, _, _, cx| app.save(|p| p.along = next, cx))),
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
                    .gap(px(5.))
                    .child(slot(Side::Left, "左侧"))
                    .child(
                        screen_tile()
                            .bg(rgb(ACCENT))
                            .text_color(rgb(0xffffff))
                            .child("本机"),
                    )
                    .child(slot(Side::Right, "右侧")),
            )
            .child(slot(Side::Bottom, "下方"))
            .child(hint(dark, "拖动灰色屏幕或点按方位，设置对方电脑的位置。").mt(px(5.)));
        rows(dark, [map, offset])
    }

    pub(super) fn choices<T: Copy + Eq + 'static>(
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
            Mode::Home => "键鼠在本机",
            Mode::Driving => "正在控制对方",
            Mode::Driven => "由对方控制",
        };
        let emergency = if cfg!(windows) {
            "Ctrl+Alt+Win+Esc"
        } else {
            "Control+Option+Command+Esc"
        };
        let help = if !state.helper_installed {
            "请安装原生助手，并在系统设置中授予输入控制权限。".to_owned()
        } else if !p.mouse {
            "请在「鼠标」页开启共享鼠标。".to_owned()
        } else {
            format!(
                "双击 {} 键（{}）返回本机。紧急停止：{emergency}。",
                KEYS[family], SIDES[side]
            )
        };
        let status = details(dark, mode, help).when(!state.input.is_empty(), |el| {
            el.child(hint(dark, state.input.clone()))
        });
        card(dark).child(
            line().child(status).child(
                button("home", "返回本机")
                    .disabled(state.peer.is_none())
                    .on_click(cx.listener(|app, _, _, cx| app.action(Action::Home, cx))),
            ),
        )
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
                self.toggle("使用本机控制对方", |p| &mut p.drive, cx),
                self.toggle("允许对方控制本机", |p| &mut p.driven, cx),
            ],
        );
        let feel = rows(
            dark,
            [
                self.choices(
                    dark,
                    "边缘阻力",
                    p.resistance_px,
                    [("无", 0), ("轻", 60), ("默认", 120), ("强", 240)],
                    |p, value| p.resistance_px = value,
                    cx,
                ),
                self.speed(dark, "本机指针速度", |p| &mut p.speed, window, cx),
                self.speed(dark, "本机滚动速度", |p| &mut p.scroll_speed, window, cx),
                self.toggle("反转滚动方向", |p| &mut p.reverse_scroll, cx),
            ],
        );
        let more = rows(
            dark,
            [
                self.toggle("全屏时停留在本机", |p| &mut p.stay_fullscreen, cx),
                self.toggle("操作本机鼠标时收回控制权", |p| &mut p.take_back, cx),
            ],
        );
        vec![
            (
                "共享",
                stack()
                    .child(directions)
                    .child(titled("当前状态", self.input_status(dark, cx))),
            ),
            ("屏幕", titled("对方电脑的位置", self.arrangement(dark, cx))),
            ("操作手感", feel),
            ("更多", more),
        ]
    }

    pub(super) fn keyboard(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let p = &self.state.settings;
        let (family, side) = p.return_key().unwrap_or_default();
        let hotkey = rows(
            dark,
            [
                self.choices(
                    dark,
                    "双击返回本机",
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
            ],
        );
        let mouse = row("鼠标共享").child(
            button("mouse-page", if p.mouse { "已开启" } else { "前往开启" })
                .tooltip("打开鼠标设置")
                .on_click(cx.listener(|app, _, _, cx| app.navigate(Page::Mouse, cx))),
        );
        let swap = line()
            .child(details(
                dark,
                "跨系统时交换 Ctrl 与 Command",
                "在 Mac 与 Windows 之间使用熟悉的复制、粘贴快捷键。",
            ))
            .child(self.switch("交换 Ctrl 与 Command", |p| &mut p.swap_ctrl_cmd, cx));
        stack()
            .child(self.input_status(dark, cx))
            .child(titled("键盘切换", hotkey))
            .child(titled("修饰键", rows(dark, [swap, mouse])))
    }
}
