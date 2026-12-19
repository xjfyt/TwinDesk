use super::{
    Desktop,
    menu::{Command, ITEMS},
    notifier::{self, Event, Labels},
};
use crate::i18n::tr;
use gpui_kit::{AsyncApp, Context, Window};
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

pub(super) struct Tray {
    changes: flume::Sender<Labels>,
    ready: bool,
    minimized: Cell<bool>,
}

fn labels() -> Labels {
    ITEMS.map(|(_, label, _)| tr(label))
}

impl Tray {
    pub(super) fn ready(&self) -> bool {
        self.ready && !self.changes.is_disconnected()
    }
    pub(super) fn localize(&self) {
        let _ = self.changes.try_send(labels());
    }
    pub(super) fn activated(&self) {
        self.minimized.set(false);
    }
    fn minimize(&self, window: &Window) -> bool {
        if !self.ready() {
            return false;
        }
        // GPUI hide() has no Linux implementation. Keep the desktop's own
        // task switcher available even if the panel or session bus goes away.
        self.minimized.set(true);
        window.minimize_window();
        true
    }
}

pub(super) fn install(window: &Window, cx: &Context<Desktop>) -> Tray {
    let desktop = cx.weak_entity();
    window.on_window_should_close(cx, move |window, cx| {
        let kept = desktop
            .read_with(cx, |app, _| {
                app.state.settings.keep_running
                    && app
                        .resident
                        .as_ref()
                        .is_some_and(|r| r.icon.minimize(window))
            })
            .unwrap_or(false);
        if !kept {
            cx.quit();
        }
        false
    });

    let (events, inbox) = flume::bounded(8);
    let (changes, updates) = flume::bounded(4);
    let initial = labels();
    let mut login =
        (std::env::args_os().nth(1).as_deref() == Some("--login".as_ref())).then(Instant::now);
    // Dropping the sender at shutdown wakes the watcher. If starting the
    // thread fails, login management remains available but close exits.
    let _ = std::thread::Builder::new()
        .name("desktop-tray".into())
        .spawn(move || notifier::run(initial, updates, events));
    cx.spawn_in(window, async move |this, cx| {
        loop {
            let incoming = inbox.recv_async().await;
            let stopped = incoming.is_err();
            let event = incoming.unwrap_or(Event::Ready(false));
            if event == Event::Menu(Command::Quit) {
                AsyncApp::update(cx, |cx| cx.quit());
                break;
            }
            if event == Event::Menu(Command::Home) {
                let _ = this.update(cx, Desktop::tray_home);
                continue;
            }
            let _ = this.update_in(cx, |app, window, cx| {
                let Some(r) = &mut app.resident else { return };
                match event {
                    Event::Ready(ready) => {
                        r.icon.ready = ready;
                        let at_login = login
                            .take()
                            .is_some_and(|start| start.elapsed() < Duration::from_secs(3));
                        if !ready && r.icon.minimized.replace(false) {
                            window.activate_window();
                        } else if ready
                            && at_login
                            && app.state.settings.keep_running
                            && !Desktop::needs_setup(&app.state)
                        {
                            r.icon.minimize(window);
                        }
                    }
                    Event::Menu(cmd) => {
                        login = None;
                        if let Command::Open(page) = cmd {
                            app.tray_open(page, cx);
                        }
                        window.activate_window();
                    }
                }
                cx.notify();
            });
            if stopped {
                break;
            }
        }
    })
    .detach();
    Tray {
        changes,
        ready: false,
        minimized: Cell::new(false),
    }
}
