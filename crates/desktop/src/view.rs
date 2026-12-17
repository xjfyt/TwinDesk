mod connection;
mod control;
mod sharing;

use super::{Choose, Desktop, Page};
use gpui_kit::{
    component::{
        Disableable, Sizable, StyledExt, Theme, button::*, scroll::ScrollableElement,
        switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};
use std::sync::{Arc, LazyLock};
use twindesk_core::{Mode, crossing::Side};
use twindesk_runtime::{Action, Command, Preferences, ProOperation, RETURN_KEYS};
use twindesk_session::discovery::Platform;

// TwinDesk 3.3.5 (C) 2026 inukaasith, GPL-3.0: mac/control.js, windows/ui-kit.js
// and the tab definitions in ui-*.js. The last group sits below a rule.
const TABS: [(Page, &str, u32, u32, &str); 7] = [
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
        "M1.5 8.5h11v8h-11z M4 11.3h1 M7 11.3h1 M10 11.3h0 M5 13.9h4 M14 5h4.5v4.5H14z M15.1 5V3.9a1.15 1.15 0 0 1 2.3 0V5",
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
    (
        Page::General,
        "通用",
        0xaeaeb2,
        0x636366,
        "M10 7a3 3 0 1 0 0 6 3 3 0 0 0 0-6z M10 2.5v2 M10 15.5v2 M2.5 10h2 M15.5 10h2 M4.7 4.7l1.4 1.4 M13.9 13.9l1.4 1.4 M4.7 15.3l1.4-1.4 M13.9 6.1l1.4-1.4",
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

// Reuse image identities during progress repaints.
static TAB_ICONS: LazyLock<[Arc<Image>; TABS.len()]> =
    LazyLock::new(|| TABS.map(|tab| icon(tab.4)));
static LOGOS: LazyLock<[Arc<Image>; 2]> = LazyLock::new(|| {
    let bytes: [&[u8]; 2] = [
        include_bytes!("../assets/sidebar-icon-light@2x.png"),
        include_bytes!("../assets/sidebar-icon@2x.png"),
    ];
    bytes.map(|png| Arc::new(Image::from_bytes(ImageFormat::Png, png.to_vec())))
});

const ACCENT: u32 = 0x0a84ff;
type Flag = fn(&mut Preferences) -> &mut bool;
type Sections = Vec<(&'static str, Div)>;

// Components (including text fields and scrollbars) use the Kit theme rather
// than the surrounding Div's foreground. Kit starts in light mode.
fn sync_theme(window: &mut Window, cx: &mut App) {
    Theme::sync_system_appearance(Some(window), cx);
    Theme::update(cx, |theme| {
        let dark = theme.is_dark();
        theme.radius = px(6.);
        theme.primary = rgb(ACCENT).into();
        theme.button_primary = theme.primary;
        theme.button_primary_hover = rgb(0x2391ff).into();
        theme.button_primary_active = rgb(0x0071e5).into();
        theme.button_primary_foreground = rgb(0xffffff).into();
        theme.switch_thumb = rgb(0xffffff).into();
        theme.switch = rgba(if dark { 0xffffff29 } else { 0x0000001f }).into();
        theme.button = rgba(if dark { 0xffffff10 } else { 0xffffff90 }).into();
        theme.button_hover = rgba(if dark { 0xffffff20 } else { 0xffffffdc }).into();
        theme.button_active = rgba(if dark { 0xffffff26 } else { 0x0000000f }).into();
    });
}

fn muted(dark: bool) -> Rgba {
    rgb(if dark { 0xa9a9b1 } else { 0x62626a })
}

fn good(dark: bool) -> Rgba {
    rgb(if dark { 0x32d74b } else { 0x30b94d })
}

fn dot(color: Rgba, size: f32) -> Div {
    div().flex_none().size(px(size)).rounded_full().bg(color)
}

fn hint(dark: bool, text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .line_height(px(17.))
        .text_color(muted(dark))
        .child(text.into())
}

fn note(text: impl Into<SharedString>, warning: bool) -> Div {
    div()
        .flex_none()
        .rounded(px(10.))
        .py(px(10.))
        .px(px(14.))
        .bg(rgba(if warning { 0xe8a10c27 } else { 0x0a84ff20 }))
        .child(text.into())
}

fn stack() -> Div {
    div().v_flex().flex_none().w_full().gap(px(16.))
}

fn titled(title: &'static str, body: Div) -> Div {
    div()
        .v_flex()
        .flex_none()
        .w_full()
        .gap(px(6.))
        .child(
            div()
                .px(px(2.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(body)
}

// Two inset edges and a very soft outer shadow, as in shared/ui-glass.css.
fn glass(dark: bool, selected: bool) -> Div {
    let (fill, light, shade, shadow) = match (dark, selected) {
        (false, false) => (0xffffff80, 0xfffffff2, 0xffffff66, 0x0000000d),
        (false, true) => (0x3299ff99, 0xfffffff2, 0xffffff66, 0x00000012),
        (true, false) => (0xffffff06, 0xffffff21, 0xffffff0a, 0x0000002e),
        (true, true) => (0x228eff74, 0xffffff33, 0xffffff0f, 0x00000033),
    };
    div().bg(rgba(fill)).shadow(vec![
        BoxShadow::new(px(1.), px(1.), rgba(light).into()).inset(),
        BoxShadow::new(px(-1.), px(-1.), rgba(shade).into()).inset(),
        BoxShadow::new(
            px(0.),
            px(if selected { 2. } else { 6. }),
            rgba(shadow).into(),
        )
        .blur_radius(px(if selected { 10. } else { 20. })),
    ])
}

pub(super) fn card(dark: bool) -> Div {
    glass(dark, false)
        .v_flex()
        .flex_none()
        .w_full()
        .rounded(px(10.))
        .px(px(14.))
}

fn divider(dark: bool) -> Div {
    div()
        .flex_none()
        .h(px(1.))
        .bg(rgba(if dark { 0xffffff10 } else { 0x00000010 }))
}

fn rows(dark: bool, items: impl IntoIterator<Item = Div>) -> Div {
    let mut group = card(dark);
    for (i, item) in items.into_iter().enumerate() {
        group = group.when(i > 0, |g| g.child(divider(dark))).child(item);
    }
    group
}

fn line() -> Div {
    div()
        .h_flex()
        .flex_none()
        .min_h(px(44.))
        .py(px(8.))
        .gap(px(12.))
}

pub(super) fn row(label: impl Into<SharedString>) -> Div {
    line().child(div().flex_1().min_w_0().child(label.into()))
}

fn details(dark: bool, label: impl Into<SharedString>, help: impl Into<SharedString>) -> Div {
    div()
        .v_flex()
        .flex_1()
        .min_w_0()
        .gap(px(1.))
        .child(label.into())
        .child(hint(dark, help))
}

fn button(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Button {
    Button::new(id)
        .small()
        .label(title)
        .flex_none()
        .text_size(px(12.))
}

fn primary(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Button {
    button(id, title).primary()
}

fn segment(id: impl Into<ElementId>, title: &'static str, active: bool, dark: bool) -> Button {
    button(id, title)
        .ghost()
        .aria_selected(active)
        .when(active, |b| {
            b.bg(rgba(if dark { 0xffffff25 } else { 0xffffffcf }))
                .shadow_sm()
        })
}

fn segments(dark: bool) -> Div {
    div()
        .h_flex()
        .flex_none()
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(8.))
        .bg(rgba(if dark { 0xffffff14 } else { 0x00000012 }))
}

fn drag_region() -> Div {
    div().when(cfg!(target_os = "macos"), |area| {
        area.on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
    })
}

impl Desktop {
    fn switch(&self, label: &'static str, field: Flag, cx: &mut Context<Self>) -> Switch {
        Switch::new(label)
            .accessibility_label(label)
            .color(rgb(ACCENT))
            .checked(*field(&mut self.state.settings.clone()))
            .disabled(self.saving || self.state.port == 0)
            .on_click(cx.listener(move |app, on: &bool, _, cx| app.save(|p| *field(p) = *on, cx)))
    }

    pub(super) fn toggle(&self, label: &'static str, field: Flag, cx: &mut Context<Self>) -> Div {
        row(label).child(self.switch(label, field, cx))
    }

    fn navigate(&mut self, page: Page, cx: &mut Context<Self>) {
        if self.page != page {
            self.page = page;
            self.forget = false;
            self.message.clear();
            cx.notify();
        }
    }

    fn sidebar(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let focus = window
            .use_keyed_state("nav-focus", cx, |_, cx| cx.focus_handle().tab_stop(true))
            .read(cx)
            .clone();
        let state = &self.state;
        let p = &state.settings;
        let has_focus = focus.is_focused(window);
        let status = if state.code.is_some() {
            "请核对配对码"
        } else if state.peer.is_some() {
            "已连接"
        } else if !state.connection.is_empty() && state.connection != "等待连接" {
            &state.connection
        } else {
            "未连接"
        };
        let color = if state.code.is_some() || state.port == 0 {
            rgb(0xffb340)
        } else if state.peer.is_some() {
            good(dark)
        } else {
            rgb(if dark { 0x6c6c70 } else { 0xa1a1a6 })
        };
        let brand = drag_region()
            .h_flex()
            .flex_none()
            .gap(px(14.))
            .pl(px(4.))
            .pr(px(8.))
            .pt(px(6.))
            .pb(px(20.))
            .child(
                img(LOGOS[usize::from(dark)].clone())
                    .flex_none()
                    .size(px(60.)),
            )
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(18.))
                            .line_height(px(22.))
                            .font_weight(FontWeight::BOLD)
                            .child("TwinDesk"),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap(px(6.))
                            .child(dot(color, 7.))
                            .child(hint(dark, status.to_owned()).min_w_0().truncate()),
                    ),
            );
        let mut nav = div().v_flex().track_focus(&focus).on_key_down(cx.listener(
            |app, event: &KeyDownEvent, _, cx| {
                let pages: Vec<_> = TABS
                    .iter()
                    .map(|t| t.0)
                    .filter(|&page| cfg!(windows) || page != Page::Professional)
                    .collect();
                let current = pages.iter().position(|&page| page == app.page).unwrap_or(0);
                let i = match event.keystroke.key.as_str() {
                    "up" | "left" => (current + pages.len() - 1) % pages.len(),
                    "down" | "right" => (current + 1) % pages.len(),
                    "home" => 0,
                    "end" => pages.len() - 1,
                    _ => return,
                };
                app.navigate(pages[i], cx);
                cx.stop_propagation();
            },
        ));
        for (index, (page, label, a, b, _)) in TABS.into_iter().enumerate() {
            if page == Page::Professional && !cfg!(windows) {
                continue;
            }
            if matches!(page, Page::Mouse | Page::Clipboard) {
                nav = nav.child(div().flex_none().h(px(10.)));
            } else if page == Page::General {
                nav = nav.child(divider(dark).m(px(8.)));
            }
            let enabled = match page {
                Page::Mouse => p.mouse,
                Page::Keyboard => p.keyboard,
                Page::Clipboard => p.clipboard,
                Page::Files => p.receive_files,
                Page::Professional => state.professional.active,
                _ => false,
            };
            let active = self.page == page;
            let handle = focus.clone();
            let item = if active { glass(dark, true) } else { div() };
            nav = nav.child(
                item.id(label)
                    .h_flex()
                    .flex_none()
                    .h(px(30.))
                    .gap(px(8.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(active && has_focus, |el| {
                        el.border_1().border_color(rgba(0x0a84ff66)).px(px(7.))
                    })
                    .when(!active, |el| {
                        el.hover(move |s| s.bg(rgba(if dark { 0xffffff10 } else { 0x0000000d })))
                    })
                    .on_click(cx.listener(move |app, _, window, cx| {
                        handle.focus(window, cx);
                        app.navigate(page, cx);
                    }))
                    .child(
                        div()
                            .h_flex()
                            .justify_center()
                            .flex_none()
                            .size(px(22.))
                            .rounded(px(6.))
                            .bg(gradient(a, b, 180.))
                            .shadow(vec![
                                BoxShadow::new(px(0.), px(1.), rgba(0xffffff38).into()).inset(),
                            ])
                            .child(img(TAB_ICONS[index].clone()).size(px(14.))),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .when(enabled, |el| el.child(dot(good(dark), 6.)))
                    .when(
                        page == Page::Connection && state.discovery_error.is_some(),
                        |el| {
                            el.child(
                                div()
                                    .text_color(rgb(0xe8a10c))
                                    .font_weight(FontWeight::BOLD)
                                    .child("!"),
                            )
                        },
                    ),
            );
        }
        div()
            .flex_none()
            .w(px(220.))
            .h_full()
            .bg(rgba(if dark { 0xffffff03 } else { 0xffffff4d }))
            .border_r_1()
            .border_color(rgba(if dark { 0xffffff12 } else { 0x00000014 }))
            .child(
                div()
                    .v_flex()
                    .size_full()
                    .px(px(10.))
                    .pb(px(12.))
                    .child(
                        drag_region()
                            .flex_none()
                            .h(px(if cfg!(windows) { 16. } else { 46. })),
                    )
                    .child(brand)
                    .when_some(state.peer.as_ref(), |sidebar, peer| {
                        let status = if state.transport.is_empty() {
                            "已连接".to_owned()
                        } else {
                            state.transport.clone()
                        };
                        sidebar.child(
                            glass(dark, true)
                                .id("active-peer")
                                .h_flex()
                                .flex_none()
                                .gap(px(10.))
                                .px(px(8.))
                                .h(px(58.))
                                .rounded(px(9.))
                                .mb(px(12.))
                                .cursor_pointer()
                                .on_click(
                                    cx.listener(|app, _, _, cx| app.navigate(Page::Connection, cx)),
                                )
                                .child(connection::device(dark, cfg!(windows), false))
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
                                        .child(hint(dark, status).truncate().text_size(px(11.))),
                                )
                                .child(dot(good(dark), 7.)),
                        )
                    })
                    .child(nav)
                    .overflow_y_scrollbar()
                    .id("sidebar"),
            )
    }

    fn header(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let title = TABS.iter().find(|t| t.0 == self.page).unwrap().1;
        let description = match self.page {
            Page::Mouse => "将指针移出屏幕边缘，切换到另一台电脑。",
            Page::Keyboard => "在指针所在的电脑上输入。",
            Page::Clipboard => "在一台电脑上复制，在另一台电脑上粘贴。",
            Page::Files => "在两台电脑间拖放文件，或选择文件和文件夹发送。",
            _ => "",
        };
        let master: Option<(&str, Flag)> = match self.page {
            Page::Mouse => Some(("共享鼠标", |p| &mut p.mouse)),
            Page::Keyboard => Some(("共享键盘", |p| &mut p.keyboard)),
            Page::Clipboard => Some(("共享剪贴板", |p| &mut p.clipboard)),
            _ => None,
        };
        div()
            .h_flex()
            .flex_none()
            .gap(px(16.))
            .pb(px(12.))
            .child(
                drag_region()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(22.))
                            .line_height(px(31.))
                            .font_weight(FontWeight::BOLD)
                            .child(title),
                    )
                    .when(!description.is_empty(), |el| {
                        el.child(div().text_color(muted(dark)).child(description))
                    }),
            )
            .when_some(master, |el, (label, field)| {
                el.child(self.switch(label, field, cx))
            })
            .when(self.page == Page::Connection, |el| {
                el.child(
                    hint(dark, self.state.connection.clone())
                        .max_w(relative(0.65))
                        .text_right(),
                )
            })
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
        let refresh = button("pro-refresh", "刷新")
            .disabled(pro.busy || state.port == 0)
            .on_click(cx.listener(|app, _, _, cx| {
                app.submit(Command::Professional(ProOperation::Refresh), cx)
            }));
        let change = button("pro-change", label)
            .disabled(pro.busy || !pro.available || connected || state.port == 0)
            .on_click(
                cx.listener(move |app, _, _, cx| app.submit(Command::Professional(operation), cx)),
            );
        let (node_op, node_label) = if pro.system {
            (ProOperation::Enable, "撤销登录屏幕授权")
        } else {
            (ProOperation::EnableSystem, "允许登录前控制…")
        };
        let missing = state.paired.is_none()
            || !state.settings.mouse
            || !state.settings.driven
            || !state.settings.keyboard;
        let node = button("login-screen", node_label)
            .disabled(
                pro.busy
                    || !pro.available
                    || connected
                    || state.port == 0
                    || (!pro.system && missing),
            )
            .on_click(
                cx.listener(move |app, _, _, cx| app.submit(Command::Professional(node_op), cx)),
            );
        let mut body = stack()
            .child("使用另一台电脑的键鼠操作管理员窗口、UAC 提示和锁屏，或按 Ctrl+Alt+Del。")
            .child(rows(dark, [row(pro.message.clone()).child(refresh), row("当前键鼠通道").child(route)]))
            .child(note("开启后，允许控制本机的已配对电脑也能确认管理员提示。启用和关闭都需要在本机获得管理员批准。", true))
            .child(rows(dark, [
                row("登录与 UAC 服务").child(change),
                row("重启或注销后的登录屏幕").child(node),
            ]));
        if pro.system {
            if let Some(peer) = &state.paired {
                body = body.child(card(dark).child(row("本机配对设备").child(peer.name.clone())));
            }
            body = body.child(hint(dark, if pro.node_running { "登录屏幕节点正在运行。" } else {
                "登录屏幕授权已保存。无人登录时由机器节点接收键鼠，登录后交回桌面应用。撤销授权后仍保留已登录模式。"
            }));
        } else if missing {
            body = body.child(hint(
                dark,
                "登录前控制需要先完成配对、开启鼠标和键盘共享并允许对方控制本机。",
            ));
        } else if let Some(peer) = &state.paired {
            body = body.child(note(format!("允许后，Windows 将保留「{}」的机器级配对副本。即使桌面应用未启动，这台设备也能在登录屏幕操作键鼠。",peer.name), true));
        }
        if connected {
            body = body.child("更改模式前，请先到「连接」页断开连接或取消配对。");
        }
        if !state.input.is_empty() {
            body = body.child(state.input.clone());
        }
        #[cfg(windows)]
        {
            let mut group = card(dark).child(self.toggle(
                "允许配对的 Mac 用 Touch ID 解锁",
                |p| &mut p.touch_id,
                cx,
            ));
            if state.settings.touch_id {
                let unlock = &state.unlock;
                let id = unlock.request.clone();
                let label = if unlock.enrolled {
                    "移除登记…"
                } else if id.is_some() {
                    "确认登记…"
                } else {
                    "添加 Mac…"
                };
                group = group.child(
                    row("锁屏解锁").child(
                        button("manage-touch-id", label)
                            .disabled(
                                pro.busy
                                    || !state.via_service
                                    || !unlock.ready
                                    || state.settings.driven
                                    || state.mode != Mode::Home,
                            )
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.action(Action::ManageTouchId(id.clone()), cx)
                            })),
                    ),
                );
                let guide = if !state.via_service {
                    "先启用登录与 UAC，打开鼠标共享并通过局域网连接 Mac。"
                } else if state.settings.driven {
                    "登记或移除前，请在「鼠标」暂时关闭「允许对方控制本机」，保留本机控制对方。"
                } else {
                    "先在 Mac 的「通用」开启 Touch ID。登记时请用当前 Windows 账户批准管理员提示，再输入账户密码。"
                };
                group = group.child(hint(dark, guide).pb(px(10.)));
                if !unlock.notice.is_empty() {
                    group = group.child(hint(dark, unlock.notice.clone()).pb(px(10.)));
                }
            }
            body = body.child("生物识别").child(group);
        }
        body.child(hint(
            dark,
            "建议在「通用」开启登录时启动，登录 Windows 后自动恢复桌面共享。",
        ))
    }

    fn content(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let width = window.viewport_size().width;
        let inset = if width < px(860.) { 18. } else { 28. };
        let mut content = div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .max_w(px(if cfg!(windows) { 920. } else { 980. }))
            .child(
                drag_region()
                    .flex_none()
                    .h(px(if cfg!(windows) { 26. } else { 30. })),
            );
        if let Some((name, code)) = &self.state.code {
            content = content.child(self.pairing(dark, name, code, cx).mx(px(inset)).mb(px(8.)));
        }
        content = content.child(self.header(dark, cx).mx(px(inset)));
        if !self.state.warning.is_empty() || !self.message.is_empty() {
            let messages = [&self.state.warning, &self.message]
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(|s| note(s.clone(), true));
            content = content.child(
                div().mx(px(inset)).mb(px(10.)).child(
                    div()
                        .v_flex()
                        .gap(px(6.))
                        .max_h(px(80.))
                        .children(messages)
                        .overflow_y_scrollbar()
                        .id("status-notices"),
                ),
            );
        }
        let mut settings = false;
        let sections = match self.page {
            Page::Connection => self.connection(dark, window, cx),
            Page::Mouse => self.mouse(dark, window, cx),
            Page::Keyboard => vec![("", self.keyboard(dark, cx))],
            Page::Professional => vec![("", self.professional(dark, cx))],
            Page::Clipboard => vec![("", self.clipboard(dark, cx))],
            Page::Files => {
                let tab = window.use_keyed_state("file-settings", cx, |_, _| false);
                settings = *tab.read(cx);
                content = content.child(self.file_tabs(dark, tab, cx).mx(px(inset)).mb(px(10.)));
                vec![("", self.files(dark, settings, cx))]
            }
            Page::General => vec![("", self.general(dark, cx))],
        };
        // Only the groups are scroll children. This keeps the title, switches and
        // pending confirmation in reach, including when a new code arrives.
        let id = self.page as usize * 2 + usize::from(settings);
        let scroll = window
            .use_keyed_state(("page-scroll", id), cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();
        let mut body = div().flex().flex_1().min_h_0().pl(px(inset - 10.));
        if width > px(760.) && sections.len() > 1 {
            let active = if scroll.max_offset().y > px(0.)
                && -scroll.offset().y >= scroll.max_offset().y - px(2.)
            {
                sections.len() - 1
            } else {
                scroll.top_item()
            };
            let mut links = div()
                .v_flex()
                .flex_none()
                .pt(px(14.))
                .gap(px(2.))
                .w(px(if width >= px(980.) { 168. } else { 96. }));
            for (i, (title, _)) in sections.iter().enumerate() {
                let target = scroll.clone();
                links = links.child(
                    div()
                        .id(("group", i))
                        .h_flex()
                        .h(px(28.))
                        .px(px(10.))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .text_color(muted(dark))
                        .when(i == active, |el| {
                            el.bg(rgba(if dark { 0x0a84ff38 } else { 0x0a84ff1f }))
                                .text_color(rgb(if dark { 0x71baff } else { 0x0069cf }))
                                .font_weight(FontWeight::SEMIBOLD)
                        })
                        .when(i != active, |el| el.hover(|s| s.bg(rgba(0x8080801c))))
                        .on_click(cx.listener(move |_, _, window, cx| {
                            target.scroll_to_top_of_item(i);
                            cx.notify();
                            // ScrollHandle applies the request during prepaint.
                            cx.on_next_frame(window, |_, _, cx| cx.notify());
                        }))
                        .child(*title),
                );
            }
            body = body.child(links).gap(px(12.));
        }
        let groups = div()
            .id(("content", id))
            .v_flex()
            .size_full()
            .pl(px(10.))
            .pr(px(inset))
            .pb(px(24.))
            .track_scroll(&scroll)
            .overflow_y_scroll()
            .children(sections.into_iter().map(|(title, group)| {
                div()
                    .v_flex()
                    .flex_none()
                    .w_full()
                    .pt(px(4.))
                    .pb(px(12.))
                    .gap(px(6.))
                    .when(!title.is_empty(), |el| {
                        el.child(
                            div()
                                .px(px(2.))
                                .text_size(px(15.))
                                .line_height(px(21.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        )
                    })
                    .child(group)
            }));
        content.child(
            body.child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(groups)
                    .vertical_scrollbar(&scroll),
            ),
        )
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.use_keyed_state("system-appearance", cx, |window, cx| {
            sync_theme(window, cx);
            window.observe_window_appearance(sync_theme)
        });
        let dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        // Opposite corner tints fade into the neutral base independently.
        let (base, blue, violet) = if dark {
            (0x151518, 0x0a84ff1a, 0x9c32ff13)
        } else {
            (0xf2f2f5, 0x0a84ff33, 0x0a47ff1f)
        };
        let glow = |angle, color| {
            div().absolute().inset_0().bg(linear_gradient(
                angle,
                linear_color_stop(rgba(color), 0.),
                linear_color_stop(rgba(color & 0xffffff00), 0.64),
            ))
        };
        div()
            .relative()
            .flex()
            .size_full()
            .text_size(px(13.))
            .line_height(px(18.))
            .when(cfg!(windows), |el| el.font_family("Segoe UI"))
            .text_color(rgb(if dark { 0xf5f5f7 } else { 0x1d1d1f }))
            .bg(rgb(base))
            .child(glow(135., blue))
            .child(glow(315., violet))
            .child(self.sidebar(dark, window, cx))
            .child(self.content(dark, window, cx).with_animation(
                ("page-enter", self.page as usize),
                Animation::new(std::time::Duration::from_millis(140)),
                |panel, delta| panel.opacity(1. - 0.42 * (1. - delta).powi(2)),
            ))
    }
}
