//! Only register the two explicit file shortcuts while the local desktop
//! owns input. The system callback never reads the clipboard or waits on UI.
use super::{Desktop, foreground};
use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use gpui_kit::Context;
use std::sync::{Arc, Mutex};
use twindesk_core::Mode;
use twindesk_runtime::{Action, View};

#[derive(Default, Clone, PartialEq)]
struct Bindings {
    session: u64,
    copy: bool,
    paste: Option<String>,
}

impl Bindings {
    fn for_view(view: &View) -> Self {
        let p = &view.settings;
        if view.peer.is_none() || view.mode != Mode::Home || !p.file_shortcuts || !p.clipboard {
            return Self::default();
        }
        Self {
            session: view.session,
            copy: p.send_files && p.send_clip,
            paste: view
                .paste
                .as_ref()
                .filter(|_| p.receive_files && p.receive_clip)
                .map(|(token, _)| token.clone()),
        }
    }
}

fn key(code: Code) -> HotKey {
    HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), code)
}

pub(super) struct Shortcuts {
    manager: Option<GlobalHotKeyManager>,
    current: Bindings,
    registered: Vec<HotKey>,
    callback: Arc<Mutex<Bindings>>,
    pub error: Option<&'static str>,
}

impl Shortcuts {
    pub fn new(cx: &mut Context<Desktop>) -> Self {
        let (tx, rx) = flume::bounded(4);
        let callback = Arc::new(Mutex::new(Bindings::default()));
        let active = callback.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state == HotKeyState::Pressed
                && let Ok(b) = active.try_lock()
            {
                let _ = tx.try_send((event.id, b.clone()));
            }
        }));
        cx.spawn(async move |this, cx| {
            while let Ok((id, pressed)) = rx.recv_async().await {
                // Never queue a second focus lookup behind a slow OS dialog.
                let copy = id == key(Code::KeyC).id && pressed.copy;
                if pressed.session == 0
                    || !(copy || id == key(Code::KeyV).id && pressed.paste.is_some())
                {
                    continue;
                }
                let Ok(Some(task)) = this.update(cx, |app, cx| {
                    if !pressed.current(app) {
                        return None;
                    }
                    let token = pressed.paste.clone();
                    Some(cx.background_executor().spawn(async move {
                        if copy {
                            foreground::selection().map(|s| s.map(Action::CopyFiles))
                        } else {
                            let token = token.unwrap();
                            foreground::folder().map(|dir| {
                                Some(match dir {
                                    Some(path) => Action::PasteTo(token, path),
                                    None => Action::PasteFiles(token),
                                })
                            })
                        }
                    }))
                }) else {
                    continue;
                };
                let result = task.await;
                rx.drain().for_each(drop);
                if this
                    .update(cx, |app, cx| {
                        if !pressed.current(app) {
                            return;
                        }
                        match result {
                            Ok(Some(action)) => app.action(action, cx),
                            Ok(None) => app.copy_files(cx),
                            Err(message) => {
                                app.message = message;
                                cx.notify();
                            }
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            manager: None,
            current: Bindings::default(),
            registered: Vec::new(),
            callback,
            error: None,
        }
    }

    pub fn sync(&mut self, view: &View) {
        let next = Bindings::for_view(view);
        if self.current == next {
            return;
        }
        self.current = next;
        *self.callback.lock().unwrap() = Bindings::default();
        let mut wanted = Vec::new();
        if self.current.copy {
            wanted.push(key(Code::KeyC));
        }
        if self.current.paste.is_some() {
            wanted.push(key(Code::KeyV));
        }
        self.error = None;
        if self.manager.is_none() && !wanted.is_empty() {
            self.manager = GlobalHotKeyManager::new().ok();
            if self.manager.is_none() {
                self.error = Some("无法初始化系统快捷键，请使用文件剪贴板按钮。");
            }
        }
        if let Some(manager) = &self.manager {
            self.registered.retain(|k| {
                if wanted.contains(k) {
                    true
                } else if manager.unregister(*k).is_err() {
                    self.error = Some("系统未能释放文件快捷键，请退出后重试。");
                    true
                } else {
                    false
                }
            });
            for k in wanted {
                if !self.registered.contains(&k) {
                    if manager.register(k).is_ok() {
                        self.registered.push(k);
                    } else {
                        self.error =
                            Some("快捷键被占用，请使用文件剪贴板按钮，或关闭冲突应用后重新开启。");
                    }
                }
            }
            *self.callback.lock().unwrap() = self.current.clone();
        }
    }
}

impl Bindings {
    fn current(&self, app: &Desktop) -> bool {
        *self == Self::for_view(&app.state) && *self == Self::for_view(&app.runtime.snapshot())
    }
}

impl Drop for Shortcuts {
    fn drop(&mut self) {
        *self.callback.lock().unwrap() = Bindings::default();
        if let Some(manager) = &self.manager {
            let _ = manager.unregister_all(&self.registered);
        }
    }
}
