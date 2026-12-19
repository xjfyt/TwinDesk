#![cfg_attr(windows, windows_subsystem = "windows")]

// Project one boolean for rendering. A switch must not clone every list of
// app permissions, shortcuts and paths just to read a checkbox.
macro_rules! flag {
    ($($field:ident).+) => {
        $crate::view::Flag {
            get: |p| p.$($field).+,
            set: |p, value| p.$($field).+ = value,
        }
    };
}

mod delivery;
mod display_setup;
mod foreground;
mod general;
mod i18n;
mod integration;
mod permissions;
mod resident;
mod shortcuts;
#[cfg(windows)]
mod taskbar;
mod updates;
mod view;

use gpui_kit::{
    component::input::{InputState, TextareaState},
    *,
};
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    path::PathBuf,
};
use twindesk_runtime::{Action, Command, Preferences, Runtime, View};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Devices,
    Activity,
    Chat,
    Connection,
    Overview,
    Media,
    Folders,
    Notifications,
    Diagnostics,
    General,
    Mouse,
    Keyboard,
    Professional,
    Clipboard,
    Files,
}

#[derive(Clone)]
enum Choose {
    Files(delivery::Recipient),
    Folders(delivery::Recipient),
    ShelfFiles,
    ShelfFolders,
    Destination,
}

struct Desktop {
    runtime: Runtime,
    file_peer: Option<Runtime>,
    secondary_pc: Option<Runtime>,
    pc_revision: u64,
    pc_closing: bool,
    chat_jump: std::cell::Cell<Option<view::ChatJump>>,
    file_address: Entity<InputState>,
    mobile_address: Entity<InputState>,
    mobile_lookup: Option<(Ipv4Addr, std::time::Instant)>,
    resident: Option<resident::Resident>,
    updates: updates::Updates,
    integration: integration::Integration,
    access: permissions::Access,
    system_accent: u32,
    shortcuts: shortcuts::Shortcuts,
    state: View,
    address: Entity<InputState>,
    draft: Entity<TextareaState>,
    page: Page,
    message: String,
    saving: bool,
    forget: bool,
    forget_phone: bool,
    forget_tablet: Option<[u8; 32]>,
    discard_outbox: Option<u64>,
    outbox_selection: view::OutboxSelection,
    delivery_selection: Vec<delivery::Recipient>,
    history_expanded: bool,
    shelf: Vec<PathBuf>,
    quick_history: bool,
    search: view::Search,
    usb: view::UsbPanel,
}

