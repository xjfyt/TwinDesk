//! One native status item and one GPUI window for the lifetime of Desktop.
use super::{Desktop, view::row};
use gpui_kit::{
    Context, Div, ParentElement, Styled, Window,
    component::{Disableable, StyledExt, switch::Switch},
    div, px, rgb,
};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(windows)]
pub(super) mod windows;
#[cfg(windows)]
use windows as platform;
#[cfg(any(target_os = "linux", test))]
mod autostart;
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod icon;
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod menu;
#[cfg(any(target_os = "macos", windows))]
mod tray;
#[cfg(target_os = "linux")]
use autostart as platform;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod notifier;

pub(super) struct Resident {
    #[cfg(any(target_os = "macos", windows))]
    icon: tray_icon::TrayIcon,
    #[cfg(target_os = "linux")]
    icon: linux::Tray,
    registered: Option<bool>,
    hint: Option<String>,
    busy: bool,
}

impl Resident {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Option<Self> {
        // Veto native destruction even when quitting: the existing on_app_quit
        // observer needs a live Desktop to shut down the runtime.
        #[cfg(windows)]
        {
            let desktop = cx.weak_entity();
            window.on_window_should_close(cx, move |window, cx| {
                let background = desktop
                    .read_with(cx, |app, _| app.keep_running())
                    .unwrap_or(false);
                if !background || !windows::hide(window) {
                    cx.quit();
                }
                false
            });
        }
        #[cfg(target_os = "macos")]
        macos::app_menu(window, cx);

        #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
        {
            #[cfg(any(target_os = "macos", windows))]
            let icon = tray::install(window, cx)?;
            #[cfg(target_os = "linux")]
            let icon = linux::install(window, cx);
            cx.observe_window_activation(window, |app, window, cx| {
                if window.is_window_active() {
                    #[cfg(target_os = "linux")]
                    if let Some(r) = &app.resident {
                        r.icon.activated();
                    }
                    app.sync_login(None, cx);
                }
            })
            .detach();
            cx.defer_in(window, |app, _window, cx| {
                #[cfg(windows)]
                if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--login")) {
                    windows::hide(_window);
                }
                app.sync_login(None, cx);
            });
            Some(Self {
                icon,
                registered: None,
                hint: None,
                busy: false,
            })
        }
        #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
        {
            window.on_window_should_close(cx, |_, cx| {
                cx.quit();
                false
            });
            None
        }
    }

    pub(super) fn localize(&self, _cx: &Context<Desktop>) {
        #[cfg(target_os = "macos")]
        macos::set_menus(_cx);
        #[cfg(target_os = "linux")]
        self.icon.localize();
        #[cfg(any(target_os = "macos", windows))]
        if let Some(menu) = tray::menu() {
            self.icon.set_menu(Some(Box::new(menu)));
        }
    }

    pub(super) fn tray_ready(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.icon.ready()
        }
        #[cfg(not(target_os = "linux"))]
        {
            true
        }
    }

    pub(super) fn startup_row(&self, cx: &mut Context<Desktop>) -> Div {
        let label = "登录时启动 TwinDesk";
        let toggle = Switch::new(label)
            .accessibility_label(crate::i18n::tr(label))
            .color(rgb(0x0a84ff))
            .checked(self.registered.unwrap_or(false))
            .disabled(self.busy || self.registered.is_none())
            .on_click(cx.listener(|app, on: &bool, _, cx| app.set_launch_at_login(*on, cx)));
        let mut group = div().v_flex().child(row(label).child(toggle));
        if let Some(hint) = &self.hint {
            #[cfg(target_os = "linux")]
            let hint = platform::translated(hint, crate::i18n::tr(label) != label).to_owned();
            group = group.child(
                div()
                    .text_size(px(12.))
                    .pb(px(8.))
                    .child(crate::i18n::label(hint.clone())),
            );
        }
        group
    }
}

impl Desktop {
    #[cfg(any(target_os = "macos", windows))]
    fn keep_running(&self) -> bool {
        self.resident.is_some() && self.state.settings.keep_running
    }

    /// Whether a login item is registered. None disables the switch while
    /// pending/unavailable. A registration pending approval can be removed.
    pub(super) fn launch_at_login(&self) -> Option<bool> {
        self.resident.as_ref().filter(|r| !r.busy)?.registered
    }

    pub(super) fn set_launch_at_login(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.launch_at_login() == Some(!enabled) {
            self.sync_login(Some(enabled), cx);
        }
    }

    fn sync_login(&mut self, change: Option<bool>, cx: &mut Context<Self>) {
        let Some(r) = self.resident.as_mut().filter(|r| !r.busy) else {
            return;
        };
        r.busy = true;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
            {
                let error = change.and_then(|enabled| platform::set_login(enabled).err());
                (platform::login(), error)
            }
            #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
            (
                Err::<(bool, Option<&str>), String>("此平台不支持登录启动".into()),
                None::<String>,
            )
        });
        cx.spawn(async move |this, cx| {
            let (status, error) = task.await;
            let _ = this.update(cx, |app, cx| {
                let Some(r) = &mut app.resident else { return };
                r.busy = false;
                (r.registered, r.hint) = match status {
                    Ok((registered, hint)) => (Some(registered), hint.map(String::from)),
                    Err(reason) => (None, Some(reason)),
                };
                if let Some(enabled) = change {
                    if let Some(error) = error {
                        #[cfg(target_os = "linux")]
                        if app.state.settings.language == 1 {
                            app.message = format!(
                                "Could not update autostart. {}",
                                platform::translated(&error, true)
                            );
                            cx.notify();
                            return;
                        }
                        app.message = format!("无法更改登录启动：{error}");
                    } else if r.registered != Some(enabled) {
                        app.message = if app.state.settings.language == 1 {
                            "The system did not confirm the change. Check startup settings."
                        } else {
                            "系统未确认登录项更改，请检查启动设置。"
                        }
                        .into();
                    } else {
                        app.message.clear();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
