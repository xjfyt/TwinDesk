//! One router and four bounded workers per authenticated connection. Only
//! the input worker can write to the helper. Never pass a wire object to it
//! as a local command, even if the object contains a `cmd` field.
use super::{Action, Preferences, State, settings};
use anyhow::{Result, ensure};
use flume::{Receiver, Sender};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    thread,
    time::Duration,
};
use twindesk_clipboard as clip;
use twindesk_core::Mode;
use twindesk_drag as drag;
use twindesk_files as files;
use twindesk_input as input;

pub(super) enum Request {
    Save(Preferences),
    Act(Action),
}

pub(super) struct Active {
    requests: Option<Sender<Request>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Active {
    pub(super) fn start(
        id: String,
        prefs: Preferences,
        state: State,
        outgoing: Sender<Value>,
        incoming: Receiver<Value>,
    ) -> Self {
        let (requests, rx) = flume::bounded(16);
        let worker = thread::spawn(move || {
            // Dropping our session-specific channels closes only this relay.
            // A global Disconnect could accidentally cancel a later reconnect.
            let result = serve(id, prefs, &state, outgoing, incoming.clone(), rx);
            if result.is_err() && !incoming.is_disconnected() {
                state.warn("共享服务中断，请重新连接");
            }
        });
        Self {
            requests: Some(requests),
            worker: Some(worker),
        }
    }

    pub(super) fn send(&self, request: Request) -> Result<()> {
        self.requests
            .as_ref()
            .unwrap()
            .try_send(request)
            .map_err(|_| anyhow::anyhow!("会话不可用"))
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        self.requests.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Port<C, E> {
    cmd: Sender<C>,
    events: Receiver<E>,
}

fn worker<'a, C: Send + 'static, E: Send + 'static>(
    scope: &'a thread::Scope<'a, '_>,
    capacity: usize,
    run: impl FnOnce(Receiver<C>, Sender<E>) -> Result<()> + Send + 'a,
) -> Port<C, E> {
    let (cmd, rx) = flume::bounded(capacity);
    let (tx, events) = flume::bounded(64);
    scope.spawn(move || {
        let _ = run(rx, tx);
    });
    Port { cmd, events }
}

impl<C, E> Port<C, E> {
    fn push(&self, cmd: C) -> Result<()> {
        // A missing consumer cannot silently drop key-up, cancel or data frames.
        self.cmd
            .send_timeout(cmd, Duration::from_millis(350))
            .map_err(|_| anyhow::anyhow!("共享队列已不可用"))
    }
}

struct Router {
    input: Port<input::Command, input::Event>,
    clip: Port<clip::Command, clip::Event>,
    files: Port<files::Command, files::Event>,
    drag: Port<drag::Command, drag::Event>,
    drag_ids: HashMap<String, HashSet<String>>,
    settings: Preferences,
    mode: Mode,
}

impl Router {
    fn wire(&mut self, m: Value) -> Result<()> {
        let Some(t) = m["t"].as_str() else {
            return Ok(());
        };
        if t.starts_with("k.") || t.starts_with("kvm.") || matches!(t, "ping" | "pong") {
            self.input.push(input::Command::Wire(m))
        } else if t == "clip" || t.starts_with("clip.") {
            self.clip.push(clip::Command::Wire(m))
        } else if t.starts_with("drag.") {
            // A second drag may be refused while an earlier drop is still
            // streaming. Retire only the manifest that actually finished.
            if t == "drag.start"
                && let Some(tag) = m["drag"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 64)
            {
                ensure!(self.drag_ids.len() < 32, "拖放清单队列已满");
                self.drag_ids.entry(tag.to_owned()).or_default();
            }
            self.drag.push(drag::Command::Wire(m))
        } else if t.starts_with("fclip.") {
            self.files.push(files::Command::Wire(m))
        } else if t.starts_with("file.") || t.starts_with("files.") {
            let id = m["id"].as_str().unwrap_or_default();
            if t == "file.offer" && m["drop"] == "drag" {
                let outstanding: usize = self.drag_ids.values().map(HashSet::len).sum();
                if let Some(ids) = m["drag"]
                    .as_str()
                    .and_then(|tag| self.drag_ids.get_mut(tag))
                {
                    ensure!(
                        !id.is_empty() && id.len() <= 128 && outstanding < 10_000,
                        "拖放清单无效"
                    );
                    ids.insert(id.to_owned());
                }
                return self.drag.push(drag::Command::Wire(m));
            }
            let is_drag = self.drag_ids.values().any(|ids| ids.contains(id))
                || (id.starts_with("drag-")
                    && matches!(
                        t,
                        "file.accept" | "file.refuse" | "file.done" | "file.cancel"
                    ));
            if matches!(t, "file.end" | "file.cancel") {
                for ids in self.drag_ids.values_mut() {
                    ids.remove(id);
                }
            }
            if is_drag {
                self.drag.push(drag::Command::Wire(m))
            } else {
                self.files.push(files::Command::Wire(m))
            }
        } else {
            Ok(())
        }
    }

    fn update(&mut self, next: Preferences) -> Result<()> {
        let old = &self.settings;
        if old.input() != next.input() {
            self.input.push(input::Command::Settings(next.input()))?;
        }
        if old.clipboard() != next.clipboard() {
            self.clip.push(clip::Command::Settings(next.clipboard()))?;
        }
        if old.files() != next.files() {
            self.files.push(files::Command::Settings(next.files()))?;
        }
        if old.drag() != next.drag() {
            self.drag.push(drag::Command::Settings(next.drag()))?;
        }
        self.settings = next;
        Ok(())
    }

    fn handle_input(&mut self, event: input::Event, state: &State) -> Result<()> {
        match event {
            input::Event::Mode(mode) => {
                if self.mode != mode {
                    if mode == Mode::Driving || self.mode == Mode::Driven && mode == Mode::Home {
                        self.clip.push(clip::Command::Switch)?;
                    }
                    self.mode = mode;
                    self.drag.push(drag::Command::Mode(mode))?;
                    state.edit(|v| v.mode = mode);
                }
            }
            input::Event::Status(text) => state.edit(|v| v.input = text),
            #[cfg(windows)]
            input::Event::Service(on) => state.edit(|v| v.via_service = on),
            input::Event::DragStart(tag, paths) => {
                self.drag.push(drag::Command::Start(tag, paths))?
            }
            input::Event::DragDrop => self.drag.push(drag::Command::Drop)?,
            input::Event::DragCancel => self.drag.push(drag::Command::Cancel)?,
            input::Event::DragHelper(msg) => self.drag.push(drag::Command::Helper(msg))?,
        }
        Ok(())
    }
}

enum Next {
    Stop,
    Failed,
    Request(Request),
    Wire(Value),
    Input(input::Event),
    Files(files::Event),
    Clipboard(clip::Event),
    Drag(drag::Event),
}

fn serve(
    id: String,
    prefs: Preferences,
    state: &State,
    outgoing: Sender<Value>,
    incoming: Receiver<Value>,
    requests: Receiver<Request>,
) -> Result<()> {
    thread::scope(|scope| {
        let mut router = Router {
            input: worker(scope, 256, |cmd, e| {
                #[cfg(windows)]
                let professional = {
                    let view = state.view.lock().unwrap();
                    let pro = &view.professional;
                    pro.available
                        && pro.enabled
                        && pro.active
                        && !pro.busy
                        && std::env::var_os("TWINDESK_HELPER").is_none()
                        && std::env::var_os("TWINDESK_PROFILE").is_none()
                };
                input::run(
                    settings::helper(),
                    #[cfg(windows)]
                    professional,
                    prefs.input(),
                    cmd,
                    e,
                    outgoing.clone(),
                )
            }),
            clip: worker(scope, 16, |cmd, e| {
                clip::run(id, prefs.clipboard(), cmd, e, outgoing.clone())
            }),
            files: worker(scope, 32, |cmd, e| {
                files::run(prefs.files(), cmd, e, outgoing.clone())
            }),
            drag: worker(scope, 32, |cmd, e| {
                drag::run(prefs.drag(), cmd, e, outgoing.clone())
            }),
            settings: prefs.clone(),
            mode: Mode::Home,
            drag_ids: HashMap::new(),
        };
        while !requests.is_disconnected() && !incoming.is_disconnected() {
            let next = flume::Selector::new()
                .recv(&requests, |v| v.map(Next::Request).unwrap_or(Next::Stop))
                .recv(&router.input.events, |v| {
                    v.map(Next::Input).unwrap_or(Next::Failed)
                })
                .recv(&incoming, |v| v.map(Next::Wire).unwrap_or(Next::Stop))
                .recv(&router.drag.events, |v| {
                    v.map(Next::Drag).unwrap_or(Next::Failed)
                })
                .recv(&router.clip.events, |v| {
                    v.map(Next::Clipboard).unwrap_or(Next::Failed)
                })
                .recv(&router.files.events, |v| {
                    v.map(Next::Files).unwrap_or(Next::Failed)
                })
                .wait();
            match next {
                Next::Stop => break,
                Next::Failed => anyhow::bail!("共享服务退出"),
                Next::Wire(m) => router.wire(m)?,
                Next::Request(Request::Save(p)) => router.update(p)?,
                Next::Request(Request::Act(action)) => match action {
                    Action::Home => router.input.push(input::Command::Home)?,
                    Action::PauseFiles(paused) => {
                        router.files.push(files::Command::Pause(paused))?
                    }
                    Action::CancelFiles => {
                        router.files.push(files::Command::Cancel)?;
                        router.drag.push(drag::Command::Cancel)?;
                    }
                    Action::Send(paths) => router.files.push(files::Command::Send(paths))?,
                    Action::CopyFiles(paths) => router.files.push(files::Command::Copy(paths))?,
                    Action::PasteFiles(token) => router.files.push(files::Command::Paste(token))?,
                    Action::Copy(text) => router.clip.push(clip::Command::CopyText(text))?,
                },
                Next::Input(e) => router.handle_input(e, state)?,
                Next::Clipboard(clip::Event::Status(text)) => state.edit(|v| v.clipboard = text),
                Next::Drag(e) => match e {
                    drag::Event::Retired(tag) => {
                        router.drag_ids.remove(&tag);
                    }
                    drag::Event::Arm { wire_id, command } => router
                        .input
                        .push(input::Command::ArmDrag { wire_id, command })?,
                    drag::Event::Helper(m) => router.input.push(input::Command::DragHelper(m))?,
                    drag::Event::Policy(on) => {
                        router.input.push(input::Command::DragPolicy(on))?;
                        state.edit(|v| v.can_drag_to_peer = on);
                    }
                    drag::Event::Status(text) => state.edit(|v| v.drag = text),
                },
                Next::Files(e) => state.edit(|v| {
                    v.files = match e {
                        files::Event::SendState { active, paused } => {
                            v.sending = active;
                            v.paused = paused;
                            return;
                        }
                        files::Event::Paste(grant) => {
                            v.paste = grant;
                            return;
                        }
                        files::Event::Status(text) => text,
                        files::Event::Progress {
                            name,
                            received,
                            bytes,
                            total,
                        } => {
                            let direction = if received {
                                "正在接收"
                            } else {
                                "正在发送"
                            };
                            let percent = bytes.saturating_mul(100).checked_div(total).unwrap_or(0);
                            format!("{direction} {name} · {percent}%")
                        }
                        files::Event::Done(path) => {
                            let message = format!("已接收：{}", path.display());
                            v.last_received = Some(path);
                            message
                        }
                    }
                }),
            }
        }
        Ok(())
    })
}
