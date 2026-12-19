//! Only register opt-in shortcuts while the local desktop
//! owns input. The system callback never reads the clipboard or waits on UI.
use super::{Desktop, foreground};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use gpui_kit::{Context, FocusHandle, Keystroke, Subscription, Window};
use std::sync::{Arc, Mutex};
use twindesk_core::Mode;
use twindesk_runtime::{Action, Preferences, View};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shortcut {
    Copy,
    Paste,
    Emergency,
}

impl Shortcut {
    fn value(self, p: &Preferences) -> &str {
        match self {
            Self::Copy => &p.copy_shortcut,
            Self::Paste => &p.paste_shortcut,
            Self::Emergency => &p.emergency_keys,
        }
    }

    pub fn label(self, p: &Preferences) -> String {
        let value = self.value(p);
        let value = if parse(value).is_some() {
            value
        } else if self == Self::Emergency {
            "Control+Alt+Command+Escape"
        } else {
            return "无效组合".into();
        };
        let label = value.replace("Escape", "Esc");
        if cfg!(windows) {
            label.replace("Control", "Ctrl").replace("Command", "Win")
        } else if cfg!(target_os = "linux") {
            label.replace("Control", "Ctrl").replace("Command", "Super")
        } else {
            label.replace("Alt", "Option")
        }
    }

    fn check(self, p: &Preferences, key: &Keystroke) -> Result<String, &'static str> {
        let m = key.modifiers;
        let mut parts = Vec::new();
        for (pressed, name) in [
            (m.control, "Control"),
            (m.alt, "Alt"),
            (m.shift, "Shift"),
            (m.platform, "Command"),
        ] {
            if pressed {
                parts.push(name);
            }
        }
        let main = key.key.to_ascii_uppercase();
        parts.push(match main.as_str() {
            "ESCAPE" => "Escape",
            "SPACE" => "Space",
            _ => &main,
        });
        let value = parts.join("+");
        let new = parse(&value).ok_or("请按至少两个修饰键和一个字母、数字、F1–F12、空格或 Esc")?;
        if (p.history_shortcut && Some(new) == parse("Control+Alt+H"))
            || [Self::Copy, Self::Paste, Self::Emergency]
                .into_iter()
                .any(|other| self != other && parse(other.value(p)) == Some(new))
        {
            return Err("该组合已用于另一项快捷键，请换一个");
        }
        Ok(value)
    }
}

// A canonical subset understood both by global-hotkey and by both helpers.
// Reject unmodified keys, duplicate modifiers and edited profiles that would
// intercept ordinary typing/copy/paste.
fn parse(value: &str) -> Option<HotKey> {
    let (mods, key) = value.rsplit_once('+')?;
    let mut bits = 0u8;
    for name in mods.split('+') {
        let bit = match name {
            "Control" => 1,
            "Alt" => 2,
            "Shift" => 4,
            "Command" => 8,
            _ => return None,
        };
        if bits & bit != 0 {
            return None;
        }
        bits |= bit;
    }
    let supported = matches!(key.as_bytes(), [b'A'..=b'Z' | b'0'..=b'9'] | [b'F', b'1'..=b'9'] | [b'F', b'1', b'0'..=b'2'])
        || matches!(key, "Escape" | "Space");
    if !supported || bits.count_ones() < 2 {
        return None;
    }
    value.parse().ok()
}

pub(crate) fn file_hint(p: &Preferences) -> String {
    let copy = Shortcut::Copy.label(p);
    let paste = Shortcut::Paste.label(p);
    if p.language == 1 {
        let manager = if cfg!(windows) {
            "File Explorer"
        } else {
            "Finder"
        };
        return format!(
            "In {manager}, press {copy} to share selected files or {paste} to paste into the current folder. Change these shortcuts in Keyboard."
        );
    }
    let manager = if cfg!(windows) {
        "文件资源管理器"
    } else {
        "Finder"
    };
    format!(
        "在 {manager} 中，按 {copy} 共享选中的文件，按 {paste} 将对方的文件粘贴到当前文件夹。在「键盘」中可更改快捷键。"
    )
}

#[derive(Default, Clone, PartialEq)]
struct Bindings {
    session: u64,
    history: Option<HotKey>,
    copy: Option<HotKey>,
    paste: Option<(HotKey, String)>,
    invalid: bool,
}

