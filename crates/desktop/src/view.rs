mod activity;
mod appearance;
mod chat;
pub(super) use chat::ChatJump;
mod clipboard;
mod companion;
mod connection;
mod usb;
pub(super) use usb::UsbPanel;
mod control;
mod diagnostics;
mod folders;
mod media;
mod notifications;
mod outbox;
pub(super) use outbox::OutboxSelection;
mod overview;
mod phone;
mod qr;
mod search;
pub(super) use search::Search;
mod sharing;

use super::{Choose, Desktop, Page};
use crate::i18n::{self, tr};
pub(super) use appearance::system_accent;
use appearance::{ACCENT, rgb, rgba};
use gpui_kit::{
    component::{
        Disableable, Sizable, StyledExt, Theme, button::*, scroll::ScrollableElement,
        switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};
use std::{
    cell::Cell,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use twindesk_core::{Mode, crossing::Side};
use twindesk_runtime::{Action, Command, Preferences, ProOperation, RETURN_KEYS};
use twindesk_session::discovery::Platform;

// TwinDesk 3.3.5 (C) 2026 inukaasith, GPL-3.0: mac/control.js, windows/ui-kit.js
// and the tab definitions in ui-*.js. The last group sits below a rule.
const TABS: [(Page, &str, u32, u32, &str); 15] = [
    (
        Page::Overview,
        "概览",
        0x8e8e93,
        0x636366,
        "M3 9.5 10 4l7 5.5V17H3z M8 17v-4h4v4",
    ),
    (
        Page::Connection,
        "连接",
        0x5ac8fa,
        0x007aff,
        "M8.5 11.5a3.2 3.2 0 0 0 4.5 0l2.5-2.5a3.2 3.2 0 0 0-4.5-4.5l-.8.8 M11.5 8.5a3.2 3.2 0 0 0-4.5 0L4.5 11a3.2 3.2 0 0 0 4.5 4.5l.8-.8",
    ),
    (
        Page::Devices,
        "多设备",
        0x5ac8fa,
        0x007aff,
        "M1.5 4h11v8h-11z M7 12v3 M4 15h6 M14.5 6h4v10h-4z",
    ),
    (
        Page::Activity,
        "活动",
        0x64d2a1,
        0x28a66a,
        "M2 10h4l2-6 4 12 2-6h4",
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
        Page::Clipboard,
        "剪贴板",
        0x64d2ff,
        0x30b0c7,
        "M6 4h8v13H6z M8 3h4v2.5H8z M8 9h4 M8 12h4",
    ),
    (
        Page::Chat,
        "随手发",
        0xffb340,
        0xff9500,
        "M3 4h14v10H9l-5 3v-3H3z M6 8h8 M6 11h5",
    ),
    (
        Page::Media,
        "影音共享",
        0x64d2ff,
        0x007aff,
        "M2 4h16v10H2z M10 14v3 M6 17h8 M8 7l4 2-4 2z",
    ),
    (
        Page::Notifications,
        "通知",
        0xff6961,
        0xff3b30,
        "M5.5 13.5V9a4.5 4.5 0 0 1 9 0v4.5l1.5 1.5h-12z M8.5 16.5a1.5 1.5 0 0 0 3 0",
    ),
    (
        Page::Files,
        "文件共享",
        0x64d2ff,
        0x0a84ff,
        "M10 2.5a7.5 7.5 0 1 0 0 15 7.5 7.5 0 0 0 0-15z M2.5 10h15 M10 2.5c-2.2 2.3-2.2 12.7 0 15 M10 2.5c2.2 2.3 2.2 12.7 0 15",
    ),
    (
        Page::Folders,
        "共享文件夹",
        0x64d2ff,
        0x32ade6,
        "M2.5 5h5.5l1.5 2h8v9.5h-15z",
    ),
    (
        Page::Professional,
        "登录与 UAC",
        0x5e5ce6,
        0x3634a3,
        "M1.5 8.5h11v8h-11z M4 11.3h1 M7 11.3h1 M10 11.3h0 M5 13.9h4 M14 5h4.5v4.5H14z M15.1 5V3.9a1.15 1.15 0 0 1 2.3 0V5",
    ),
    (
        Page::Diagnostics,
        "诊断",
        0x8e8e93,
        0x48484a,
        "M7.2 6.5a2.8 2.8 0 0 1 5.6 0 M6.5 8h7v4.5a3.5 3.5 0 0 1-7 0z M10 8v8 M6.5 10.5H3.5 M13.5 10.5h3 M6.8 14l-2.3 1.6 M13.2 14l2.3 1.6 M7 7.2 5 5.5 M13 7.2l2-1.7",
    ),
    (
        Page::General,
        "通用",
        0xaeaeb2,
        0x636366,
        "M10 7a3 3 0 1 0 0 6 3 3 0 0 0 0-6z M10 2.5v2 M10 15.5v2 M2.5 10h2 M15.5 10h2 M4.7 4.7l1.4 1.4 M13.9 13.9l1.4 1.4 M4.7 15.3l1.4-1.4 M13.9 6.1l1.4-1.4",
    ),
];

fn input_path(state: &twindesk_runtime::View) -> &'static str {
    let p = &state.settings;
    if state.peer.is_none() {
        "等待设备连接"
    } else if state.alternate_input {
        "键鼠正由额外设备使用"
    } else if state.controls.emergency {
        "已紧急停止，请关闭后重新开启共享"
    } else if !(p.mouse || p.keyboard && p.hotkey_switch == 2) || !(p.drive || p.driven) {
        "未开启键鼠共享或控制方向"
    } else if state.via_service {
        "已连接 · 登录与 UAC"
    } else if state.controls.helper_ready {
        "已连接 · 普通模式"
    } else if !state.helper_installed {
        "未安装键鼠助手"
    } else {
        "正在连接键鼠助手…"
    }
}

fn visible_page(page: Page) -> bool {
    page != Page::Professional || cfg!(windows)
}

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

fn nav_icon(index: usize, dark: bool) -> Div {
    let (_, _, top, bottom, _) = TABS[index];
    // The glyph tiles keep their own colours even with a custom accent.
    let tint = rgba(if dark { 0x0000000f } else { 0x0000000a });
    let fill = linear_gradient(
        180.,
        linear_color_stop(gpui_kit::rgb(top).blend(tint), 0.),
        linear_color_stop(gpui_kit::rgb(bottom).blend(tint), 1.),
    );
    div()
        .h_flex()
        .justify_center()
        .flex_none()
        .size(px(22.))
        .child(
            div()
                .id(("tile", index))
                .h_flex()
                .justify_center()
                .flex_none()
                .size(px(22.))
                .group_hover("nav-item", |s| s.size(px(23.)))
                .group_active("nav-item", |s| s.size(px(21.)))
                .rounded(px(6.))
                .bg(fill)
                .shadow(vec![
                    BoxShadow::new(px(0.), px(1.), rgba(0xffffff38).into()).inset(),
                ])
                .child(img(TAB_ICONS[index].clone()).size(px(14.))),
        )
}

// Reuse image identities during progress repaints.
static TAB_ICONS: LazyLock<[Arc<Image>; TABS.len()]> =
    LazyLock::new(|| TABS.map(|tab| icon(tab.4)));
// The brand mark stays on the light, coloured artwork in both themes.
static LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../assets/sidebar-icon-light@2x.png").to_vec(),
    ))
});

