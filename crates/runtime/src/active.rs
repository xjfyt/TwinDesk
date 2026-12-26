//! One router, bounded business workers and an optional LAN biometric worker. Only
//! local workers construct helper commands. Never pass a wire object to a
//! helper as a local command, even if the object contains a `cmd` field.
mod ahead;
mod presentation;
mod tablet_clip;
mod tablet_input;
mod tablet_reverse;

#[cfg(target_os = "macos")]
use super::unlock;
#[cfg(windows)]
use super::unlock_host as unlock;
use super::{Action, Preferences, State, device, folders, history::Meter, media, settings};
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
use twindesk_input::{self as input, FocusChange};

pub(super) struct Session {
    pub companion: bool,
    pub input_outgoing: Sender<Value>,
    pub profile: std::path::PathBuf,
    pub local_id: String,
    pub peer_id: String,
    pub resume: files::ResumeStore,
    #[cfg(any(target_os = "macos", windows))]
    pub lan: bool,
}

pub(super) enum Request {
    #[cfg(windows)]
    RefreshInput,
    Save(Box<Preferences>, Option<files::ResumeEpoch>),
    Act(Action, Option<files::ResumeEpoch>),
}

pub(super) struct Active {
    requests: Option<Sender<Request>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Active {
    pub(super) fn start(
        session: Session,
        prefs: Preferences,
        state: State,
        outgoing: Sender<Value>,
        incoming: Receiver<Value>,
    ) -> Self {
        let (requests, rx) = flume::bounded(16);
        let worker = thread::spawn(move || {
            // Dropping our session-specific channels closes only this relay.
            // A global Disconnect could accidentally cancel a later reconnect.
            let result = serve(session, prefs, &state, outgoing, incoming.clone(), rx);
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

const QUEUE_TIMEOUT: Duration = Duration::from_millis(350);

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
            .send_timeout(cmd, QUEUE_TIMEOUT)
            .map_err(|_| anyhow::anyhow!("共享队列已不可用"))
    }
}

impl Port<device::Command, device::View> {
    fn push_wire(&self, message: Value) -> Result<()> {
        if message["t"] != "notify.item" {
            return self.push(device::Command::Wire(message));
        }
        // A slow system banner must not stall input routing. Leave room for
        // a policy change and an action reply. Legacy notices have ordered
        // updates and removals, so only notify.item can be skipped.
        let depth = self.cmd.len();
        if depth > 0
            && self
                .cmd
                .capacity()
                .is_some_and(|cap| cap.saturating_sub(depth) <= 2)
        {
            ensure!(!self.cmd.is_disconnected(), "共享队列已不可用");
            return Ok(());
        }
        match self.cmd.try_send(device::Command::Wire(message)) {
            Ok(()) | Err(flume::TrySendError::Full(_)) => Ok(()),
            Err(flume::TrySendError::Disconnected(_)) => anyhow::bail!("共享队列已不可用"),
        }
    }
}

#[cfg(test)]
mod tests;

struct Router {
    #[cfg(any(target_os = "macos", windows))]
    unlock: Option<Sender<unlock::Request>>,
    input: Port<input::Command, input::Event>,
    clip: Port<clip::Command, clip::Event>,
    folders: Port<folders::Command, folders::View>,
    media: Port<media::Command, media::View>,
    device: Port<device::Command, device::View>,
    files: Port<files::Command, files::Event>,
    drag: Port<drag::Command, drag::Event>,
    drag_ids: HashMap<String, HashSet<String>>,
    settings: Preferences,
    presentation: Option<presentation::Pause>,
    mode: Mode,
}

#[cfg(windows)]
fn service_allowed(state: &State) -> bool {
    let view = state.view.lock().unwrap();
    let pro = &view.professional;
    pro.available
        && pro.enabled
        && pro.active
        && !pro.busy
        && std::env::var_os("TWINDESK_HELPER").is_none()
        && std::env::var_os("TWINDESK_PROFILE").is_none()
}

impl Router {
    fn wire(&mut self, m: Value, ahead: &mut ahead::Ahead<'_>) -> Result<()> {
        let Some(t) = m["t"].as_str() else {
            return Ok(());
        };
        #[cfg(any(target_os = "macos", windows))]
        if t.starts_with("unlock.") {
            if (self.settings.touch_id || t == "unlock.hi")
                && let Some(port) = &self.unlock
            {
                let _ = port.try_send(unlock::Request::Wire(m));
            }
            return Ok(());
        }
        if t == "folder.chunk" {
            ahead.chunk(
                &self.folders.cmd,
                folders::Command::Wire(m),
                &self.input.cmd,
                &self.drag_ids,
            )
        } else if t.starts_with("folder.") {
            self.folders.push(folders::Command::Wire(m))
        } else if matches!(t, "media.frame" | "media.audio") {
            // Late samples are expendable. Never make key release wait for a
            // decoder or a slow audio endpoint. Control messages remain reliable.
            match self.media.cmd.try_send(media::Command::Wire(m)) {
                Ok(()) | Err(flume::TrySendError::Full(_)) => Ok(()),
                Err(flume::TrySendError::Disconnected(_)) => anyhow::bail!("影音服务已关闭"),
            }
        } else if t.starts_with("media.") {
            self.media.push(media::Command::Wire(m))
        } else if t.starts_with("device.")
            || t.starts_with("notify.")
            || matches!(t, "rz.policy" | "rz.offer" | "rz.clear")
            || matches!(t, "notif" | "notif.policy" | "notif.gone")
        {
            self.device.push_wire(m)
        } else if t.starts_with("k.") || t.starts_with("kvm.") || matches!(t, "ping" | "pong") {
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
        } else if t == "fclip.offer" && m["auto"] == true {
            if self.settings.files().auto_paste
                && let Some(sequence) = clip::sequence()
            {
                self.files.push(files::Command::AutoOffer(m, sequence))?;
            }
            Ok(())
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
            } else if t == "file.chunk" {
                ahead.chunk(
                    &self.files.cmd,
                    files::Command::Wire(m),
                    &self.input.cmd,
                    &self.drag_ids,
                )
            } else {
                self.files.push(files::Command::Wire(m))
            }
        } else {
            Ok(())
        }
    }

    fn update(&mut self, next: Preferences) -> Result<()> {
        let old = &self.settings;
        self.update_sharing(&next, self.presentation.is_some())?;
        if old.folder_settings() != next.folder_settings() {
            self.folders
                .push(folders::Command::Settings(next.folder_settings()))?;
        }
        #[cfg(any(target_os = "macos", windows))]
        if old.touch_id != next.touch_id
            && let Some(port) = &self.unlock
        {
            ensure!(
                port.try_send(unlock::Request::Enabled(next.touch_id))
                    .is_ok(),
                "无法切换 Touch ID"
            );
        }
        if old.input() != next.input() {
            self.input.push(input::Command::Settings(next.input()))?;
        }
        if old.clipboard() != next.clipboard() {
            self.clip.push(clip::Command::Settings(next.clipboard()))?;
        }
        if old.drag() != next.drag() {
            self.drag.push(drag::Command::Settings(next.drag()))?;
        }
        self.settings = next;
        Ok(())
    }

    fn handle_input(&mut self, event: input::Event, state: &State) -> Result<()> {
        match event {
            input::Event::Cross(_) => {} // handled by the session selector
            input::Event::Mode(mode) => {
                if self.mode != mode {
                    if mode == Mode::Driving || self.mode == Mode::Driven && mode == Mode::Home {
                        self.clip.push(clip::Command::Switch)?;
                    }
                    self.mode = mode;
                    self.drag.push(drag::Command::Mode(mode))?;
                    self.media.push(media::Command::Mode(mode))?;
                    state.edit(|v| {
                        v.mode = mode;
                        if mode != Mode::Home {
                            v.input.clear();
                        }
                    });
                }
            }
            input::Event::Status(text) => state.edit(|v| v.input = text),
            input::Event::Controls(controls) => {
                // Publish the path and control capabilities in one snapshot.
                #[cfg(windows)]
                let on = controls.service_ready;
                #[cfg(windows)]
                let mut changed = false;
                state.edit(|v| {
                    #[cfg(windows)]
                    {
                        changed = v.via_service != on;
                        v.via_service = on;
                    }
                    v.controls = controls;
                });
                #[cfg(windows)]
                if changed && let Some(tx) = &self.unlock {
                    let _ = tx.try_send(unlock::Request::Service(on));
                }
            }
            #[cfg(windows)]
            input::Event::Biometric(m) => {
                if let Some(tx) = &self.unlock {
                    let _ = tx.try_send(unlock::Request::Reply(m));
                }
            }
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

struct Armed {
    target: super::InputTarget,
    token: u64,
    shortcut: bool,
    // Sender is owned by the exact companion session, never the supervisor.
    ended: Receiver<()>,
}

impl Armed {
    // The second opt-in must refer to the same live companion, not merely
    // another runtime whose local session counter happens to match.
    fn may_enable_through(&self, target: &super::InputTarget, prefs: &Preferences) -> bool {
        self.shortcut
            && !self.ended.is_disconnected()
            && self.target.session == target.session
            && self.target.side == target.side
            && prefs.crossing_modifier == 0
            && prefs.companion_side == target.side
            && self
                .target
                .commands
                .upgrade()
                .zip(target.commands.upgrade())
                .is_some_and(|(a, b)| a.same_channel(&b))
    }
}

fn arm(
    router: &Router,
    state: &State,
    target: Option<super::InputTarget>,
    token: u64,
    shortcut: bool,
    through: bool,
) -> Result<Option<Armed>> {
    let mut armed = None;
    if let Some(target) = target {
        let (watch, ended) = flume::bounded(0);
        if router.mode == Mode::Home
            && router.settings.mouse
            && (!shortcut || router.settings.keyboard)
            && router.settings.drive
            && target.side == router.settings.companion_side
            && state.view.lock().unwrap().controls.extra_available
            && let Some(commands) = target.commands.upgrade()
            && commands
                .try_send(super::Command::Act(
                    target.session,
                    Action::WatchTarget(watch),
                ))
                .is_ok()
        {
            armed = Some(Armed {
                target,
                token,
                shortcut,
                ended,
            });
        } else {
            state.warn("额外设备触边不可用，请检查屏幕位置和连接");
        }
    }
    router.input.push(input::Command::ArmTarget(
        armed.as_ref().map(|a| (a.token, a.target.side)),
        shortcut && armed.is_some(),
        through && shortcut && armed.is_some(),
    ))?;
    state.edit(|v| {
        v.edge_enabled = armed.is_some();
        v.peer_shortcut = shortcut && armed.is_some();
        v.peer_through = through && v.peer_shortcut;
    });
    Ok(armed)
}

struct Lending {
    handoff: Option<input::Handoff>,
    revoke: Option<Sender<()>>,
    released: Receiver<()>,
}

impl Lending {
    fn revoke(&mut self) {
        if let Some(edge) = &self.handoff {
            edge.revoke();
        }
        self.revoke.take();
    }
}

impl Drop for Lending {
    fn drop(&mut self) {
        // When the primary disconnects, let the companion release its helper
        // before a reconnect can request the same process-wide slot.
        self.revoke();
        if !self.released.is_disconnected() {
            let _ = self.released.recv_timeout(Duration::from_secs(4));
        }
    }
}

fn focus(
    input: &Port<input::Command, input::Event>,
    change: FocusChange,
    handoff: Option<&input::Handoff>,
) -> Result<bool> {
    let (done, ack) = flume::bounded(1);
    input.push(input::Command::Focus {
        change,
        done,
        handoff: handoff.cloned(),
    })?;
    // A timed-out helper must not be treated as released. Drop the session
    // rather than allow a second owner or replay a delayed acknowledgement.
    ack.recv_timeout(Duration::from_secs(4))
        .map_err(|_| anyhow::anyhow!("切换键鼠超时"))
}

fn lend(
    router: &Router,
    state: &State,
    target: &super::InputTarget,
    handoff: Option<input::Handoff>,
) -> Result<Option<Lending>> {
    let reverse = target.tablet_control == Some(super::TabletControl::AllowRemote);
    {
        let view = state.view.lock().unwrap();
        if target.tablet_control.is_some()
            && (handoff.is_some()
                || view.via_service
                || !view.tablet_active
                || !router.settings.multi_device
                || view.presentation_until.is_some()
                || target.side != router.settings.companion_side)
        {
            drop(view);
            state.warn("平板连接或控制权限已改变，请返回本机后重试。");
            return Ok(None);
        }
        if reverse && !router.settings.driven {
            drop(view);
            state.warn("请先在鼠标设置中允许对方控制本机。");
            return Ok(None);
        }
        if router.mode != Mode::Home
            || view.controls.locked
            || view.controls.direct.exclusive()
            || view.professional.busy
            || !router.settings.mouse
            || (!reverse && !router.settings.drive)
            || view.peer.is_none()
        {
            drop(view);
            state.warn("请先返回本机、停止手柄直通、解除锁定并开启控制对方");
            return Ok(None);
        }
    }
    let Some(commands) = target.commands.upgrade() else {
        return Ok(None);
    };
    if !focus(&router.input, FocusChange::Lend, handoff.as_ref())? {
        state.warn("键鼠仍在使用，请先返回本机");
        return Ok(None);
    }
    let (revoke, revoked) = flume::bounded(0);
    let (released_tx, released) = flume::bounded(0);
    let mut settings = router.settings.input();
    settings.side = target.side;
    settings.along = 0;
    settings.driven = reverse;
    settings.drive = !reverse;
    let grant = super::InputGrant {
        _slot: target.slot.clone(),
        tablet_reverse: reverse,
        take_now: target.tablet_control == Some(super::TabletControl::Take),
        handoff: handoff.clone(),
        settings: Box::new(settings),
        revoked,
        _released: released_tx,
    };
    if commands
        .try_send(super::Command::Act(
            target.session,
            Action::AcquireTarget(grant),
        ))
        .is_err()
    {
        ensure!(
            focus(&router.input, FocusChange::Acquire, handoff.as_ref())?,
            "恢复主连接失败"
        );
        state.warn("额外连接繁忙或已关闭");
        return Ok(None);
    }
    state.edit(|v| v.alternate_input = true);
    Ok(Some(Lending {
        handoff,
        revoke: Some(revoke),
        released,
    }))
}

enum Next {
    Disarm,
    Restore,
    Folders(folders::View),
    Device(device::View),
    Media(media::View),
    Stop,
    Failed,
    Request(Request),
    Wire(Value),
    Preview(super::tablet_preview::Decoded),
    PreviewGone,
    TabletInput(Value),
    Input(input::Event),
    Files(files::Event),
    Clipboard(clip::Event),
    Drag(drag::Event),
}

fn serve(
    session: Session,
    prefs: Preferences,
    state: &State,
    outgoing: Sender<Value>,
    incoming: Receiver<Value>,
    requests: Receiver<Request>,
) -> Result<()> {
    if session.companion {
        return serve_companion(session, prefs, state, outgoing, incoming, requests);
    }
    thread::scope(|scope| {
        let input = worker(scope, 256, |cmd, e| {
            #[cfg(windows)]
            let professional = service_allowed(state);
            input::run_with_focus(
                settings::helper(),
                #[cfg(windows)]
                professional,
                prefs.input(),
                true,
                cmd,
                e,
                session.input_outgoing,
            )
        });
        #[cfg(any(target_os = "macos", windows))]
        let unlock = session.lan.then(|| {
            let (tx, rx) = flume::bounded(8);
            let peer = session.peer_id.clone();
            let wire = outgoing.clone();
            let enabled = prefs.touch_id;
            #[cfg(windows)]
            let commands = input.cmd.clone();
            scope.spawn(move || {
                if unlock::run(
                    peer,
                    state,
                    enabled,
                    rx,
                    wire,
                    #[cfg(windows)]
                    commands,
                )
                .is_err()
                {
                    state.edit(|v| v.unlock.notice = "Touch ID 服务不可用".into());
                }
            });
            tx
        });
        let mut chat = super::chat::Room::default();
        let folders_peer = session.peer_id.clone();
        let device_peer = session.peer_id.clone();
        let mut router = Router {
            #[cfg(any(target_os = "macos", windows))]
            unlock,
            input,
            media: worker(scope, 8, |cmd, e| media::run(cmd, e, outgoing.clone())),
            device: worker(scope, 16, |cmd, e| {
                device::run(prefs.device.clone(), device_peer, cmd, e, outgoing.clone())
            }),
            folders: worker(scope, 32, |cmd, e| {
                folders::run(
                    prefs.folder_settings(),
                    folders_peer,
                    cmd,
                    e,
                    outgoing.clone(),
                )
            }),
            clip: worker(scope, 16, |cmd, e| {
                clip::run_with_profile(
                    session.local_id,
                    prefs.clipboard(),
                    cmd,
                    e,
                    outgoing.clone(),
                    session.profile,
                )
            }),
            files: worker(scope, 32, |cmd, e| {
                files::run_with_resume(
                    prefs.files(),
                    cmd,
                    e,
                    outgoing.clone(),
                    session.resume,
                    session.peer_id,
                )
            }),
            drag: worker(scope, 32, |cmd, e| {
                drag::run(prefs.drag(), cmd, e, outgoing.clone())
            }),
            settings: prefs.clone(),
            presentation: None,
            mode: Mode::Home,
            drag_ids: HashMap::new(),
        };
        let mut media_pressure = 0;
        let mut meters = [Meter::default(), Meter::default()];
        let mut lending: Option<Lending> = None;
        let mut armed: Option<Armed> = None;
        let mut token = 0u64;
        let mut ahead = ahead::Ahead::new(&incoming, &requests);
        while !requests.is_disconnected() && !incoming.is_disconnected() {
            let wake = if router.presentation.is_some() {
                router.presentation_tick(std::time::Instant::now(), state)?
            } else {
                None
            };
            let mut selector = flume::Selector::new();
            if let Some(bound) = &armed {
                selector = selector.recv(&bound.ended, |_| Next::Disarm);
            }
            if let Some(loan) = &lending {
                selector = selector.recv(&loan.released, |_| Next::Restore);
            }
            let selector = selector
                .recv(&requests, |v| v.map(Next::Request).unwrap_or(Next::Stop))
                .recv(&router.input.events, |v| {
                    v.map(Next::Input).unwrap_or(Next::Failed)
                })
                .recv(ahead.next(), |v| v.map(Next::Wire).unwrap_or(Next::Stop))
                .recv(&router.drag.events, |v| {
                    v.map(Next::Drag).unwrap_or(Next::Failed)
                })
                .recv(&router.clip.events, |v| {
                    v.map(Next::Clipboard).unwrap_or(Next::Failed)
                })
                .recv(&router.files.events, |v| {
                    v.map(Next::Files).unwrap_or(Next::Failed)
                })
                .recv(&router.folders.events, |v| {
                    v.map(Next::Folders).unwrap_or(Next::Failed)
                })
                .recv(&router.media.events, |v| {
                    v.map(Next::Media).unwrap_or(Next::Failed)
                })
                .recv(&router.device.events, |v| {
                    v.map(Next::Device).unwrap_or(Next::Failed)
                });
            let next = if let Some(wake) = wake {
                let Ok(event) = selector.wait_deadline(wake) else {
                    continue;
                };
                event
            } else {
                selector.wait()
            };
            match next {
                Next::Stop => break,
                Next::Disarm => {
                    if let Some(loan) = &mut lending {
                        loan.revoke();
                    }
                    armed = arm(&router, state, None, token, false, false)?;
                }
                Next::Restore => {
                    let mut loan = lending.take().unwrap();
                    let handoff = loan.handoff.take();
                    // A disconnected companion and its release can wake the
                    // selector together. Restore the helper, never a stale take.
                    if let Some(transfer) = &handoff
                        && armed.as_ref().is_none_or(|a| {
                            a.token != transfer.hit.token || a.ended.is_disconnected()
                        })
                    {
                        transfer.revoke();
                    }
                    drop(loan);
                    ensure!(
                        focus(&router.input, FocusChange::Acquire, handoff.as_ref())?,
                        "恢复主连接失败"
                    );
                    state.edit(|v| v.alternate_input = false);
                }
                Next::Failed | Next::Preview(_) | Next::PreviewGone | Next::TabletInput(_) => {
                    anyhow::bail!("共享服务退出")
                }
                Next::Wire(m) => {
                    let kind = m["t"].as_str().unwrap_or_default();
                    if matches!(kind, "device.hello" | "notify.hello") && chat.hello(&m) {
                        state.edit(|v| v.chat = chat.view.clone());
                    }
                    if kind.starts_with("td.chat.") {
                        if chat.incoming(&m, &outgoing) {
                            state.edit(|v| v.chat = chat.view.clone());
                        }
                        continue;
                    }
                    // Existing heartbeats carry no client data. Use them as a
                    // cheap local retry tick without delaying control traffic.
                    if matches!(kind, "ping" | "pong") {
                        chat.flush(&outgoing);
                        let level = state.view.lock().unwrap().stats.pressure;
                        if level != media_pressure
                            && router
                                .media
                                .cmd
                                .try_send(media::Command::Pressure(level))
                                .is_ok()
                        {
                            media_pressure = level;
                        }
                    }
                    router.wire(m, &mut ahead)?;
                }
                #[cfg(windows)]
                Next::Request(Request::RefreshInput) => {
                    if service_allowed(state)
                        && router
                            .input
                            .cmd
                            .try_send(input::Command::RefreshService)
                            .is_err()
                    {
                        state.warn("键鼠通道繁忙，请稍后刷新");
                    }
                }
                Next::Request(Request::Save(p, epoch)) => {
                    let changed = p.input() != router.settings.input()
                        || p.multi_device != router.settings.multi_device
                        || p.companion_side != router.settings.companion_side;
                    if changed && armed.is_some() {
                        armed = arm(&router, state, None, token, false, false)?;
                    }
                    if let Some(loan) = &mut lending
                        && changed
                    {
                        loan.revoke();
                    }
                    router.update(*p)?;
                    if let Some(epoch) = epoch {
                        router.files.push(files::Command::Rearm(epoch))?;
                    }
                }
                Next::Request(Request::Act(action, reset)) => match action {
                    Action::Presentation(minutes) => {
                        if router.mode == Mode::Home && lending.is_none() {
                            router.presentation(minutes, std::time::Instant::now(), state)?;
                        } else {
                            state.warn("请先将键鼠切回本机。");
                        }
                    }
                    Action::SelectTarget(Some(target)) if lending.is_none() => {
                        if armed.is_some() {
                            armed = arm(&router, state, None, token, false, false)?;
                        }
                        lending = lend(&router, state, &target, None)?;
                    }
                    Action::SelectTarget(None) => {
                        if let Some(loan) = &mut lending {
                            loan.revoke();
                        }
                    }
                    Action::ArmTarget(None, ..) if armed.is_some() => {
                        // Invalidate both directions before a concurrent
                        // return can request another takeover.
                        if let Some(loan) = &mut lending {
                            loan.revoke();
                        }
                        armed = arm(&router, state, None, token, false, false)?;
                        if lending.is_none() {
                            router.input.push(input::Command::Home)?;
                        }
                    }
                    Action::ArmTarget(Some(target), shortcut, through) if lending.is_none() => {
                        if through
                            && (!shortcut
                                || !armed.as_ref().is_some_and(|a| {
                                    a.may_enable_through(&target, &router.settings)
                                }))
                        {
                            state.warn("额外设备触边不可用，请检查屏幕位置和连接");
                            continue;
                        }
                        token = token.wrapping_add(1);
                        armed = arm(&router, state, Some(target), token, shortcut, through)?;
                    }
                    Action::SelectTarget(_)
                    | Action::AcquireTarget(_)
                    | Action::ArmTarget(..)
                    | Action::WatchTarget(_) => {}
                    Action::Home | Action::Input(_) if lending.is_some() => {
                        if let Some(loan) = &mut lending {
                            loan.revoke();
                        }
                    }
                    Action::Folders(action) => {
                        if router.mode == Mode::Home
                            || !matches!(action, folders::Action::Mount(true))
                        {
                            router.folders.push(folders::Command::Act(action))?
                        }
                    }
                    Action::Chat(action) => {
                        let home = router.mode == Mode::Home
                            && lending.is_none()
                            && router.presentation.is_none()
                            && super::chat::local(&state.view.lock().unwrap());
                        if let Some(text) = chat.act(action, home, &outgoing) {
                            router.clip.push(clip::Command::CopyLocalText(text))?;
                        }
                        state.edit(|v| v.chat = chat.view.clone());
                    }
                    Action::TabletDeck(_)
                    | Action::TabletPreview(_)
                    | Action::TabletPlayback(_) => {} // exclusive to the independent tablet session
                    Action::Media(action) => router.media.push(media::Command::Act(action))?,
                    Action::Handoff(url) => {
                        if router.mode == Mode::Home {
                            router.device.push(device::Command::Handoff(url))?;
                        }
                    }
                    Action::Device(action) => router.device.push(device::Command::Act(action))?,
                    Action::Recent(
                        clip::recent::Action::SendText(_) | clip::recent::Action::SendSelection(_),
                    ) if router.mode != Mode::Home || lending.is_some() => {}
                    Action::Recent(action) => router.clip.push(clip::Command::Recent(action))?,
                    #[cfg(windows)]
                    Action::Recall(id, sequence, reply) => {
                        if router.mode == Mode::Home
                            && router.settings.history_shortcut
                            && router.settings.clipboard
                        {
                            router
                                .clip
                                .push(clip::Command::Recall(id, sequence, reply))?;
                        }
                    }
                    #[cfg(target_os = "macos")]
                    Action::DeclineTouchId(rid) => {
                        if let Some(port) = &router.unlock
                            && port.try_send(unlock::Request::Decline(rid)).is_err()
                        {
                            state.warn("Touch ID 正忙，请稍后重试");
                        }
                    }
                    #[cfg(target_os = "macos")]
                    Action::TouchId(rid) => {
                        if let Some(port) = &router.unlock
                            && router.mode == Mode::Home
                            && port.try_send(unlock::Request::Local(rid)).is_err()
                        {
                            state.warn("Touch ID 正忙，请稍后重试");
                        }
                    }
                    #[cfg(windows)]
                    Action::ManageTouchId(id) => {
                        if router.mode == Mode::Home
                            && !router.settings.driven
                            && let Some(port) = &router.unlock
                            && port.try_send(unlock::Request::Local(id)).is_err()
                        {
                            state.warn("Touch ID 正忙，请稍后重试");
                        }
                    }
                    Action::Home => router.input.push(input::Command::Home)?,
                    Action::Input(action) => router.input.push(input::Command::Local(action))?,
                    Action::PauseFiles(paused) => {
                        router.files.push(files::Command::Pause(paused))?
                    }
                    Action::CancelFiles => {
                        router.files.push(files::Command::Cancel)?;
                        router.folders.push(folders::Command::Cancel)?;
                        if let Some(epoch) = reset {
                            router.files.push(files::Command::Rearm(epoch))?;
                        }
                        router.drag.push(drag::Command::Cancel)?;
                    }
                    Action::Forward(receipt) => {
                        router.files.push(files::Command::Forward(receipt))?
                    }
                    Action::Send(paths) => router.files.push(files::Command::Send(paths))?,
                    Action::CopyFiles(paths) => router.files.push(files::Command::Copy(paths))?,
                    Action::PasteFiles(token) => router.files.push(files::Command::Paste(token))?,
                    Action::PasteTo(token, path) => {
                        router.files.push(files::Command::PasteTo(token, path))?
                    }
                    Action::PasteIntoApp(token, path, receipt) => {
                        if router.settings.file_shortcuts && router.mode == Mode::Home {
                            router
                                .files
                                .push(files::Command::PasteIntoApp(token, path, receipt))?;
                        }
                    }
                    Action::Copy(text) => router.clip.push(clip::Command::CopyText(text))?,
                },
                Next::Input(input::Event::Cross(hit)) => {
                    if let Some(bound) = &armed
                        && bound.token == hit.token
                        && !bound.ended.is_disconnected()
                        && hit.fresh()
                        && lending.is_none()
                    {
                        lending = lend(
                            &router,
                            state,
                            &bound.target,
                            Some(input::Handoff::new(hit)),
                        )?;
                    }
                }
                Next::Input(e) => router.handle_input(e, state)?,
                Next::Folders(view) => state.edit(|v| v.folders = view),
                Next::Media(view) => state.edit(|v| v.media = view),
                Next::Device(view) => state.edit(|v| v.device = view),
                Next::Clipboard(clip::Event::Files(paths)) => {
                    if router.presentation.is_none() {
                        router.files.push(files::Command::AutoCopy(paths))?;
                    }
                }
                Next::Clipboard(clip::Event::Local(sequence)) => {
                    router
                        .files
                        .push(files::Command::ClipboardChanged(sequence))?;
                }
                Next::Clipboard(clip::Event::Recent(view)) => state.edit(|v| v.recent = view),
                Next::Clipboard(clip::Event::FileStatus(text)) => state.edit(|v| {
                    v.file_clipboard = text;
                }),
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
                Next::Files(files::Event::ClipboardFiles(paths, sequence, live)) => {
                    if router.settings.files().auto_paste && live.strong_count() != 0 {
                        router
                            .clip
                            .push(clip::Command::SetFiles(paths, sequence, live))?;
                        state.edit(|v| v.file_clipboard = "正在写入系统文件剪贴板…".into());
                    }
                }
                Next::Files(e) => file_event(state, &mut meters, e, true),
            }
        }
        Ok(())
    })
}

fn file_event(state: &State, meters: &mut [Meter; 2], e: files::Event, primary: bool) {
    state.edit(|v| {
        v.files = match e {
            files::Event::SendState { active, paused } => {
                if v.paused != paused || !active {
                    meters[0] = Meter::default();
                }
                v.sending = active;
                v.paused = paused;
                return;
            }
            files::Event::TransferState { sending, receiving } => {
                for (i, active) in [sending, receiving].into_iter().enumerate() {
                    if !active {
                        v.progress[i] = None;
                        meters[i] = Meter::default();
                    }
                }
                return;
            }
            files::Event::Paste(grant) => {
                v.paste = grant;
                return;
            }
            files::Event::PasteStatus(text) => {
                v.file_clipboard = text;
                return;
            }
            files::Event::Status(text) => text,
            files::Event::Progress {
                name,
                received,
                bytes,
                total,
            } => {
                let i = usize::from(received);
                let progress = meters[i].progress(name, bytes, total);
                let fraction = if total == 0 {
                    1.
                } else {
                    bytes.min(total) as f32 / total as f32
                };
                v.progress[i] = Some((progress, fraction));
                String::new()
            }
            files::Event::Completed {
                name,
                received,
                bytes,
            } => {
                meters[usize::from(received)] = Meter::default();
                v.progress[usize::from(received)] = None;
                v.completed(&name, received, bytes);
                if v.settings.save_history {
                    let _ = state.history_dirty.try_send(());
                }
                return;
            }
            files::Event::Done(path, _, receipt) => {
                if (primary || v.tablet) && v.settings.receive_files {
                    v.saved_file = receipt;
                }
                if primary {
                    v.received_path(path);
                }
                "文件已接收".into()
            }
            files::Event::ClipboardFiles(..) => return,
        }
    });
}

fn companion_files(prefs: &Preferences, tablet: bool) -> files::Settings {
    files::Settings {
        receive: tablet && prefs.receive_files,
        copy: false,
        paste: false,
        auto_copy: false,
        auto_paste: false,
        ..prefs.files()
    }
}

fn publish_tablet_policy(state: &State, policy: &Value) {
    let reason = policy["tabletReason"].as_str().unwrap_or("waiting");
    state.edit(|v| {
        v.tablet_ready = policy["driven"] == true;
        v.tablet_keyboard = policy["keyboard"] == true;
        v.tablet_keyboard_reported = policy["tabletKeyboardReported"] == true;
        v.tablet_reason = reason.to_owned();
    });
}

fn serve_companion(
    session: Session,
    mut prefs: Preferences,
    state: &State,
    outgoing: Sender<Value>,
    incoming: Receiver<Value>,
    requests: Receiver<Request>,
) -> Result<()> {
    // This token must outlive the scope. A disconnect does not allow the
    // original desktop to resume until the secondary helper has exited.
    let mut grant: Option<super::InputGrant> = None;
    let mut _watch: Option<Sender<()>> = None;
    let mut deadline: Option<std::time::Instant> = None;
    let mut returning = false;
    thread::scope(|scope| {
        let tablet = state.view.lock().unwrap().tablet;
        use super::tablet_preview::{self, Status};
        let mut deck = super::tablet_deck::Deck::default();
        let mut preview = tablet_preview::Preview::default();
        let mut decoder: Option<Port<tablet_preview::Packet, tablet_preview::Decoded>> = None;
        let mut chat = super::chat::Room::default();
        let mut player = super::tablet_playback::Player::default();
        let playback_wire = outgoing.clone();
        // Tablet and desktop are mutually exclusive roles for this independent
        // connection. Only locally rebuilt tablet events reach input.
        let mut reverse = tablet_reverse::Reverse::default();
        let replies = session.input_outgoing.clone();
        let mut forward_policy = None;
        let mut waiting_take = false;
        let mut adapter = None;
        let mut clipboard = None;
        let input_wire = if tablet {
            let (tx, rx) = flume::bounded(256);
            let wire = session.input_outgoing;
            adapter = Some(worker(scope, 16, move |incoming, events| {
                tablet_input::run(rx, events, wire, incoming);
                Ok(())
            }));
            if prefs.clipboard {
                let config = prefs.clipboard();
                let out = outgoing.clone();
                clipboard = Some(worker(scope, 16, move |incoming, events| {
                    tablet_clip::run(config, session.local_id, out, incoming, events)
                }));
            } else {
                outgoing.try_send(serde_json::json!({"t":"clip.policy","accept":false,"images":false,"files":false,"queue":false}))?;
            }
            tx
        } else {
            session.input_outgoing
        };
        let mut idle = prefs.input();
        idle.driven = false;
        idle.drive = false;
        let input = worker(scope, 256, move |cmd, e| {
            input::run_with_focus(
                settings::helper(),
                #[cfg(windows)]
                false,
                idle,
                false,
                cmd,
                e,
                input_wire,
            )
        });
        // Only the selected Android session may also receive ordinary files.
        let settings = companion_files(&prefs, tablet);
        let files = worker(scope, 32, move |cmd, e| {
            files::run_with_resume(settings, cmd, e, outgoing, session.resume, session.peer_id)
        });
        let mut meters = [Meter::default(), Meter::default()];
        while !requests.is_disconnected() && !incoming.is_disconnected() {
            if player
                .deadline
                .is_some_and(|at| at <= std::time::Instant::now())
            {
                player.close(&playback_wire, true)?;
                state.edit(|v| v.tablet_playback = player.view.clone());
            }
            if deck
                .deadline
                .is_some_and(|d| d <= std::time::Instant::now())
            {
                let old = deck.view.status;
                deck.tick(&playback_wire);
                if old != deck.view.status {
                    state.edit(|v| v.tablet_deck = deck.view.clone());
                }
            }
            if preview
                .deadline
                .is_some_and(|d| d <= std::time::Instant::now())
            {
                preview.close(&playback_wire, Status::Timeout)?;
                state.edit(|v| v.tablet_preview = preview.view.clone());
            }
            if !preview.view.active() {
                decoder = None;
            }
            let mut selector = flume::Selector::new();
            if let Some(port) = &decoder {
                selector = selector.recv(&port.events, |e| {
                    e.map(Next::Preview).unwrap_or(Next::Failed)
                });
            }
            if let Some(owner) = &preview.owner {
                selector = selector.recv(owner, |_| Next::PreviewGone);
            }
            if let Some(active) = &grant {
                selector = selector.recv(&active.revoked, |_| Next::Restore);
            }
            if let Some(bridge) = &adapter {
                selector = selector.recv(&bridge.events, |m| {
                    m.map(Next::TabletInput).unwrap_or(Next::Failed)
                });
            }
            if let Some(clip) = &clipboard {
                selector = selector.recv(&clip.events, |s| {
                    s.map(Next::Clipboard).unwrap_or(Next::Failed)
                });
            }
            let selector = selector
                .recv(&input.events, |v| {
                    v.map(Next::Input).unwrap_or(Next::Failed)
                })
                .recv(&requests, |v| v.map(Next::Request).unwrap_or(Next::Stop))
                .recv(&incoming, |v| v.map(Next::Wire).unwrap_or(Next::Stop))
                .recv(&files.events, |v| {
                    v.map(Next::Files).unwrap_or(Next::Failed)
                });
            let next = if returning
                || deadline.is_some_and(|d| d <= std::time::Instant::now())
                || grant.as_ref().is_some_and(|g| g.revoked.is_disconnected())
            {
                drop(selector);
                Next::Restore
            } else if let Some(until) = deadline
                .into_iter()
                .chain(player.deadline)
                .chain(deck.deadline)
                .chain(preview.deadline)
                .min()
            {
                let Ok(next) = selector.wait_deadline(until) else {
                    continue;
                };
                next
            } else {
                selector.wait()
            };
            match next {
                Next::Stop => break,
                Next::Failed => anyhow::bail!("额外连接已停止"),
                Next::Request(Request::Act(Action::WatchTarget(tx), _)) => {
                    _watch = Some(tx);
                }
                Next::Request(Request::Act(Action::AcquireTarget(next), _))
                    if grant.is_none() && !next.revoked.is_disconnected() =>
                {
                    // A reverse grant is distinct from both an outbound visit
                    // and an ordinary desktop companion. Fail closed on a mixed
                    // request, including one left over from an older pairing.
                    if next.settings.driven != next.tablet_reverse
                        || next.tablet_reverse
                            && (!tablet
                                || next.settings.drive
                                || !next.settings.enabled
                                || next.handoff.is_some()
                                || next.take_now)
                        || next.take_now && (next.handoff.is_some() || !next.settings.drive)
                    {
                        state.warn("键鼠授权与当前设备不匹配，请重新选择目标");
                        continue;
                    }
                    if deck.view.requested() {
                        deck.close(&playback_wire);
                        state.edit(|v| v.tablet_deck = deck.view.clone());
                    }
                    if preview.view.active() {
                        preview.close(&playback_wire, Status::Off)?;
                        state.edit(|v| v.tablet_preview = preview.view.clone());
                    }
                    if player.deadline.is_some() {
                        player.close(&playback_wire, false)?;
                        state.edit(|v| v.tablet_playback = player.view.clone());
                    }
                    input.push(input::Command::Settings((*next.settings).clone()))?;
                    grant = Some(next);
                    let handoff = grant.as_ref().unwrap().handoff.as_ref();
                    let change = if handoff.is_some() {
                        FocusChange::Visit
                    } else {
                        FocusChange::Acquire
                    };
                    if focus(&input, change, handoff)? {
                        let selected = grant.as_ref().unwrap();
                        waiting_take = selected.take_now;
                        let now = std::time::Instant::now();
                        deadline = if selected.tablet_reverse {
                            reverse.begin(selected.settings.keyboard)?;
                            Some(now + Duration::from_secs(30))
                        } else if waiting_take {
                            Some(now + Duration::from_secs(3))
                        } else {
                            handoff.map(|_| now + Duration::from_secs(1))
                        };
                        state.edit(|v| {
                            v.alternate_input = true;
                            v.tablet_reverse = selected.tablet_reverse;
                            v.warning.clear();
                        });
                    } else {
                        ensure!(
                            focus(&input, FocusChange::Release, None)?,
                            "无法释放额外连接的输入"
                        );
                        grant.take();
                        state.warn("键鼠正在使用，未能切换");
                    }
                }
                Next::Restore => {
                    let handoff = grant.as_ref().and_then(|g| g.handoff.as_ref());
                    let reverse_selected = reverse.selected();
                    reverse.end(&input, &replies)?;
                    ensure!(
                        focus(&input, FocusChange::Release, handoff)?,
                        "无法释放额外连接的输入"
                    );
                    if reverse_selected && let Some(policy) = forward_policy.clone() {
                        input.push(input::Command::Wire(policy))?;
                    }
                    if !returning && deadline.is_some_and(|d| d <= std::time::Instant::now()) {
                        state.warn(if reverse_selected {
                            "平板控制超时，请打开 Android 的遥控页后重新允许"
                        } else if tablet {
                            "平板接管超时，请检查 Android 的无障碍服务和光标设置"
                        } else {
                            "键鼠接管超时，请检查对方是否允许控制"
                        });
                    }
                    waiting_take = false;
                    returning = false;
                    deadline = None;
                    state.edit(|v| {
                        v.mode = Mode::Home;
                        v.alternate_input = false;
                        v.tablet_reverse = false;
                        v.input.clear();
                        v.controls = Default::default();
                    });
                    grant.take();
                }
                Next::Request(Request::Act(Action::Input(input::InputAction::Take), _))
                    if grant.is_some() && !reverse.selected() =>
                {
                    waiting_take = false;
                    input.push(input::Command::Local(input::InputAction::Take))?;
                }
                Next::Request(Request::Act(Action::Home, _)) if grant.is_some() => {
                    if reverse.selected() || grant.as_ref().is_some_and(|g| g.take_now) {
                        returning = true;
                    } else {
                        input.push(input::Command::Home)?;
                    }
                }
                Next::Input(event) => match event {
                    input::Event::Mode(mode) => {
                        if mode == Mode::Driving
                            && grant.is_some()
                            && let Some(clip) = &clipboard
                        {
                            clip.push(clip::Command::Switch)?;
                        }
                        if grant
                            .as_ref()
                            .is_some_and(|g| g.handoff.is_some() || g.take_now)
                        {
                            if mode == Mode::Driving {
                                waiting_take = false;
                                deadline = None;
                            }
                            if mode == Mode::Home && deadline.is_none() {
                                returning = true;
                            }
                        }
                        state.edit(|v| v.mode = mode);
                    }
                    input::Event::Controls(controls) => {
                        if waiting_take && controls.can_take {
                            waiting_take = false;
                            input.push(input::Command::Local(input::InputAction::Take))?;
                        }
                        if reverse.selected()
                            && (controls.emergency || controls.locked || controls.service_ready)
                        {
                            returning = true;
                        }
                        state.edit(|v| v.controls = controls);
                    }
                    input::Event::Status(text) if grant.is_some() => state.edit(|v| v.input = text),
                    _ => {}
                },
                Next::TabletInput(mut m) => {
                    if m["t"] == "local.tablet.input" {
                        returning = reverse.local(&m["m"], &input, &replies)?;
                        if returning && m["m"]["t"] == "kvm.refuse" {
                            state.warn("本机暂时无法接受平板控制，请检查键鼠权限和锁定状态");
                        }
                        if reverse.active() {
                            deadline = None;
                        }
                    } else if m["t"] == "kvm.policy" {
                        publish_tablet_policy(state, &m);
                        m["drive"] = Value::Bool(false);
                        forward_policy = Some(m.clone());
                        if !reverse.selected() {
                            input.push(input::Command::Wire(m))?;
                        }
                    } else if !reverse.selected() {
                        // Only the in-process adapter can produce this position.
                        // Permission loss and display changes return without an offset.
                        if m["t"] == "kvm.home"
                            && let Some(route) = m["route"].as_u64()
                            && let Some(offset) = m["offset"].as_f64()
                        {
                            input.push(input::Command::TabletReturn { route, offset })?;
                        } else {
                            input.push(input::Command::Wire(m))?;
                        }
                    }
                }
                Next::PreviewGone => {
                    preview.close(&playback_wire, Status::Off)?;
                    state.edit(|v| v.tablet_preview = preview.view.clone());
                }
                Next::Preview(d) => {
                    let pressure = state.view.lock().unwrap().stats.pressure;
                    if preview.decoded(d, &playback_wire, pressure)? {
                        state.edit(|v| v.tablet_preview = preview.view.clone());
                    }
                }
                Next::Clipboard(clip::Event::Status(status)) => {
                    state.edit(|v| v.clipboard = status)
                }
                Next::Clipboard(clip::Event::Recent(policy)) => {
                    let changed = {
                        let v = state.view.lock().unwrap();
                        v.recent.peer_accepts != policy.peer_accepts
                            || v.recent.peer_images != policy.peer_images
                    };
                    if changed {
                        state.edit(|v| {
                            v.recent.peer_accepts = policy.peer_accepts;
                            v.recent.peer_images = policy.peer_images;
                        });
                    }
                }
                Next::Clipboard(_) => {}
                Next::Request(Request::Save(next, reset)) if tablet => {
                    if let Some(clip) = &clipboard
                        && prefs.clipboard() != next.clipboard()
                    {
                        clip.push(clip::Command::Settings(next.clipboard()))?;
                    }
                    let updated = companion_files(&next, true);
                    if updated != companion_files(&prefs, true) {
                        files.push(files::Command::Settings(updated))?;
                    }
                    if let Some(epoch) = reset {
                        files.push(files::Command::Rearm(epoch))?;
                    }
                    prefs = *next;
                    state.edit(|v| {
                        if !prefs.receive_files {
                            v.saved_file = None;
                        }
                        v.settings = std::sync::Arc::new(prefs.clone());
                    });
                }
                Next::Wire(m) => {
                    let t = m["t"].as_str().unwrap_or_default();
                    if t.starts_with("files.") || t.starts_with("file.") {
                        files.push(files::Command::Wire(m))?;
                    } else if matches!(t, "ping" | "pong")
                        || (!tablet && (t.starts_with("kvm.") || t.starts_with("k.")))
                    {
                        if tablet {
                            chat.flush(&playback_wire);
                            preview.flush(&playback_wire)?;
                        }
                        input.push(input::Command::Wire(m))?;
                    } else if tablet && t.starts_with("td.chat.") {
                        if chat.tablet(&m, &playback_wire) {
                            state.edit(|v| v.chat = chat.view.clone());
                        }
                    } else if tablet && matches!(t, "deck.hello" | "deck.run") {
                        let old = deck.view.status;
                        deck.incoming(&m, &playback_wire);
                        if old != deck.view.status {
                            state.edit(|v| v.tablet_deck = deck.view.clone());
                        }
                    } else if tablet && t.starts_with("td.preview.") {
                        if let Some(port) = &decoder
                            && preview.incoming(m, &port.cmd, &playback_wire)?
                        {
                            state.edit(|v| v.tablet_preview = preview.view.clone());
                        }
                    } else if tablet && t == "phone.playback.state" {
                        if player.incoming(&m) {
                            state.edit(|v| v.tablet_playback = player.view.clone());
                        }
                    } else if tablet && t.starts_with("remote.") {
                        returning = reverse.remote(&m, &input, &replies)?;
                    } else if matches!(t, "phone.info" | "phone.input" | "kvm.link" | "pair.sync")
                        && let Some(bridge) = &adapter
                    {
                        bridge.push(m)?;
                    } else if (t == "clip" || t.starts_with("clip."))
                        && let Some(clip) = &clipboard
                        && let Some(command) = tablet_clip::command(m)
                    {
                        clip.push(command)?;
                    }
                }
                Next::Files(files::Event::Completed {
                    name,
                    bytes,
                    received: false,
                }) => state.edit(|v| {
                    v.files = format!("已发送 {} · {}", name, crate::transfer_size(bytes));
                    v.progress[0] = None;
                    meters[0] = Meter::default();
                }),
                Next::Files(e) => file_event(state, &mut meters, e, false),
                Next::Request(Request::Act(Action::Forward(receipt), _)) if prefs.send_files => {
                    files.push(files::Command::Forward(receipt))?
                }
                Next::Request(Request::Act(Action::Send(paths), _))
                    if prefs.send_files && !paths.is_empty() && paths.len() <= 10000 =>
                {
                    files.push(files::Command::Send(paths))?
                }
                Next::Request(Request::Act(Action::Chat(action), _)) if tablet => {
                    // Tablet rooms have no clipboard worker, even on explicit copy.
                    let home =
                        grant.is_none() && state.view.lock().unwrap().mode == super::Mode::Home;
                    let _ = chat.act(action, home, &playback_wire);
                    state.edit(|v| v.chat = chat.view.clone());
                }
                Next::Request(Request::Act(Action::TabletDeck(action), _)) if tablet => {
                    if grant.is_none() || action.is_stop() {
                        deck.act(action, &playback_wire);
                        state.edit(|v| v.tablet_deck = deck.view.clone());
                    }
                }
                Next::Request(Request::Act(Action::TabletPreview(action), _)) if tablet => {
                    if grant.is_none() || action.stop() {
                        preview.act(action, &playback_wire)?;
                        if preview.view.active() {
                            decoder.get_or_insert_with(|| {
                                worker(scope, 1, |rx, tx| {
                                    tablet_preview::decode(rx, tx);
                                    Ok(())
                                })
                            });
                        }
                        state.edit(|v| v.tablet_preview = preview.view.clone());
                    }
                }
                Next::Request(Request::Act(Action::TabletPlayback(action), _)) if tablet => {
                    if grant.is_none() || action.is_stop() {
                        player.act(action, &playback_wire)?;
                        state.edit(|v| v.tablet_playback = player.view.clone());
                    }
                }
                Next::Request(Request::Act(Action::PauseFiles(p), _)) => {
                    files.push(files::Command::Pause(p))?
                }
                Next::Request(Request::Act(Action::CancelFiles, reset)) => {
                    files.push(files::Command::Cancel)?;
                    if let Some(epoch) = reset {
                        files.push(files::Command::Rearm(epoch))?;
                    }
                }
                _ => state.warn("额外连接仅支持发送文件和切换键鼠目标"),
            }
        }
        Ok(())
    })
}

#[test]
fn fast_crossing_requires_the_same_live_shortcut_grant() {
    use twindesk_core::crossing::Side;
    let (a, _first) = flume::bounded(1);
    let (b, _second) = flume::bounded(1);
    let (watch, ended) = flume::bounded(0);
    let target = |commands: &Sender<_>, session| super::InputTarget {
        slot: std::sync::Arc::new(()),
        tablet_control: None,
        commands: commands.downgrade(),
        session,
        side: Side::Right,
    };
    let mut prefs = Preferences {
        side: Side::Left,
        crossing_modifier: 0,
        ..Preferences::default()
    };
    let mut bound = Armed {
        target: target(&a, 1),
        token: 7,
        shortcut: false,
        ended,
    };
    assert!(!bound.may_enable_through(&target(&a, 1), &prefs));
    bound.shortcut = true;
    assert!(bound.may_enable_through(&target(&a, 1), &prefs));
    assert!(!bound.may_enable_through(&target(&b, 1), &prefs));
    assert!(!bound.may_enable_through(&target(&a, 2), &prefs));
    prefs.side = Side::Right;
    assert!(bound.may_enable_through(&target(&a, 1), &prefs));
    prefs.side = Side::Top;
    assert!(bound.may_enable_through(&target(&a, 1), &prefs));
    prefs.companion_side = Side::Bottom;
    assert!(!bound.may_enable_through(&target(&a, 1), &prefs));
    prefs.companion_side = Side::Right;
    prefs.side = Side::Left;
    prefs.crossing_modifier = 1;
    assert!(!bound.may_enable_through(&target(&a, 1), &prefs));
    prefs.crossing_modifier = 0;
    drop(watch);
    assert!(!bound.may_enable_through(&target(&a, 1), &prefs));
}
