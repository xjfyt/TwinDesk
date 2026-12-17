#![cfg_attr(windows, windows_subsystem = "windows")]

mod foreground;
mod general;
mod resident;
mod shortcuts;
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
    Connection,
    General,
    Mouse,
    Keyboard,
    Professional,
    Clipboard,
    Files,
}

#[derive(Clone, Copy)]
enum Choose {
    Files,
    Folders,
    Destination,
}

struct Desktop {
    runtime: Runtime,
    resident: Option<resident::Resident>,
    shortcuts: shortcuts::Shortcuts,
    state: View,
    address: Entity<InputState>,
    draft: Entity<TextareaState>,
    page: Page,
    message: String,
    saving: bool,
    forget: bool,
    history_expanded: bool,
}

impl Desktop {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let runtime = Runtime::start();
        cx.on_app_quit(|app, cx| {
            let worker = app.runtime.shutdown();
            cx.background_executor().spawn(async move {
                if let Some(worker) = worker {
                    let _ = worker.join();
                }
            })
        })
        .detach();
        let updates = runtime.updates.clone();
        let state = runtime.snapshot();
        let mut shortcuts = shortcuts::Shortcuts::new(cx);
        shortcuts.sync(&state);
        cx.spawn(async move |this, cx| {
            while updates.recv_async().await.is_ok() {
                if this
                    .update(cx, |app, cx| {
                        let view = app.runtime.snapshot();
                        #[cfg(windows)]
                        if view.already_running
                            && std::env::args_os().nth(1).as_deref()
                                == Some(std::ffi::OsStr::new("--login"))
                        {
                            cx.quit();
                            return;
                        }
                        if app.state.code != view.code && view.code.is_some() {
                            app.page = Page::Connection;
                            app.forget = false;
                        }
                        #[cfg(target_os = "macos")]
                        if view.unlock.request.is_some()
                            && app.state.unlock.request != view.unlock.request
                            && view.mode == twindesk_core::Mode::Home
                        {
                            app.page = Page::General;
                        }
                        if view.session != app.state.session || view.peer != app.state.peer {
                            app.message.clear();
                            app.forget = false;
                        }
                        if view.save_revision != app.state.save_revision || view.port == 0 {
                            app.saving = false;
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
            resident: resident::Resident::new(window, cx),
            shortcuts,
            state,
            address: cx.new(|cx| InputState::new(window, cx).placeholder("输入 IP 地址或 IP:端口")),
            draft: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder("输入要复制的文本")
                    .rows(3)
                    .submit_on_enter(false)
            }),
            page: Page::Connection,
            message: String::new(),
            saving: false,
            forget: false,
            history_expanded: false,
        }
    }
    fn submit(&mut self, cmd: Command, cx: &mut Context<Self>) {
        self.message.clear();
        let save = matches!(cmd, Command::Save(_));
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
        let mut settings = self.state.settings.clone();
        change(&mut settings);
        if settings != self.state.settings {
            self.submit(Command::Save(settings), cx);
        }
    }
    fn connect(&mut self, cx: &mut Context<Self>) {
        let input = self.address.read(cx).value();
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
    fn send(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if !self.state.settings.send_files {
            self.message = "请先开启发送文件".into();
        } else if paths.len() > 10_000 {
            self.message = "一次最多选择 10000 项，请分批发送".into();
        } else if !paths.is_empty() {
            self.action(Action::Send(paths), cx);
            return;
        }
        cx.notify();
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
    fn choose(&self, kind: Choose, cx: &mut Context<Self>) {
        let epoch = self.state.session;
        let destination = matches!(kind, Choose::Destination);
        let picker = cx.prompt_for_paths(PathPromptOptions {
            directories: !matches!(kind, Choose::Files),
            files: matches!(kind, Choose::Files),
            multiple: !destination,
            prompt: Some(if destination { "选择" } else { "发送" }.into()),
        });
        cx.spawn(async move |this, cx| {
            let result = picker.await;
            let _ = this.update(cx, |app, cx| {
                match result {
                    Ok(Ok(None)) => return,
                    Ok(Ok(Some(paths))) if destination => {
                        if let Some(dir) = paths.into_iter().next() {
                            app.save(|p| p.directory = dir, cx);
                        }
                    }
                    Ok(Ok(Some(paths))) if epoch == app.state.session => app.send(paths, cx),
                    Ok(Ok(Some(_))) => app.message = "连接已改变，请重新选择文件".into(),
                    _ => app.message = "无法打开系统选择器".into(),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn main() {
    #[cfg(windows)]
    if std::env::var_os("TWINDESK_MACHINE_DIR").is_some() {
        if twindesk_runtime::run_machine().is_err() {
            std::process::exit(1);
        }
        return;
    }
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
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
                window_bounds: Some(WindowBounds::centered(None, initial, cx)),
                window_min_size: Some(minimum),
                titlebar: Some(TitlebarOptions {
                    title: Some("TwinDesk · Rust".into()),
                    appears_transparent: cfg!(target_os = "macos"),
                    ..Default::default()
                }),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| Desktop::new(window, cx))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