#[derive(Clone, Copy)]
pub(super) struct Flag {
    pub(super) get: fn(&Preferences) -> bool,
    pub(super) set: fn(&mut Preferences, bool),
}
pub(super) type Sections = Vec<(&'static str, Div)>;

#[derive(Clone, Copy)]
struct SectionMotion {
    index: usize,
    title: &'static str,
    start: Instant,
    from: Pixels,
    to: Pixels,
    last: Pixels,
}

impl SectionMotion {
    fn new(scroll: &ScrollHandle, index: usize, title: &'static str) -> Option<Self> {
        let from = scroll.offset().y;
        let top = scroll.bounds_for_item(index)?.top();
        let to = (scroll.bounds().top() - top + px(10.)).clamp(-scroll.max_offset().y, px(0.));
        Some(Self {
            index,
            title,
            start: Instant::now(),
            from,
            to,
            last: from,
        })
    }

    fn step(mut self, scroll: &ScrollHandle, window: &mut Window, cx: &App) -> Option<Self> {
        // A wheel gesture or a thumb drag takes precedence over the link.
        if scroll.offset().y != self.last {
            return None;
        }
        // More than one destination can clamp to the end of the page.
        // Keep the explicitly chosen section until the user scrolls away.
        if self.last == self.to {
            return Some(self);
        }
        let t = if cx.reduce_motion() {
            1.
        } else {
            (self.start.elapsed().as_secs_f32() / 0.25).min(1.)
        };
        self.last = self.to + (self.from - self.to) * (1. - t).powi(3);
        scroll.set_offset(point(px(0.), self.last));
        if t < 1. {
            window.request_animation_frame();
        }
        Some(self)
    }
}

fn foreground(dark: bool) -> Rgba {
    rgb(if dark { 0xf5f5f7 } else { 0x1d1d1f })
}

fn muted(dark: bool) -> Rgba {
    rgb(if dark { 0x98989d } else { 0x6e6e73 })
}

fn good(dark: bool) -> Rgba {
    rgb(if dark { 0x32d74b } else { 0x30b94d })
}

fn dot(color: Rgba, size: f32) -> Div {
    div().flex_none().size(px(size)).rounded_full().bg(color)
}

fn hint(dark: bool, text: impl Into<SharedString>) -> Div {
    literal_hint(dark, i18n::label(text))
}

fn literal_hint(dark: bool, text: impl Into<SharedString>) -> Div {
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
        .child(i18n::label(text))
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
                .child(i18n::label(title)),
        )
        .child(body)
}

