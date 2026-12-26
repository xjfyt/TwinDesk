//! Shell requests are local selections, never grants to read or send files.
//! Only an explicit review in the desktop can turn one into Action::Send.
#[cfg(windows)]
mod history;
mod inbox;
#[cfg(any(target_os = "linux", all(unix, test)))]
mod linux;
mod paste;
#[cfg(target_os = "macos")]
#[path = "integration/macos.rs"]
mod platform;
#[cfg(windows)]
#[path = "integration/windows.rs"]
mod platform;
#[cfg(windows)]
pub(super) use platform::pressed_modifiers;

use super::{
    Desktop, Page,
    i18n::tr,
    view::{card, row},
};
use gpui_kit::{
    component::{Disableable, WindowExt, switch::Switch},
    *,
};
use std::{
    io,
    path::PathBuf,
    time::{Duration, Instant},
};
use twindesk_core::Mode;
use twindesk_runtime::View;

const REVIEW_TIME: Duration = Duration::from_secs(120);

pub(super) fn forward() -> bool {
    if std::env::args_os().nth(1).as_deref() != Some("--send-files".as_ref()) {
        return false;
    }
    let Some(data) = inbox::arguments() else {
        return true;
    };
    inbox::forward(&data).unwrap_or(true)
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    use super::{PathBuf, paste::Target};
    pub fn target() -> Option<Target> {
        None
    }
    pub fn paste(_: Target, _: Vec<PathBuf>) -> Result<(), &'static str> {
        Err("本平台不支持系统粘贴")
    }
    #[cfg(target_os = "linux")]
    pub(super) use super::linux::registration;
    #[cfg(not(target_os = "linux"))]
    pub fn registration(_: Option<bool>) -> std::io::Result<bool> {
        Err(std::io::Error::other("本平台不支持系统分享"))
    }
}

enum Event {
    State(io::Result<bool>),
    Selection(Vec<PathBuf>),
}

fn worker(changes: flume::Receiver<bool>, events: flume::Sender<Event>) {
    let mut receiver = None;
    let mut change = None;
    loop {
        let state = platform::registration(change).and_then(|enabled| {
            if enabled && receiver.is_none() {
                receiver = Some(inbox::Inbox::open()?);
            } else if !enabled {
                receiver = None;
            }
            Ok(enabled)
        });
        if state.is_err() {
            receiver = None;
        }
        if events.send(Event::State(state)).is_err() {
            return;
        }
        if change.is_none()
            && receiver.is_some()
            && let Some(paths) = inbox::initial()
            && events.send(Event::Selection(paths)).is_err()
        {
            return;
        }
        change = Some(if let Some(inbox) = &receiver {
            loop {
                match changes.recv_timeout(Duration::from_millis(400)) {
                    Ok(value) => break value,
                    Err(flume::RecvTimeoutError::Disconnected) => return,
                    Err(flume::RecvTimeoutError::Timeout) => {
                        if let Some(paths) = inbox.take() {
                            let _ = events.try_send(Event::Selection(paths));
                        }
                    }
                }
            }
        } else if let Ok(value) = changes.recv() {
            value
        } else {
            return;
        });
    }
}

pub(super) struct Integration {
    changes: flume::Sender<bool>,
    busy: bool,
    enabled: bool,
    error: Option<String>,
    pending: Option<Selection>,
    paste: Option<paste::Pending>,
    #[cfg(windows)]
    history: Option<history::Origin>,
}

struct Selection {
    paths: Vec<PathBuf>,
    received: Instant,
}