impl Bindings {
    fn for_view(view: &View) -> Self {
        let p = &view.settings;
        if view.peer.is_none() || view.mode != Mode::Home || view.alternate_input || !p.clipboard {
            return Self::default();
        }
        if !p.file_shortcuts && !p.history_shortcut {
            return Self::default();
        }
        let history = p.history_shortcut.then(|| parse("Control+Alt+H")).flatten();
        let copy = parse(&p.copy_shortcut);
        let paste = parse(&p.paste_shortcut);
        let emergency = parse(&p.emergency_keys);
        if history.is_some()
            && (history == emergency || (p.file_shortcuts && (history == copy || history == paste)))
        {
            return Self {
                invalid: true,
                ..Self::default()
            };
        }
        if !p.file_shortcuts {
            return Self {
                session: view.session,
                history,
                ..Self::default()
            };
        }
        if copy.is_none()
            || paste.is_none()
            || copy == paste
            || copy == emergency
            || paste == emergency
        {
            return Self {
                invalid: true,
                ..Self::default()
            };
        }
        Self {
            session: view.session,
            history,
            copy: copy.filter(|_| p.send_files && p.send_clip),
            paste: view
                .paste
                .as_ref()
                .filter(|_| p.receive_files && p.receive_clip)
                .and_then(|(token, _)| paste.map(|key| (key, token.clone()))),
            invalid: false,
        }
    }
}

struct Recording {
    shortcut: Shortcut,
    focus: FocusHandle,
    _subscriptions: [Subscription; 2],
}

pub(super) struct Shortcuts {
    manager: Option<GlobalHotKeyManager>,
    current: Bindings,
    registered: Vec<HotKey>,
    callback: Arc<Mutex<Bindings>>,
    recording: Option<Recording>,
    pub error: Option<&'static str>,
}

impl Shortcuts {
    pub fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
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
        cx.spawn_in(window, async move |this, cx| {
            while let Ok((id, pressed)) = rx.recv_async().await {
                if pressed.history.is_some_and(|key| key.id == id) {
                    let result = this.update_in(cx, |app, window, cx| {
                        if pressed.current(app) {
                            #[cfg(windows)]
                            app.capture_history_target();
                            app.search.dismiss();
                            app.quick_history = true;
                            app.page = super::Page::Clipboard;
                            app.message.clear();
                            cx.notify();
                            #[cfg(windows)]
                            return super::resident::windows::hwnd(window);
                            #[cfg(not(windows))]
                            {
                                cx.activate(true);
                                window.activate_window();
                            }
                        }
                        #[cfg(windows)]
                        None
                    });
                    #[cfg(windows)]
                    if let Ok(Some(hwnd)) = result {
                        super::resident::windows::show(hwnd);
                    }
                    #[cfg(not(windows))]
                    let _ = result;
                    continue;
                }
                // Never queue a second focus lookup behind a slow OS dialog.
                let copy = pressed.copy.is_some_and(|key| key.id == id);
                if pressed.session == 0
                    || !(copy || pressed.paste.as_ref().is_some_and(|(key, _)| key.id == id))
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
                            let (_, token) = token.unwrap();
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
                            Ok(Some(Action::PasteFiles(token))) => app.paste_into_app(token, cx),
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
            recording: None,
            error: None,
        }
    }

    pub fn sync(&mut self, view: &View) {
        if view.mode != Mode::Home || view.port == 0 {
            self.recording = None;
        }
        let next = if cfg!(target_os = "linux") || self.recording.is_some() {
            Bindings::default()
        } else {
            Bindings::for_view(view)
        };
        if self.current == next {
            return;
        }
        self.current = next;
        *self.callback.lock().unwrap() = Bindings::default();
        let mut wanted = Vec::new();
        if let Some(key) = self.current.history {
            wanted.push(key);
        }
        if let Some(key) = self.current.copy {
            wanted.push(key);
        }
        if let Some((key, _)) = &self.current.paste {
            wanted.push(*key);
        }
        self.error = self
            .current
            .invalid
            .then_some("文件快捷键无效或重复，请在「键盘」中重新设置。");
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
                        self.error = Some(if self.current.history == Some(k) {
                            "Ctrl+Alt+H 已被占用，请使用剪贴板页面。"
                        } else if self.current.copy == Some(k) {
                            "无法注册「共享所选文件」快捷键，请在「键盘」中更换组合。"
                        } else {
                            "无法注册「粘贴对方文件」快捷键，请在「键盘」中更换组合。"
                        });
                    }
                }
            }
            *self.callback.lock().unwrap() = self.current.clone();
        }
    }

    pub fn recording(&self, shortcut: Shortcut) -> Option<&FocusHandle> {
        self.recording
            .as_ref()
            .filter(|r| r.shortcut == shortcut)
            .map(|r| &r.focus)
    }
}

