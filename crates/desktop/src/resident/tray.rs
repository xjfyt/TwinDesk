use super::{
    Desktop,
    menu::{self, Command},
};
use gpui_kit::{AsyncApp, Context, Window};
use std::sync::Arc;
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

pub(super) fn menu() -> Option<Menu> {
    let menu = Menu::new();
    for (id, label, item) in menu::ITEMS {
        if matches!(item, Command::Open(crate::Page::Connection) | Command::Quit) {
            menu.append(&PredefinedMenuItem::separator()).ok()?;
        }
        menu.append(&MenuItem::with_id(
            format!("twindesk-{id}"),
            crate::i18n::tr(label),
            true,
            None,
        ))
        .ok()?;
    }
    Some(menu)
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
        if let Some(cmd) = event
            .id
            .as_ref()
            .strip_prefix("twindesk-")
            .and_then(|id| id.parse().ok())
            .and_then(menu::command)
        {
            let _ = tx.try_send(cmd);
        }
    })));
    cx.spawn_in(window, async move |this, cx| {
        while let Ok(cmd) = rx.recv_async().await {
            if matches!(cmd, Command::Quit) {
                AsyncApp::update(cx, |cx| cx.quit());
                break;
            }
            if cmd == Command::Home {
                // Returning control must not steal focus from the current app.
                let _ = this.update(cx, Desktop::tray_home);
                continue;
            }
            let result = this.update_in(cx, |app, window, cx| {
                if let Command::Open(page) = cmd {
                    app.tray_open(page, cx);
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

fn icon() -> Option<Icon> {
    let (rgba, width, height) = super::icon::rgba()?;
    Icon::from_rgba(rgba, width, height).ok()
}