// Two inset edges and a very soft outer shadow, as in shared/ui-glass.css.
fn glass(dark: bool, selected: bool) -> Div {
    if appearance::SIMPLE.get() {
        return if selected {
            div().bg(rgb(ACCENT)).text_color(rgb(0xffffff))
        } else {
            div()
                .border_1()
                .border_color(rgba(if dark { 0xffffff18 } else { 0x00000012 }))
                .bg(rgb(if dark { 0x29292a } else { 0xffffff }))
        };
    }
    let (light, shade, shadow) = match (dark, selected) {
        (false, false) => (0xfffffff2, 0xffffff66, 0x0000000d),
        (false, true) => (0xfffffff2, 0xffffff66, 0x00000012),
        (true, false) => (0xffffff21, 0xffffff0a, 0x0000002e),
        (true, true) => (0xffffff33, 0xffffff0f, 0x00000033),
    };
    let fill = if selected {
        // Composite the accent over the translucent white pane in a single pass.
        let (tint, white) = if dark { (0.42, 0.06) } else { (0.50, 0.20) };
        let alpha = tint + (1. - tint) * white;
        rgb(0xffffff)
            .blend(rgb(ACCENT).alpha(tint / alpha))
            .alpha(alpha)
    } else {
        rgba(if dark { 0xffffff06 } else { 0xffffff80 })
    };
    div().bg(fill).shadow(vec![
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
    literal_row(i18n::label(label))
}

pub(super) fn literal_row(label: impl Into<SharedString>) -> Div {
    line().child(div().flex_1().min_w_0().child(label.into()))
}

fn details(dark: bool, label: impl Into<SharedString>, help: impl Into<SharedString>) -> Div {
    literal_details(dark, i18n::label(label), i18n::label(help))
}

fn literal_details(
    dark: bool,
    label: impl Into<SharedString>,
    help: impl Into<SharedString>,
) -> Div {
    div()
        .v_flex()
        .flex_1()
        .min_w_0()
        .gap(px(1.))
        .child(label.into())
        .child(literal_hint(dark, help))
}

fn button(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Button {
    Button::new(id)
        .small()
        .label(i18n::label(title))
        .flex_none()
        .h(px(23.))
        .px(px(9.))
        .text_size(px(12.))
}

fn primary(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Button {
    button(id, title).primary()
}

fn segment(id: impl Into<ElementId>, title: &'static str, active: bool, dark: bool) -> Button {
    button(id, title)
        .ghost()
        .h(px(24.))
        .aria_selected(active)
        .when(active, |b| {
            b.bg(rgba(if dark { 0xffffff18 } else { 0xffffffaa }))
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
    pub(super) fn appearance(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        appearance::settings(self, dark, cx)
    }

    fn switch(&self, label: &'static str, field: Flag, cx: &mut Context<Self>) -> Switch {
        Switch::new(label)
            .accessibility_label(tr(label))
            .color(rgb(ACCENT))
            .checked((field.get)(&self.state.settings))
            .disabled(self.saving || self.state.port == 0)
            .on_click(
                cx.listener(move |app, on: &bool, _, cx| app.save(|p| (field.set)(p, *on), cx)),
            )
    }

    pub(super) fn toggle(&self, label: &'static str, field: Flag, cx: &mut Context<Self>) -> Div {
        row(label).child(self.switch(label, field, cx))
    }

    pub(super) fn navigate(&mut self, page: Page, cx: &mut Context<Self>) {
        if self.search.dismiss() {
            cx.notify();
        }
        if self.page != page {
            self.quick_history = false;
            self.chat_jump.take();
            self.page = page;
            self.forget_tablet = None;
            self.forget = false;
            self.forget_phone = false;
            self.discard_outbox = None;
            self.outbox_selection = Default::default();
            self.delivery_selection.clear();
            self.message.clear();
            cx.notify();
        }
    }

    fn sidebar(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let compact = window.viewport_size().height < px(572.);
        let focus = window
            .use_keyed_state("nav-focus", cx, |_, cx| cx.focus_handle().tab_stop(true))
            .read(cx)
            .clone();
        let state = &self.state;
        let p = &state.settings;
        let has_focus = focus.is_focused(window) && window.last_input_was_keyboard();
        let limited =
            state.peer.is_some() && state.stats.pressure >= 2 && diagnostics::fresh(&state.stats);
        if state.peer.is_some()
            && (state.stats.pressure != 0
                || matches!(self.page, Page::Overview | Page::Diagnostics))
        {
            diagnostics::refresh_on_expiry(&state.stats, window, cx);
        }
        let status = if state.code.is_some() {
            "请核对配对码"
        } else if state.presentation_until.is_some() {
            "演示勿扰"
        } else if limited {
            "已连接 · 传输限速"
        } else if state.peer.is_some() {
            "已连接"
        } else if !state.connection.is_empty() && state.connection != "等待连接" {
            &state.connection
        } else {
            "未连接"
        };
        let color = if state.code.is_some() || state.port == 0 || limited {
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
            .pb(px(if compact { 12. } else { 20. }))
            .child(
                img(LOGO.clone())
                    .flex_none()
                    .size(px(if compact { 48. } else { 60. })),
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
        let mut nav = div()
            .v_flex()
            .flex_none()
            .track_focus(&focus)
            .on_key_down(cx.listener(|app, event: &KeyDownEvent, _, cx| {
                let pages: Vec<_> = TABS
                    .iter()
                    .map(|t| t.0)
                    .filter(|&page| visible_page(page))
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
            }));
        let (tablet_chat, tablet_unread) = self
            .file_peer
            .as_ref()
            .filter(|_| state.tablet_active && chat::local(state))
            .map(|w| w.tablet_chat_badge())
            .unwrap_or_default();
        for (index, (page, label, ..)) in TABS.into_iter().enumerate() {
            if !visible_page(page) {
                continue;
            }
            if matches!(page, Page::Mouse | Page::Clipboard) {
                nav = nav.child(div().flex_none().h(px(if compact { 6. } else { 10. })));
            } else if page == Page::Professional || (page == Page::Diagnostics && !cfg!(windows)) {
                nav = nav.child(divider(dark).m(px(8.)));
            }
            let enabled = match page {
                Page::Chat => tablet_chat || state.chat.invited() || state.chat.open(),
                Page::Overview => !state.device.links.is_empty(),
                Page::Devices => {
                    state.tablet_active
                        || state.phone.active
                        || self.file_peer.is_some()
                        || self.secondary_pc.is_some()
                }
                Page::Media => state.media.active || !state.media.streams.is_empty(),
                Page::Mouse => p.mouse,
                Page::Keyboard => p.keyboard,
                Page::Clipboard => p.clipboard,
                Page::Notifications => {
                    p.device.send_notifications
                        || p.device.receive_notifications
                        || p.device.receive_original_notifications
                }
                Page::Files => p.send_files || p.receive_files,
                Page::Folders => {
                    p.send_files
                        && (p.folders.directory(false).is_some()
                            || (p.receive_files && p.folders.directory(true).is_some()))
                }
                Page::Professional => state.professional.active,
                _ => false,
            };
            let pending = match page {
                Page::Files => state.outbox.items.paths.len(),
                Page::Clipboard => state.outbox.items.texts.len(),
                Page::Chat if chat::local(state) => state.chat.unread + tablet_unread,
                Page::Overview => state.device.links.len(),
                _ => 0,
            };
            let active = self.page == page;
            let handle = focus.clone();
            let item = if active { glass(dark, true) } else { div() };
            nav = nav.child(
                item.id(("nav", index))
                    .group("nav-item")
                    .aria_selected(active)
                    .aria_label(tr(label))
                    .h_flex()
                    .flex_none()
                    .h(px(if compact { 28. } else { 30. }))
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
                    .child(nav_icon(index, dark))
                    .child(div().flex_1().min_w_0().truncate().child(tr(label)))
                    .when(pending > 0, |el| {
                        el.child(
                            div()
                                .rounded_full()
                                .px(px(6.))
                                .bg(rgba(0x0a84ff26))
                                .text_size(px(12.))
                                .child(pending.to_string()),
                        )
                    })
                    .when(enabled && pending == 0, |el| {
                        el.child(dot(
                            if (matches!(page, Page::Mouse | Page::Keyboard)
                                && self.access.missing_input().is_some())
                                || (page == Page::Clipboard
                                    && clipboard::file_copy_warning(state).is_some())
                            {
                                rgb(0xe8a10c)
                            } else if page == Page::Media && state.media.active {
                                rgb(0xff453a)
                            } else if active && appearance::SIMPLE.get() {
                                rgb(0xffffff)
                            } else {
                                good(dark)
                            },
                            6.,
                        ))
                    })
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
            .v_flex()
            .flex_none()
            .w(px(220.))
            .h_full()
            .bg(if appearance::SIMPLE.get() {
                rgb(if dark { 0x2c2c2d } else { 0xe8e8eb })
            } else {
                rgba(if dark { 0xffffff03 } else { 0xffffff4d })
            })
            .border_r_1()
            .border_color(rgba(if dark { 0xffffff12 } else { 0x00000014 }))
            .shadow(vec![
                BoxShadow::new(
                    px(-1.),
                    px(0.),
                    rgba(if dark { 0xffffff12 } else { 0xffffffe6 }).into(),
                )
                .inset(),
            ])
            .child(drag_region().flex_none().h(px(if cfg!(windows) {
                16.
            } else if compact {
                36.
            } else {
                46.
            })))
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px(px(10.))
                    .pb(px(if compact { 6. } else { 12. }))
                    .child(brand)
                    .children(self.peer_tile(dark, compact, cx))
                    .child(nav)
                    .overflow_y_scrollbar()
                    .id("sidebar"),
            )
    }

    fn header(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let title = tr(TABS.iter().find(|t| t.0 == self.page).unwrap().1);
        let description = match self.page {
            Page::Devices => "管理电脑和平板的连接、屏幕位置与键鼠控制方向。",
            Page::Chat => "选择主设备或平板，分别互发文字和链接。",
            Page::Activity => "最近的剪贴板、通知和文件传输。",
            Page::Mouse => "将指针移出屏幕边缘，切换到另一台电脑。",
            Page::Keyboard => "在指针所在的电脑上输入。",
            Page::Clipboard => "在一台电脑上复制，在另一台电脑上粘贴。",
            Page::Notifications => "在这里查看来自主连接设备的通知。",
            Page::Files if cfg!(target_os = "linux") => {
                "选择文件和文件夹发送，或拖到下方的发送区域。"
            }
            Page::Files => "在两台电脑间拖放文件，或选择文件和文件夹发送。",
            Page::Folders => "选择要与已配对电脑共享的文件夹。",
            _ => "",
        };
        let master: Option<(&str, Flag)> = match self.page {
            Page::Mouse => Some(("共享鼠标", flag!(mouse))),
            Page::Keyboard => Some(("共享键盘", flag!(keyboard))),
            Page::Clipboard => Some(("共享剪贴板", flag!(clipboard))),
            _ => None,
        };
        div()
            .h_flex()
            .items_start()
            .flex_none()
            .gap(px(16.))
            .pb(px(14.))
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
                        el.child(
                            div()
                                .max_w(px(520.))
                                .text_color(muted(dark))
                                .child(tr(description)),
                        )
                    }),
            )
            .child(self.search_button(cx))
            .when_some(master, |el, (label, field)| {
                el.child(self.switch(label, field, cx))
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
        let route = input_path(state);
        let refresh = button("pro-refresh", "刷新")
            .disabled(pro.busy || state.port == 0)
            .on_click(cx.listener(|app, _, _, cx| {
                app.submit(Command::Professional(ProOperation::Refresh), cx)
            }));
        let change = button("pro-change", label)
            .disabled(pro.busy || !pro.available || state.mode != Mode::Home || state.port == 0)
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
                    || state.mode != Mode::Home
                    || state.port == 0
                    || (!pro.system && missing),
            )
            .on_click(
                cx.listener(move |app, _, _, cx| app.submit(Command::Professional(node_op), cx)),
            );
        let mut body = stack()
            .child(tr(
                "使用另一台电脑的键鼠操作管理员窗口、UAC 提示和锁屏，或按 Ctrl+Alt+Del。",
            ))
            .child(rows(
                dark,
                [
                    row(i18n::status(&pro.message)).child(refresh),
                    row("本机键鼠通道").child(tr(route)),
                ],
            ))
            .when(!pro.enabled && pro.available && !pro.busy, |el| {
                el.child(hint(
                    dark,
                    "启用需在本机批准。获准控制本机的配对电脑也能操作管理员提示。",
                ))
            })
            .child(rows(
                dark,
                [
                    row("登录与 UAC 服务").child(change),
                    row("重启或注销后的登录屏幕").child(node),
                ],
            ));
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
        if state.mode != Mode::Home {
            body = body.child(hint(dark, "请先将键鼠切回本机。"));
        } else if connected {
            body = body.child(hint(
                dark,
                if state.code.is_some() {
                    "更改模式会取消正在进行的配对。"
                } else if state.settings.auto_reconnect {
                    "更改模式会暂时断开，完成后将尝试自动重连。"
                } else {
                    "更改模式会断开连接。自动重连已关闭，请在完成后手动连接。"
                },
            ));
        }
        // General input messages belong on the mouse/keyboard pages. A
        // past blocked window does not describe the current service path.
        if pro.active
            && state.controls.helper_ready
            && !state.via_service
            && !state.alternate_input
            && state.peer.is_some()
        {
            body = body.child(hint(
                dark,
                "普通键鼠可用。点击刷新可在键鼠回到本机后重试服务通道。",
            ));
        }
        #[cfg(windows)]
        {
            let mut group = card(dark).child(self.toggle(
                "允许配对的 Mac 用 Touch ID 解锁",
                flag!(touch_id),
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
            body = body.child(titled("生物识别", group));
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
        if self.state.alternate_input {
            let epoch = self.state.session;
            let target = self
                .file_peer
                .as_ref()
                .and_then(|peer| peer.snapshot().peer)
                .unwrap_or_default();
            content = content.child(
                line()
                    .mx(px(inset))
                    .child(dot(rgb(ACCENT), 7.))
                    .child(tr("键鼠目标"))
                    .child(div().flex_1().min_w_0().truncate().child(target))
                    .child(
                        button("restore-primary", "切回主连接").on_click(cx.listener(
                            move |app, _, _, cx| {
                                app.message = app
                                    .runtime
                                    .select_input_target(epoch, None)
                                    .err()
                                    .map(|e| e.to_string())
                                    .unwrap_or_default();
                                cx.notify();
                            },
                        )),
                    ),
            );
        }
        if let Some((name, code)) = &self.state.code {
            content = content.child(
                self.pairing(dark, name, code, cx)
                    .mx(px(inset))
                    .mb(px(8.))
                    .with_animation(
                        "pairing-banner",
                        Animation::new(Duration::from_millis(350)),
                        |el, t| {
                            el.relative()
                                .top(px(-10. * (1. - t).powi(4)))
                                .opacity((t * 3.).min(1.))
                        },
                    ),
            );
        }
        if let Some((name, code)) = &self.state.phone.code {
            content = content.child(
                self.phone_pairing(dark, name, code, cx)
                    .mx(px(inset))
                    .mb(px(8.)),
            );
        }
        content = content.child(self.header(dark, cx).mx(px(inset)).with_animation(
            ("page-heading", self.page as usize),
            Animation::new(Duration::from_millis(320)),
            rise,
        ));
        #[cfg(target_os = "macos")]
        if matches!(
            self.page,
            Page::Connection | Page::Devices | Page::Overview | Page::Mouse | Page::Keyboard
        ) && (self.state.settings.mouse || self.state.settings.keyboard)
            && let Some(reason) = self.access.missing_input()
        {
            content = content.child(
                diagnostics::input_warning(reason, &self.access)
                    .mx(px(inset))
                    .mb(px(8.)),
            );
        }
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
        let jump = self.search.take_jump(self.page);
        let mut file_tab = sharing::Tab::Transfer;
        let sections = match self.page {
            Page::Overview => vec![("", self.overview(dark, window, cx))],
            Page::Connection => self.connection(dark, window, cx),
            Page::Devices => self.devices(dark, window, cx),
            Page::Chat => vec![("", self.chat(dark, window, cx))],
            Page::Activity => vec![("", self.activity(dark, window, cx))],
            Page::Mouse => self.mouse(dark, window, cx),
            Page::Keyboard => vec![("", self.keyboard(dark, cx))],
            Page::Professional => vec![("", self.professional(dark, cx))],
            Page::Media => vec![("", self.media(dark, window, cx))],
            Page::Clipboard => vec![("", self.clipboard(dark, window, cx))],
            Page::Notifications => vec![("", self.notifications(dark, window, cx))],
            Page::Folders => vec![("", self.folders(dark, window, cx))],
            Page::Diagnostics => self.diagnostics(dark, window, cx),
            Page::Files => {
                let tab =
                    window.use_keyed_state("file-settings", cx, |_, _| sharing::Tab::Transfer);
                if let Some(target) = jump {
                    tab.update(cx, |active, _| *active = target.file_tab());
                }
                file_tab = *tab.read(cx);
                content = content.child(self.file_tabs(dark, tab, cx).mx(px(inset)).mb(px(10.)));
                vec![("", self.files(dark, file_tab, window, cx))]
            }
            Page::General => self.general(dark, window, cx),
        };
        // Only the groups are scroll children. This keeps the title, switches and
        // pending confirmation in reach, including when a new code arrives.
        let id = self.page as usize * 3 + file_tab as usize;
        let scroll = window
            .use_keyed_state(("page-scroll", id), cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();
        let mut body = div().flex().flex_1().min_h_0().pl(px(inset));
        if let Some(target) = jump {
            scroll.scroll_to_top_of_item(target.section_index(&sections));
        }
        // Keep a usable card column even with the two translated address actions.
        if width >= px(820.) && sections.len() > 1 {
            let movement = window.use_keyed_state(("section-motion", id), cx, |_, _| {
                Cell::new(None::<SectionMotion>)
            });
            let current = movement.read(cx);
            if jump.is_some() {
                current.set(None);
            }
            if let Some(motion) = current.take()
                && sections
                    .get(motion.index)
                    .is_some_and(|s| s.0 == motion.title)
            {
                current.set(motion.step(&scroll, window, cx));
            }
            let active = if let Some(motion) = current.get() {
                motion.index
            } else if scroll.max_offset().y > px(0.)
                && -scroll.offset().y >= scroll.max_offset().y - px(2.)
            {
                sections.len() - 1
            } else {
                let threshold = scroll.bounds().top() - scroll.offset().y + px(40.);
                (0..sections.len())
                    .rfind(|&i| {
                        scroll
                            .bounds_for_item(i)
                            .is_some_and(|bounds| bounds.top() <= threshold)
                    })
                    .unwrap_or(0)
            };
            let mut links = div()
                .v_flex()
                .flex_none()
                .pt(px(22.))
                .gap(px(2.))
                .w((width - px(744.)).clamp(px(96.), px(168.)));
            let mut ink = Hsla::from(rgb(ACCENT));
            ink.l = if dark {
                (ink.l * 1.2).clamp(0.62, 0.78)
            } else {
                (ink.l * 0.9).min(0.40)
            };
            for (i, &(title, _)) in sections.iter().enumerate() {
                let target = scroll.clone();
                let movement = movement.clone();
                links = links.child(
                    div()
                        .id(("group", i))
                        .h_flex()
                        .flex_none()
                        .h(px(28.))
                        .px(px(10.))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .text_color(muted(dark))
                        .when(i == active, |el| {
                            el.bg(rgba(if dark { 0x0a84ff38 } else { 0x0a84ff1f }))
                                .text_color(ink)
                                .font_weight(FontWeight::SEMIBOLD)
                        })
                        .when(i != active, |el| el.hover(|s| s.bg(rgba(0x8080801c))))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            movement.read(cx).set(SectionMotion::new(&target, i, title));
                            cx.notify();
                        }))
                        .child(div().min_w_0().truncate().child(tr(title))),
                );
            }
            body = body.child(links).gap(px(22.));
        }
        let groups = div()
            .id(("content", id))
            .v_flex()
            .size_full()
            .pl(px(16.))
            .pr(px(inset))
            .pb(px(24.))
            .track_scroll(&scroll)
            .overflow_y_scroll()
            .children(
                sections
                    .into_iter()
                    .enumerate()
                    .map(|(index, (title, group))| {
                        let delay = index.min(4) as u64 * 40;
                        div()
                            .v_flex()
                            .flex_none()
                            .w_full()
                            .pt(px(4.))
                            .pb(px(18.))
                            .gap(px(4.))
                            .when(!title.is_empty(), |el| {
                                el.child(
                                    div()
                                        .px(px(2.))
                                        .text_size(px(15.))
                                        .line_height(px(21.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(tr(title)),
                                )
                            })
                            .child(group)
                            .with_animation(
                                ("page-group", index),
                                Animation::new(Duration::from_millis(420 + delay)),
                                move |el, t| rise(el, (t - (1. - t) * delay as f32 / 420.).max(0.)),
                            )
                    }),
            );
        content.child(
            body.child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .ml(px(-16.))
                    .h_full()
                    .child(groups)
                    .vertical_scrollbar(&scroll),
            ),
        )
    }
}

fn rise(el: Div, progress: f32) -> Div {
    let offset = (1. - progress).powi(5);
    el.relative().top(px(8. * offset)).opacity(1. - offset)
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (dark, backdrop) =
            appearance::sync(&self.state.settings, self.system_accent, window, cx);
        div()
            .relative()
            .flex()
            .size_full()
            .text_size(px(13.))
            .line_height(px(18.))
            .when(cfg!(windows), |el| el.font_family("Segoe UI"))
            .text_color(foreground(dark))
            .bg(rgb(if dark { 0x1e1e1f } else { 0xf2f2f5 }))
            .when(!self.state.settings.simple_style, |el| {
                el.child(
                    img(backdrop)
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Fill),
                )
            })
            .child(self.sidebar(dark, window, cx))
            .child(self.content(dark, window, cx))
            .children(self.search_overlay(dark, cx))
    }
}

#[cfg(test)]
mod path_tests {
    use super::input_path;
    #[test]
    fn input_path_does_not_confuse_a_running_service_with_a_connected_helper() {
        let mut state = twindesk_runtime::View::default();
        state.professional.active = true;
        state.helper_installed = true;
        assert_eq!(input_path(&state), "等待设备连接");
        state.peer = Some("peer".into());
        assert_eq!(input_path(&state), "正在连接键鼠助手…");
        state.controls.helper_ready = true;
        assert_eq!(input_path(&state), "已连接 · 普通模式");
        state.via_service = true;
        assert_eq!(input_path(&state), "已连接 · 登录与 UAC");
        state.alternate_input = true;
        assert_eq!(input_path(&state), "键鼠正由额外设备使用");
    }
}