impl Desktop {
    pub(crate) fn record_shortcut(
        &mut self,
        shortcut: Shortcut,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = cx.focus_handle();
        let blur = cx.on_blur(&focus, window, |app, _, cx| app.end_recording(cx));
        let inactive = cx.observe_window_activation(window, |app, _, cx| app.end_recording(cx));
        focus.focus(window, cx);
        self.shortcuts.recording = Some(Recording {
            shortcut,
            focus,
            _subscriptions: [blur, inactive],
        });
        self.shortcuts.sync(&self.state);
        self.message.clear();
        cx.notify();
    }

    pub(crate) fn end_recording(&mut self, cx: &mut Context<Self>) {
        self.shortcuts.recording = None;
        self.shortcuts.sync(&self.state);
        self.message.clear();
        cx.notify();
    }

    pub(crate) fn save_shortcut(
        &mut self,
        shortcut: Shortcut,
        key: &Keystroke,
        cx: &mut Context<Self>,
    ) {
        if self.shortcuts.recording(shortcut).is_none() {
            return;
        }
        if key.key == "escape" && key.modifiers == Default::default() {
            return self.end_recording(cx);
        }
        match shortcut.check(&self.state.settings, key) {
            Err(message) => {
                self.message = message.into();
                cx.notify();
            }
            Ok(value) => {
                self.end_recording(cx);
                self.save(
                    |p| match shortcut {
                        Shortcut::Copy => p.copy_shortcut = value,
                        Shortcut::Paste => p.paste_shortcut = value,
                        Shortcut::Emergency => p.emergency_keys = value,
                    },
                    cx,
                );
            }
        }
    }
}

impl Bindings {
    fn current(&self, app: &Desktop) -> bool {
        *self == app.shortcuts.current && *self == Self::for_view(&app.runtime.snapshot())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorder_rejects_typing_and_conflicts_and_formats_the_active_keys() {
        let mut p = Preferences::default();
        for value in ["A", "Shift+B", "Control+C", "Alt+Alt+V", "Shift+Alt+F21"] {
            assert!(parse(value).is_none());
        }
        assert!(parse(&p.emergency_keys).is_some());
        let mut key = Keystroke::default();
        key.modifiers.control = true;
        key.modifiers.alt = true;
        key.key = "v".into();
        assert!(Shortcut::Copy.check(&p, &key).is_err());
        key.key = "f9".into();
        p.copy_shortcut = Shortcut::Copy.check(&p, &key).unwrap();
        assert_eq!(p.copy_shortcut, "Control+Alt+F9");
        assert!(file_hint(&p).contains("+F9"));
        assert!(Shortcut::Emergency.check(&p, &key).is_err());
    }

    #[test]
    fn history_shortcut_never_intercepts_normal_paste_or_driven_input() {
        let mut view = View {
            peer: Some("test".into()),
            session: 8,
            ..View::default()
        };
        assert!(Bindings::for_view(&view).history.is_none());
        std::sync::Arc::make_mut(&mut view.settings).history_shortcut = true;
        std::sync::Arc::make_mut(&mut view.settings).clipboard = true;
        let bindings = Bindings::for_view(&view);
        assert_eq!(bindings.history, parse("Control+Alt+H"));
        assert!(bindings.copy.is_none() && bindings.paste.is_none());
        view.mode = Mode::Driven;
        assert!(Bindings::for_view(&view).history.is_none());
    }

    #[test]
    fn file_bindings_follow_permissions_session_offer_and_key_changes() {
        let mut view = View {
            peer: Some("peer".into()),
            session: 7,
            ..View::default()
        };
        let p = std::sync::Arc::make_mut(&mut view.settings);
        p.file_shortcuts = true;
        p.clipboard = true;
        p.receive_files = true;
        p.copy_shortcut = "Alt+Shift+B".into();
        let initial = Bindings::for_view(&view);
        assert_eq!(initial.copy, parse("Alt+Shift+B"));
        assert!(initial.paste.is_none());
        view.paste = Some(("token".into(), 3));
        let with_offer = Bindings::for_view(&view);
        assert_eq!(
            with_offer.paste.as_ref().unwrap().0,
            parse("Control+Alt+V").unwrap()
        );
        std::sync::Arc::make_mut(&mut view.settings).paste_shortcut = "Shift+Command+K".into();
        assert!(Bindings::for_view(&view) != with_offer);
        std::sync::Arc::make_mut(&mut view.settings).send_clip = false;
        assert!(Bindings::for_view(&view).copy.is_none());
        view.mode = Mode::Driving;
        assert!(Bindings::for_view(&view) == Bindings::default());
        view.mode = Mode::Home;
        std::sync::Arc::make_mut(&mut view.settings).paste_shortcut = "Shift+Alt+B".into();
        assert!(Bindings::for_view(&view).invalid);
    }
}
