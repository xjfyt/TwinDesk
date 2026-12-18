use super::Desktop;
use crate::Page;
use gpui_kit::{AsyncApp, Context, Window};
use std::sync::Arc;
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

enum Command {
    Show,
    General,
    Quit,
}

pub(super) fn menu() -> Option<Menu> {
    use crate::i18n::tr;
    Menu::with_items(&[
        &MenuItem::with_id("show", tr("显示 TwinDesk"), true, None),
        &MenuItem::with_id("general", tr("通用设置…"), true, None),
        &PredefinedMenuItem::separator(),
        &MenuItem::with_id("quit", tr("退出 TwinDesk"), true, None),
    ])
    .ok()
}

pub(super) fn install(window: &Window, cx: &Context<Desktop>) -> Option<TrayIcon> {
    let menu = menu()?;
    let builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("TwinDesk");
    #[cfg(target_os = "macos")]
    let builder = builder.with_icon(icon()?);
    #[cfg(windows)]
    let builder = builder.with_icon(icon()?).with_menu_on_left_click(false);

    // The native callbacks can run inside menu tracking. Only enqueue work;
    // GPUI owns the window, the app and the actual quit sequence.
    let (tx, rx) = flume::bounded(8);
    let click = tx.clone();
    TrayIconEvent::set_event_handler(Some(move |event| {
        if cfg!(windows)
            && matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            )
        {
            let _ = click.try_send(Command::Show);
        }
    }));
    let icon = builder.build().ok()?;
    MenuEvent::set_event_handler(Some(Arc::new(move |event| {
        let cmd = match event.id.as_ref() {
            "show" => Command::Show,
            "general" => Command::General,
            "quit" => Command::Quit,
            _ => return,
        };
        let _ = tx.try_send(cmd);
    })));
    cx.spawn_in(window, async move |this, cx| {
        while let Ok(cmd) = rx.recv_async().await {
            if matches!(cmd, Command::Quit) {
                AsyncApp::update(cx, |cx| cx.quit());
                break;
            }
            let result = this.update_in(cx, |app, window, cx| {
                if matches!(cmd, Command::General) {
                    app.page = Page::General;
                    cx.notify();
                }
                #[cfg(target_os = "macos")]
                {
                    cx.activate(true);
                    window.activate_window();
                }
                #[cfg(windows)]
                super::windows::hwnd(window)
            });
            // A nested update can temporarily borrow the window. Keep
            // listening for the next menu selection in that case.
            #[cfg(target_os = "macos")]
            let _ = result;
            #[cfg(windows)]
            if let Ok(Some(hwnd)) = result {
                // No await or message pump between obtaining the live handle
                // and showing it. WM_ACTIVATE can synchronously reenter GPUI.
                super::windows::show(hwnd);
            }
        }
    })
    .detach();
    Some(icon)
}

// Bundled light TwinDesk icon, shown in colour (not tinted as a template).
const TRAY_ICON: &[u8] = include_bytes!("../../assets/tray.png");

fn icon() -> Option<Icon> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(TRAY_ICON));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buffer = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buffer).ok()?;
    let pixels = &buffer[..info.buffer_size()];
    let rgba = match (info.color_type, info.bit_depth) {
        (png::ColorType::Rgba, png::BitDepth::Eight) => pixels.to_vec(),
        (png::ColorType::Rgb, png::BitDepth::Eight) => {
            let (rgb, _) = pixels.as_chunks::<3>();
            let mut rgba = Vec::with_capacity(rgb.len() * 4);
            for rgb in rgb {
                rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 0xff]);
            }
            rgba
        }
        _ => return None,
    };
    Icon::from_rgba(rgba, info.width, info.height).ok()
}
