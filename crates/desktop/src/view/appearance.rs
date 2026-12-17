// TwinDesk 3.3.5 (C) 2026 inukaasith, GPL-3.0: shared/look.js, ui-look.css, ui-glass.css.
use super::*;
use std::cell::Cell;

pub(super) const ACCENT: u32 = 0x0a84ff;
const COLORS: [(u32, &str); 13] = [
    (ACCENT, "蓝色"),
    (0x5e5ce6, "靛蓝"),
    (0xbf5af2, "紫色"),
    (0xd6409f, "洋红"),
    (0xff375f, "粉色"),
    (0xff453a, "红色"),
    (0xff7a59, "珊瑚色"),
    (0xff9f0a, "橙色"),
    (0x30d158, "绿色"),
    (0x00c7be, "青色"),
    (0x32ade6, "天蓝"),
    (0xac8e68, "棕色"),
    (0x8e8e93, "灰色"),
];

// Like Kit's application theme, the legacy view helpers share one accent on
// the UI thread. Resolve rgb(ACCENT) and its translucent variants even inside
// hover/drop closures without capturing a Desktop or borrowing the App.
thread_local! {
    static CURRENT: Cell<u32> = const { Cell::new(ACCENT) };
    pub(super) static SIMPLE: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn system_accent() -> u32 {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::{NSColor, NSColorSpace};
        if let Some(color) =
            NSColor::controlAccentColor().colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())
        {
            let channel = |v: f64| (255. * v.clamp(0., 1.)).round() as u32;
            return (channel(color.redComponent()) << 16)
                | (channel(color.greenComponent()) << 8)
                | channel(color.blueComponent());
        }
    }
    #[cfg(windows)]
    {
        #[link(name = "dwmapi")]
        unsafe extern "system" {
            fn DwmGetColorizationColor(argb: *mut u32, opaque: *mut i32) -> i32;
        }
        let (mut argb, mut opaque) = (0, 0);
        // SAFETY: DWM writes one DWORD and one BOOL to these local outputs.
        if unsafe { DwmGetColorizationColor(&mut argb, &mut opaque) } == 0 {
            return argb & 0xffffff;
        }
    }
    ACCENT
}

pub(super) fn rgb(value: u32) -> Rgba {
    gpui_kit::rgb(if value == ACCENT {
        CURRENT.get()
    } else {
        value
    })
}

pub(super) fn rgba(value: u32) -> Rgba {
    if value >> 8 == ACCENT {
        rgb(ACCENT).alpha((value & 255) as f32 / 255.)
    } else {
        gpui_kit::rgba(value)
    }
}

pub(super) fn settings(app: &Desktop, dark: bool, cx: &mut Context<Desktop>) -> Div {
    let p = &app.state.settings;
    let disabled = app.saving || app.state.port == 0;
    let style = app.choices(
        dark,
        "窗口风格",
        p.simple_style,
        [("玻璃", false), ("简约", true)],
        |p, simple| p.simple_style = simple,
        cx,
    );
    let mut modes = segments(dark);
    for (i, title) in ["跟随系统", "浅色", "深色"].into_iter().enumerate() {
        modes = modes.child(
            segment(("theme", i), title, p.theme == i as u8, dark)
                .disabled(disabled)
                .on_click(cx.listener(move |app, _, _, cx| app.save(|p| p.theme = i as u8, cx))),
        );
    }
    let theme = line()
        .child(details(
            dark,
            "主题",
            "跟随系统时，外观随这台电脑的深浅色设置切换。",
        ))
        .child(modes);
    let mut swatches = div()
        .h_flex()
        .flex_wrap()
        .justify_end()
        .min_w_0()
        .max_w(px(364.));
    for (i, (value, name)) in COLORS.into_iter().enumerate() {
        let color = gpui_kit::rgb(value);
        let selected = p.accent == i as u8;
        let swatch = dot(color, 20.)
            .border_1()
            .border_color(rgba(0x00000026))
            .when(selected, |el| {
                el.shadow(vec![
                    BoxShadow::new(px(0.), px(0.), color.into()).spread_radius(px(4.)),
                    BoxShadow::new(
                        px(0.),
                        px(0.),
                        rgb(if dark { 0x242426 } else { 0xffffff }).into(),
                    )
                    .spread_radius(px(2.)),
                ])
            });
        swatches = swatches.child(
            Button::new(("accent", i))
                .ghost()
                .size(px(28.))
                .p_0()
                .flex_none()
                .aria_selected(selected)
                .accessibility_label(tr(name))
                .tooltip(tr(name))
                .disabled(disabled)
                .child(swatch)
                .on_click(cx.listener(move |app, _, _, cx| app.save(|p| p.accent = i as u8, cx))),
        );
    }
    let system = button("system-accent", "跟随系统")
        .aria_selected(p.accent == 13)
        .when(p.accent == 13, |b| b.primary())
        .disabled(disabled)
        .on_click(cx.listener(|app, _, _, cx| app.save(|p| p.accent = 13, cx)));
    let accent = line()
        .child(div().flex_1().min_w(px(64.)).child(tr("强调色")))
        .child(system)
        .child(swatches);
    rows(dark, [style, theme, accent])
}