impl Desktop {
    fn needs_setup(view: &View) -> bool {
        view.pairing_loaded
            && view.port != 0
            && !view.settings.setup_complete
            && view.paired.is_none()
            && view.code.is_none()
            && view.peer.is_none()
    }

    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        if cfg!(target_os = "linux") {
            fn publish(cx: &App) {
                let screens = cx
                    .displays()
                    .iter()
                    .map(|display| {
                        let b = display.bounds();
                        twindesk_core::crossing::Display {
                            x: f32::from(b.origin.x).round() as i32,
                            y: f32::from(b.origin.y).round() as i32,
                            w: f32::from(b.size.width).round() as u32,
                            h: f32::from(b.size.height).round() as u32,
                        }
                    })
                    .collect();
                twindesk_runtime::publish_wayland_displays(screens);
            }
            publish(cx);
            cx.observe_displays(|_, cx| publish(cx)).detach();
        }
        let runtime = Runtime::start();
        cx.on_app_quit(|app, cx| {
            let peer = app.file_peer.as_mut().and_then(Runtime::shutdown);
            let secondary = app.secondary_pc.as_mut().and_then(Runtime::shutdown);
            let worker = app.runtime.shutdown();
            cx.background_executor().spawn(async move {
                for worker in [peer, secondary].into_iter().flatten() {
                    let _ = worker.join();
                }
                if let Some(worker) = worker {
                    let _ = worker.join();
                }
            })
        })
        .detach();
        let updates = runtime.updates.clone();
        let state = runtime.snapshot();
        i18n::set(state.settings.language);
        let page = if Self::needs_setup(&state) {
            Page::Diagnostics
        } else {
            Page::Connection
        };
        let mut shortcuts = shortcuts::Shortcuts::new(window, cx);
        let handle = window.window_handle();
        shortcuts.sync(&state);
        cx.observe_window_activation(window, |app, window, cx| {
            if window.is_window_active() {
                app.system_accent = view::system_accent();
                if cfg!(target_os = "macos") || app.page == Page::Diagnostics {
                    app.refresh_access(cx);
                }
                cx.notify();
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            while updates.recv_async().await.is_ok() {
                // Coalesce progress, frame and status bursts before cloning the shared view.
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(12))
                    .await;
                let _ = updates.try_recv();
                if this
                    .update(cx, |app, cx| {
                        let view = app.runtime.snapshot();
                        if view.settings.language != app.state.settings.language {
                            i18n::set(view.settings.language);
                            if let Some(resident) = &app.resident {
                                resident.localize(cx);
                            }
                            let address = app.address.clone();
                            let draft = app.draft.clone();
                            cx.defer(move |cx| {
                                let _ = handle.update(cx, |_, window, cx| {
                                    address.update(cx, |input, cx| {
                                        input.set_placeholder(
                                            i18n::tr("输入 IP 地址或 IP:端口"),
                                            window,
                                            cx,
                                        )
                                    });
                                    draft.update(cx, |input, cx| {
                                        input.set_placeholder(
                                            i18n::tr("输入要复制的文本"),
                                            window,
                                            cx,
                                        )
                                    });
                                });
                            });
                        }
                        if !app.state.pairing_loaded && Self::needs_setup(&view) {
                            app.search.dismiss();
                            app.page = Page::Diagnostics;
                        }
                        #[cfg(windows)]
                        if view.already_running
                            && std::env::args_os().nth(1).as_deref()
                                == Some(std::ffi::OsStr::new("--login"))
                        {
                            cx.quit();
                            return;
                        }
                        if (app.state.code != view.code && view.code.is_some())
                            || (app.state.phone.code != view.phone.code
                                && view.phone.code.is_some())
                        {
                            app.search.dismiss();
                            app.page = Page::Connection;
                            app.forget = false;
                        }
                        #[cfg(target_os = "macos")]
                        if view.unlock.request.is_some()
                            && app.state.unlock.request != view.unlock.request
                            && view.mode == twindesk_core::Mode::Home
                        {
                            app.search.dismiss();
                            app.page = Page::General;
                        }
                        if view.outbox.revision != app.state.outbox.revision
                            || view.session != app.state.session
                            || view.peer != app.state.peer
                        {
                            app.outbox_selection = Default::default();
                        }
                        if view.session != app.state.session || view.peer != app.state.peer {
                            app.discard_outbox = None;
                            app.quick_history = false;
                            app.message.clear();
                            app.forget = false;
                        }
                        if view.tablet_active || view.phone.session != app.state.phone.session {
                            app.forget_tablet = None;
                        }
                        if view.phone.session != app.state.phone.session
                            || view.phone.active
                            || view.phone.paired.as_ref().map(|p| &p.id)
                                != app.state.phone.paired.as_ref().map(|p| &p.id)
                        {
                            app.forget_phone = false;
                        }
                        if view.save_revision != app.state.save_revision || view.port == 0 {
                            app.saving = false;
                        }
                        if app.state.settings.send_files && !view.settings.send_files {
                            app.stop_file_peers(cx);
                        }
                        app.shortcuts.sync(&view);
                        app.state = view;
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
            runtime,
            file_peer: None,
            secondary_pc: None,
            pc_revision: 0,
            pc_closing: false,
            chat_jump: Default::default(),
            mobile_lookup: None,
            mobile_address: cx.new(|cx| {
                InputState::new(window, cx).placeholder(i18n::tr("手机或平板的局域网 IP"))
            }),
            file_address: cx.new(|cx| {
                InputState::new(window, cx).placeholder(i18n::tr("输入 IP 地址或 IP:端口"))
            }),
            updates: updates::Updates::new(cx),
            integration: integration::Integration::new(window, cx),
            access: permissions::Access::start(cx),
            system_accent: view::system_accent(),
            resident: resident::Resident::new(window, cx),
            shortcuts,
            state,
            address: cx.new(|cx| {
                InputState::new(window, cx).placeholder(i18n::tr("输入 IP 地址或 IP:端口"))
            }),
            draft: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder(i18n::tr("输入要复制的文本"))
                    .rows(3)
                    .submit_on_enter(false)
            }),
            page,
            message: String::new(),
            saving: false,
            forget: false,
            forget_phone: false,
            forget_tablet: None,
            discard_outbox: None,
            outbox_selection: Default::default(),
            delivery_selection: Vec::new(),
            history_expanded: false,
            shelf: vec![],
            quick_history: false,
            search: view::Search::new(window, cx),
            usb: Default::default(),
        }
    }
    fn submit(&mut self, cmd: Command, cx: &mut Context<Self>) {
        self.message.clear();
        let save = matches!(cmd, Command::Save(..));
        if let Err(e) = self.runtime.submit(cmd) {
            self.message = e.to_string();
        } else if save {
            self.saving = true;
        }
        cx.notify();
    }
    fn save(&mut self, change: impl FnOnce(&mut Preferences), cx: &mut Context<Self>) {
        if self.saving || self.state.port == 0 {
            return;
        }
        let mut settings = (*self.state.settings).clone();
        change(&mut settings);
        if settings != *self.state.settings {
            self.submit(Command::Save(self.state.session, Box::new(settings)), cx);
        }
    }
    fn parse_address(input: &str) -> Option<SocketAddrV4> {
        let s = input.trim();
        let addr = s.parse::<SocketAddrV4>().ok().or_else(|| {
            s.parse::<Ipv4Addr>()
                .ok()
                .map(|ip| SocketAddrV4::new(ip, 47800))
        });
        if let Some(a) = addr
            && a.port() != 0
            && !a.ip().is_multicast()
            && !a.ip().is_broadcast()
            && !a.ip().is_unspecified()
        {
            Some(a)
        } else {
            None
        }
    }
    fn connect(&mut self, cx: &mut Context<Self>) {
        if let Some(a) = Self::parse_address(&self.address.read(cx).value()) {
            if self.state.settings.direct_only && !a.ip().is_link_local() {
                self.message = "有线直连仅接受 169.254.x.x 地址".into();
                cx.notify();
                return;
            }
            self.submit(Command::Connect(a), cx);
        } else {
            self.message = "请输入有效的 IPv4 地址，例如 192.168.1.8".into();
            cx.notify();
        }
    }
    fn action(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.state.peer.is_some() {
            self.submit(Command::Act(self.state.session, action), cx);
        } else {
            self.message = "请先连接另一台电脑".into();
            cx.notify();
        }
    }
    fn copy_files(&mut self, cx: &mut Context<Self>) {
        let paths = cx.read_from_clipboard().and_then(|item| {
            item.entries().iter().find_map(|entry| {
                if let ClipboardEntry::ExternalPaths(files) = entry {
                    Some(files.paths().to_vec())
                } else {
                    None
                }
            })
        });
        if let Some(paths) =
            paths.filter(|p| !p.is_empty() && p.len() <= 10000 && p.iter().all(|p| p.is_absolute()))
        {
            self.action(Action::CopyFiles(paths), cx);
        } else {
            self.message = "请先在 Finder 或文件资源管理器里复制文件（最多 10000 个）".into();
            cx.notify();
        }
    }
    fn add_shelf(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.runtime.snapshot().mode != twindesk_core::Mode::Home {
            return;
        }
        self.message.clear();
        for path in paths {
            if !path.is_absolute() || self.shelf.contains(&path) {
                continue;
            }
            if self.shelf.len() >= 64 {
                self.message = "暂存架最多放入 64 项".into();
                break;
            }
            self.shelf.push(path);
        }
        cx.notify();
    }
    fn choose(&self, kind: Choose, cx: &mut Context<Self>) {
        let destination = matches!(kind, Choose::Destination);
        let shelf = matches!(kind, Choose::ShelfFiles | Choose::ShelfFolders);
        let picker = cx.prompt_for_paths(PathPromptOptions {
            directories: !matches!(kind, Choose::Files(_) | Choose::ShelfFiles),
            files: matches!(kind, Choose::Files(_) | Choose::ShelfFiles),
            multiple: !destination,
            prompt: Some(
                i18n::tr(if destination || shelf {
                    "选择"
                } else {
                    "发送"
                })
                .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            let result = picker.await;
            let _ = this.update(cx, |app, cx| {
                match result {
                    Ok(Ok(None)) => return,
                    Ok(Ok(Some(paths))) => match kind {
                        Choose::ShelfFiles | Choose::ShelfFolders => app.add_shelf(paths, cx),
                        Choose::Destination => {
                            if let Some(dir) = paths.into_iter().next() {
                                app.save(|p| p.directory = dir, cx);
                            }
                        }
                        Choose::Files(target) | Choose::Folders(target) => {
                            app.send_to(&target, paths, cx)
                        }
                    },
                    _ => app.message = "无法打开系统选择器".into(),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

// Load the full-colour resource directly. Launch Services can still return
// the monochrome icon of an older bundle with the same identifier.
#[cfg(target_os = "macos")]
fn install_dock_icon() {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::{NSBundle, ns_string};
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(path) = NSBundle::mainBundle()
        .pathForResource_ofType(Some(ns_string!("TwinDeskLight")), Some(ns_string!("icns")))
    else {
        return;
    };
    if let Some(image) = NSImage::initWithContentsOfFile(NSImage::alloc(), &path) {
        image.setTemplate(false);
        // SAFETY: pass a non-null, retained NSImage on the AppKit main thread.
        unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image)) };
    }
}

fn main() {
    #[cfg(windows)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--check-install")) {
        updates::probe::run();
    }
    #[cfg(windows)]
    if std::env::var_os("TWINDESK_MACHINE_DIR").is_some() {
        if twindesk_runtime::run_machine().is_err() {
            std::process::exit(1);
        }
        return;
    }
    if integration::forward() {
        return;
    }
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            #[cfg(windows)]
            cx.set_app_identity(taskbar::APP_ID, "TwinDesk");
            gpui_kit::init(cx);
            #[cfg(target_os = "macos")]
            install_dock_icon();
            let (initial, minimum) = if cfg!(windows) {
                (size(px(900.), px(680.)), size(px(720.), px(480.)))
            } else {
                (size(px(1060.), px(720.)), size(px(760.), px(520.)))
            };
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let options = WindowOptions {
                #[cfg(target_os = "linux")]
                app_id: Some("io.github.xjfyt.TwinDesk".into()),
                window_bounds: Some(WindowBounds::centered(None, initial, cx)),
                window_min_size: Some(minimum),
                titlebar: Some(TitlebarOptions {
                    title: Some("TwinDesk".into()),
                    appears_transparent: cfg!(target_os = "macos"),
                    ..Default::default()
                }),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                #[cfg(windows)]
                taskbar::set_icons(window);
                cx.new(|cx| Desktop::new(window, cx))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
