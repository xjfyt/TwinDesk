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
    let builder = builder.with_icon_templated(icon()?);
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

// Two staggered displays. macOS recolours the template for the menu bar.
fn icon() -> Option<Icon> {
    let mut pixels = [0u8; 32 * 32 * 4];
    for (x, y, color) in [(1, 4, [39, 132, 218, 255]), (11, 12, [24, 181, 157, 255])] {
        for row in 0..16 {
            for col in 0..20 {
                let offset = ((y + row) * 32 + x + col) * 4;
                let border = !(3..17).contains(&col) || !(3..13).contains(&row);
                let rgba = if border { color } else { [0; 4] };
                pixels[offset..offset + 4].copy_from_slice(&rgba);
            }
        }
    }
    Icon::from_rgba(pixels.to_vec(), 32, 32).ok()
}