// A small, smooth texture can stretch to any viewport. Relative radii match the
// original CSS ellipses; the dark veil covers both glows and the base together.
fn backdrop(dark: bool, accent: u32) -> Arc<Image> {
    let mut second = Hsla::from(gpui_kit::rgb(accent));
    let hue_shift = if dark { 50. } else { 15. };
    second.h = (second.h + hue_shift / 360.).fract();
    let neighbor = u32::from(second.to_rgb()) >> 8;
    let (a, b, ra, rb, veil, base) = if dark {
        (0.60, 0.45, 0.70, 0.72, 0.83, "18181c")
    } else {
        (0.20, 0.12, 0.75, 0.78, 0., "f2f2f5")
    };
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="480" height="320">
      <defs>
        <radialGradient id="a" cx="0" cy="0" r="{ra}" gradientTransform="scale(1.3 .95)">
          <stop stop-color="#{accent:06x}" stop-opacity="{a}"/>
          <stop offset="1" stop-color="#{accent:06x}" stop-opacity="0"/>
        </radialGradient>
        <radialGradient id="b" cx="0" cy="0" r="{rb}" gradientTransform="translate(1 1) scale(1.2 .95)">
          <stop stop-color="#{neighbor:06x}" stop-opacity="{b}"/>
          <stop offset="1" stop-color="#{neighbor:06x}" stop-opacity="0"/>
        </radialGradient>
      </defs>
      <rect width="100%" height="100%" fill="#{base}"/>
      <rect width="100%" height="100%" fill="url(#b)"/>
      <rect width="100%" height="100%" fill="url(#a)"/>
      <rect width="100%" height="100%" fill="#141417" opacity="{veil}"/>
    </svg>"##
    );
    Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes()))
}

pub(super) fn sync(
    p: &Preferences,
    os_accent: u32,
    window: &mut Window,
    cx: &mut App,
) -> (bool, Arc<Image>) {
    window.use_keyed_state("window-chrome", cx, |window, _| {
        window.set_window_title("TwinDesk");
        window.observe_window_appearance(|window, _| window.refresh())
    });
    let mode = match p.theme {
        1 => Some(WindowAppearance::Light),
        2 => Some(WindowAppearance::Dark),
        _ => None,
    };
    window.use_keyed_state(("preferred-theme", p.theme as usize), cx, |_, cx| {
        cx.set_window_appearance(mode);
    });
    let effective = mode.unwrap_or_else(|| window.appearance());
    let dark = matches!(
        effective,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    let accent = COLORS.get(p.accent as usize).map_or(os_accent, |c| c.0);
    CURRENT.set(accent);
    SIMPLE.set(p.simple_style);
    // Theme::update refreshes every window. Do this only on a palette change,
    // never on per-frame input, file progress or animation updates.
    let key = ("palette", (accent as usize) * 2 + usize::from(dark));
    let background = window.use_keyed_state(key, cx, |window, cx| {
        Theme::change(effective, Some(window), cx);
        let color = rgb(ACCENT);
        Theme::update(cx, |theme| {
            theme.radius = px(6.);
            theme.foreground = foreground(dark).into();
            theme.muted_foreground = muted(dark).into();
            theme.primary = color.into();
            theme.primary_hover = color.blend(rgba(0xffffff1a)).into();
            theme.primary_active = color.blend(rgba(0x0000001a)).into();
            theme.ring = color.alpha(0.55).into();
            theme.selection = color.alpha(if dark { 0.35 } else { 0.22 }).into();
            theme.button_primary = theme.primary;
            theme.button_primary_hover = theme.primary_hover;
            theme.button_primary_active = theme.primary_active;
            theme.button_primary_foreground = rgb(0xffffff).into();
            theme.switch_thumb = rgb(0xffffff).into();
            theme.switch = rgba(if dark { 0xffffff29 } else { 0x0000001f }).into();
            theme.button_foreground = theme.foreground;
            theme.button = rgba(if dark { 0xffffff0d } else { 0xffffff8c }).into();
            theme.button_hover = rgba(if dark { 0xffffff20 } else { 0xffffffdc }).into();
            theme.button_active = rgba(if dark { 0xffffff26 } else { 0x0000000f }).into();
        });
        backdrop(dark, accent)
    });
    (dark, background.read(cx).clone())
}