impl Integration {
    pub(super) fn new(window: &Window, cx: &mut Context<Desktop>) -> Self {
        let main_window = window.window_handle();
        let (tx, rx) = flume::bounded(1);
        let (events, updates) = flume::bounded(2);
        let worker = std::thread::Builder::new()
            .name("shell-inbox".into())
            .spawn(move || worker(rx, events));
        cx.observe_self(Desktop::check_paste).detach();
        cx.spawn(async move |this, cx| {
            while let Ok(event) = updates.recv_async().await {
                if this
                    .update(cx, |app, cx| {
                        let integration = &mut app.integration;
                        match event {
                            Event::State(state) => {
                                integration.busy = false;
                                integration.enabled = matches!(state, Ok(true));
                                integration.error = state.err().map(|e| e.to_string());
                            }
                            Event::Selection(paths) if integration.enabled && !integration.busy => {
                                if integration.pending.is_some() {
                                    app.message = "请先处理上一次系统分享，再重新选择文件".into();
                                } else {
                                    app.review_selection(main_window, paths, cx);
                                }
                            }
                            _ => return,
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            changes: tx,
            busy: worker.is_ok(),
            enabled: false,
            error: worker.err().map(|e| e.to_string()),
            pending: None,
            paste: None,
            #[cfg(windows)]
            history: None,
        }
    }
}

fn local(view: &View) -> bool {
    view.mode == Mode::Home && !view.alternate_input && view.code.is_none() && view.port != 0
}

fn ready(view: &View) -> bool {
    local(view) && view.peer.is_some() && view.settings.send_files
}

fn fits_shelf(shelf: &[PathBuf], paths: &[PathBuf]) -> bool {
    if paths.len() > 64 {
        return false;
    }
    shelf
        .iter()
        .chain(paths)
        .collect::<std::collections::HashSet<_>>()
        .len()
        <= 64
}

impl Desktop {
    pub(super) fn integration(
        &self,
        dark: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let integration = &self.integration;
        let english = self.state.settings.language == 1;
        let (label, help) = if cfg!(target_os = "linux") {
            (
                tr("文件管理器发送菜单"),
                tr(
                    "在 Nautilus 的「脚本」中选 Send with TwinDesk，或在 Thunar 中使用「发送到」。只处理本机路径，发送前需确认。",
                ),
            )
        } else {
            match (cfg!(windows), english) {
                (true, false) => (
                    "资源管理器右键和「发送到」",
                    "右键单个项目，或多选后使用「发送到 → TwinDesk」。Windows 11 请先点「显示更多选项」。",
                ),
                (true, true) => (
                    "Explorer and Send to",
                    "Right-click one item, or use Send to → TwinDesk for multiple items. On Windows 11 choose Show more options first.",
                ),
                (false, false) => (
                    "Finder 快速操作与系统服务",
                    "选中文件或文件夹，在「快速操作」或「服务」中点「使用 TwinDesk 发送」。每次发送前需在本机确认。",
                ),
                (false, true) => (
                    "Finder Quick Actions and Services",
                    "Choose 使用 TwinDesk 发送 in Quick Actions or Services. Review each selection on this Mac before sending.",
                ),
            }
        };
        let toggle = Switch::new("shell-integration")
            .accessibility_label(label)
            .color(rgb(0x0a84ff))
            .checked(integration.enabled)
            .disabled(integration.busy || !local(&self.state))
            .on_click(cx.listener(|app, enabled: &bool, _, cx| {
                let integration = &mut app.integration;
                if !integration.busy
                    && local(&app.runtime.snapshot())
                    && integration.changes.try_send(*enabled).is_ok()
                {
                    integration.busy = true;
                    integration.pending = None;
                    cx.notify();
                }
            }));
        let mut body = card(dark)
            .child(row(label).child(toggle))
            .child(div().text_size(px(12.)).pb(px(10.)).child(help));
        if let Some(error) = &integration.error {
            body = body.child(div().pb(px(10.)).child(crate::i18n::label(error.clone())));
        }
        if cfg!(target_os = "linux") {
            body
        } else {
            self.app_paste_row(body, cx)
        }
    }

    fn review_selection(
        &mut self,
        handle: AnyWindowHandle,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let received = Instant::now();
        self.integration.pending = Some(Selection { paths, received });
        self.page = Page::Files;
        self.message = "有系统分享待确认。请连接设备并开启发送文件，2 分钟内有效。".into();
        let _ = handle.update(cx, |_, window, cx| {
            cx.activate(true);
            #[cfg(windows)]
            {
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                if let Ok(handle) = HasWindowHandle::window_handle(window)
                    && let RawWindowHandle::Win32(win) = handle.as_raw()
                {
                    use windows_sys::Win32::UI::WindowsAndMessaging::{
                        SW_RESTORE, ShowWindowAsync,
                    };
                    // WM_ACTIVATE can synchronously re-enter GPUI. Post only.
                    unsafe {
                        ShowWindowAsync(win.hwnd.get() as _, SW_RESTORE);
                    }
                }
            }
            window.activate_window();
        });
        cx.spawn(async move |this, cx| {
            while let Ok(true) =
                this.update(cx, |app, cx| app.wait_for_review(handle, received, cx))
            {
                cx.background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
            }
        })
        .detach();
    }

    fn wait_for_review(
        &mut self,
        handle: AnyWindowHandle,
        received: Instant,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(request) = self
            .integration
            .pending
            .as_ref()
            .filter(|s| s.received == received)
        else {
            return false;
        };
        if received.elapsed() >= REVIEW_TIME {
            self.integration.pending = None;
            self.message = "系统分享已过期，请重新选择文件".into();
            cx.notify();
            return false;
        }
        if !local(&self.state) {
            return true;
        }
        // Offline selections can be reviewed immediately without binding them
        // to a future connection. Large batches still wait for a live peer.
        let stage = !ready(&self.state);
        if stage && !fits_shelf(&self.shelf, &request.paths) {
            return true;
        }
        let epoch = self.state.session;
        let peer = self.state.peer.as_deref().unwrap_or_default();
        let count = request.paths.len();
        let en = self.state.settings.language == 1;
        let title = if stage && en {
            format!("Add {count} item(s) to the file shelf?")
        } else if stage {
            format!("将 {count} 项加入文件暂存架？")
        } else if en {
            format!("Send {count} item(s) to {peer}?")
        } else {
            format!("向「{peer}」发送 {count} 项？")
        };
        let weak = cx.weak_entity();
        let Ok(Some(dialog)) = handle.update(cx, |_, window, cx| {
            if window.has_active_dialog(cx) {
                return None;
            }
            Some(window.open_alert_dialog(cx, move |dialog, _, _| {
                let list = weak.clone();
                let cancel = weak.clone();
                let send = weak.clone();
                dialog
                    .confirm()
                    .title(title.clone())
                    .keyboard(false)
                    .description(if stage {
                        tr("当前无法直接发送。仅在本机暂存路径，连接后请在「文件共享」选择设备并手动发送。")
                    } else if en {
                        "Check the full paths. Folders include their contents."
                    } else {
                        "请核对完整路径。选择文件夹将发送其中的文件。"
                    })
                    .child(
                        uniform_list("shell-selection", count, move |range, _, cx| {
                            list.read_with(cx, |app, _| {
                                range
                                    .map(|index| {
                                        let text = app
                                            .integration
                                            .pending
                                            .as_ref()
                                            .filter(|s| s.received == received)
                                            .and_then(|s| s.paths.get(index))
                                            .map(|p| p.display().to_string())
                                            .unwrap_or_default();
                                        div()
                                            .h(px(30.))
                                            .id(("path", index))
                                            .overflow_x_scroll()
                                            .whitespace_nowrap()
                                            .child(text)
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default()
                        })
                        .h(px(30. * count.min(6) as f32)),
                    )
                    .ok_text(tr(if stage { "加入文件暂存架" } else { "发送" }))
                    .cancel_text(tr("取消"))
                    .on_close(move |_, _, cx| {
                        let _ = cancel.update(cx, |app, cx| {
                            app.integration.pending.take_if(|s| s.received == received);
                            cx.notify();
                        });
                    })
                    .on_ok(move |_, _, cx| {
                        let _ =
                            send.update(cx, |app, cx| app.confirm_selection(received, (!stage).then_some(epoch), cx));
                        true
                    })
            }))
        }) else {
            return true;
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(REVIEW_TIME.saturating_sub(received.elapsed()))
                .await;
            let _ = this.update(cx, |app, cx| {
                if app
                    .integration
                    .pending
                    .take_if(|s| s.received == received)
                    .is_some()
                {
                    let _ =
                        handle.update(cx, |_, window, cx| window.close_dialog_by_id(dialog, cx));
                    app.message = "系统分享已过期，请重新选择文件".into();
                    cx.notify();
                }
            });
        })
        .detach();
        self.message.clear();
        cx.notify();
        false
    }

    fn confirm_selection(
        &mut self,
        received: Instant,
        send_epoch: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self.integration.pending.take_if(|s| s.received == received) else {
            return;
        };
        let current = self.runtime.snapshot();
        if received.elapsed() >= REVIEW_TIME
            || !self.integration.enabled
            || !local(&self.state)
            || !local(&current)
            || send_epoch.is_some_and(|epoch| {
                !ready(&self.state)
                    || !ready(&current)
                    || self.state.session != epoch
                    || current.session != epoch
            })
        {
            self.message = "请求过期或连接已改变，请重新选择文件".into();
            cx.notify();
            return;
        }
        if send_epoch.is_some() {
            self.send(request.paths, cx);
        } else if fits_shelf(&self.shelf, &request.paths) {
            self.add_shelf(request.paths, cx);
            self.message = "已放入本机暂存架，尚未发送".into();
            cx.notify();
        } else {
            self.message = "暂存架最多放入 64 项".into();
            cx.notify();
        }
    }
}
