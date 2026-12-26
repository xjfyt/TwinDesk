//! File-only mobile listener. One local invitation owns one listener, one
//! target and one command queue. No desktop workers or cross-session retries.
use super::{Mode, Preferences, Progress, State, discovery, history::Meter, link, settings};
use anyhow::{Context, Result, bail, ensure};
use flume::{Receiver, Sender};
use serde_json::{Value, json};
use std::{
    net::SocketAddrV4,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use twindesk_files as files;

mod backup;
mod browser;
pub use backup::{Album, BackupAction, BackupView};
mod gallery;
pub use browser::{BrowseAction, BrowserView, Entry};
pub use gallery::{GalleryAction, GalleryView, Photo};

pub const PAGE: usize = 8;
pub type Selection = [bool; PAGE];
const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Permission {
    #[default]
    Unknown,
    Ask,
    Denied,
    Partial,
    Granted,
}

// hub.policy replaces every capability at once. Both browsing features
// are opt-in and mutually exclusive, including while requesting permission.
enum Scope {
    Disabled,
    Gallery,
    Files,
}

fn policy(scope: Scope) -> Value {
    json!({"t":"hub.policy", "files":matches!(scope, Scope::Files),
           "media":matches!(scope, Scope::Gallery), "calls":false,
           "messages":false, "backup":false, "bt":false})
}

fn selected<T>(page: &[T], selection: Selection) -> Option<Vec<&T>> {
    let picked: Option<Vec<_>> = selection
        .into_iter()
        .enumerate()
        .filter(|(_, on)| *on)
        .map(|(i, _)| page.get(i))
        .collect();
    picked.filter(|items| !items.is_empty())
}

#[derive(Clone, Default)]
pub struct View {
    pub session: u64,
    pub stats: link::Stats,
    pub active: bool,
    pub can_resend: bool,
    /// Public address information for the currently invited phone only.
    pub pairing_address: Option<(String, String, u16)>,
    pub target: String,
    pub paired: Option<link::Paired>,
    pub peer: Option<String>,
    pub code: Option<(String, String)>,
    pub status: String,
    pub files: String,
    pub saved_file: Option<files::SavedFile>,
    pub sending: bool,
    pub paused: bool,
    pub receiving: bool,
    pub progress: [Option<Progress>; 2],
    pub gallery: GalleryView,
    pub backup: BackupView,
    pub browser: BrowserView,
}

pub enum Action {
    Invite(String, SocketAddrV4),
    Resend,
    Confirm(String),
    Close,
    Forget,
    Send(Vec<PathBuf>),
    Forward(files::SavedFile),
    Pause(bool),
    CancelFiles,
    Gallery(u64, GalleryAction),
    Backup(u64, BackupAction),
    Browse(u64, BrowseAction),
}

struct Worker {
    target: String,
    commands: Sender<Action>,
    thread: thread::JoinHandle<()>,
}

pub(super) struct Manager {
    dir: PathBuf,
    worker: Option<Worker>,
}

fn pairing(dir: &Path, forget: bool) -> Result<Option<link::Paired>> {
    if !dir.try_exists()? {
        return Ok(None);
    }
    let (dir, _lock) = settings::lock_profile(dir.to_owned())?;
    if forget {
        backup::forget(&dir)?;
    }
    link::phone_pair(&dir, forget)
}

fn file_settings(prefs: &Preferences) -> files::Settings {
    files::Settings {
        copy: false,
        paste: false,
        auto_copy: false,
        auto_paste: false,
        ..prefs.files()
    }
}

impl Manager {
    pub(super) fn new(dir: PathBuf, state: &State) -> Self {
        match pairing(&dir, false) {
            Ok(Some(peer)) => state.edit(|v| v.phone.paired = Some(peer)),
            Ok(None) => {}
            Err(_) => state.edit(|v| v.phone.status = "无法读取手机配对".into()),
        }
        Self { dir, worker: None }
    }

    pub(super) fn primary_paired(&mut self, id: &str) {
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.target == id)
        {
            self.close();
        }
    }

    pub(super) fn close(&mut self) {
        if let Some(worker) = self.worker.take() {
            drop(worker.commands);
            let _ = worker.thread.join();
        }
    }

    pub(super) fn handle(
        &mut self,
        epoch: u64,
        action: Action,
        state: &State,
        discovery: &Sender<discovery::Request>,
    ) {
        let mut view = state.view.lock().unwrap();
        if view.phone.session != epoch {
            return;
        }
        if matches!(action, Action::Close) {
            drop(view);
            self.close();
            return;
        }
        if view.mode != Mode::Home
            || view.alternate_input
            || view.professional.busy
            || view.port == 0
            || view.code.is_some()
        {
            return;
        }
        if view.phone.active {
            match &action {
                Action::Resend
                    if view.phone.can_resend
                        && view.phone.peer.is_none()
                        && view.phone.code.is_none() =>
                {
                    // Claim this retry before queuing it, even for a double click.
                    if let Some(worker) = &self.worker
                        && worker.commands.try_send(Action::Resend).is_ok()
                    {
                        view.phone.can_resend = false;
                        drop(view);
                        let _ = state.changed.try_send(());
                    }
                    return;
                }
                Action::Confirm(code) if view.phone.code.as_ref().is_some_and(|p| p.1 == *code) => {
                }
                Action::Forward(_) if view.phone.peer.is_some() && view.settings.send_files => {}
                Action::Send(items)
                    if view.phone.peer.is_some()
                        && view.settings.send_files
                        && !items.is_empty()
                        && items.len() <= 64 => {}
                Action::Pause(_) | Action::CancelFiles if view.phone.peer.is_some() => {}
                Action::Backup(
                    _,
                    BackupAction::Start(_) | BackupAction::Watch(_) | BackupAction::Continue,
                )
                | Action::Gallery(_, GalleryAction::Import(_))
                | Action::Browse(_, BrowseAction::Import(_))
                    if view.phone.receiving =>
                {
                    return;
                }
                Action::Backup(_, _) | Action::Gallery(_, _) | Action::Browse(_, _)
                    if view.phone.peer.is_some() && view.settings.receive_files => {}
                _ => return,
            }
            drop(view);
            let cancel = matches!(
                action,
                Action::CancelFiles
                    | Action::Backup(_, BackupAction::Stop)
                    | Action::Gallery(_, GalleryAction::Close)
                    | Action::Browse(_, BrowseAction::Close)
            );
            if let Some(worker) = &self.worker
                && worker.commands.try_send(action).is_err()
            {
                if cancel {
                    self.close();
                }
                state.warn("会话繁忙或已结束");
            }
            return;
        }
        if matches!(action, Action::Forget) && view.phone.paired.is_some() {
            drop(view);
            self.close();
            match pairing(&self.dir, true) {
                Ok(None) => state.edit(|v| {
                    v.phone = View {
                        session: epoch + 1,
                        status: "已忘记配对设备".into(),
                        ..View::default()
                    }
                }),
                _ => state.edit(|v| v.phone.status = "无法移除手机配对".into()),
            }
            return;
        }
        let Action::Invite(id, addr) = action else {
            return;
        };
        let Some(device) = view
            .nearby
            .iter()
            .find(|d| d.id == id && d.platform.mobile() && d.addresses.contains(&addr))
        else {
            return;
        };
        if !view.may_add_phone(&id)
            || !view.settings.multi_device
            || view.paired.as_ref().is_some_and(|p| p.id == id)
            || view.phone.paired.as_ref().is_some_and(|p| p.id != id)
            || (!view.settings.send_files && !view.settings.receive_files)
            || device.invitation_sent
        {
            return;
        }
        let label = device.name.clone();
        let name = format!(
            "{} · Mobile",
            view.name.chars().take(54).collect::<String>()
        );
        let settings = file_settings(&view.settings);
        drop(view);
        self.close();
        let (commands, rx) = flume::bounded(8);
        let target = id.clone();
        let invite = Invitation {
            dir: self.dir.clone(),
            id,
            addr,
            name,
            settings,
            discovery: discovery.clone(),
        };
        // Claim the slot under the same lock as start_tablet. The UI can
        // start a tablet while we join the previous phone worker above.
        let mut claimed = false;
        state.edit(|v| {
            if !v.may_add_phone(&target) || !v.settings.multi_device {
                return;
            }
            claimed = true;
            v.phone = View {
                session: epoch + 1,
                target: label,
                paired: v.phone.paired.take(),
                active: true,
                status: "等待手机连接".into(),
                ..View::default()
            }
        });
        if !claimed {
            return;
        }
        let state = state.clone();
        let thread = thread::spawn(move || {
            // Pair confirmation may have been saved just as the UI closed.
            // Re-read only this profile after the listener has relinquished it.
            let dir = invite.dir.clone();
            let result = invite.run(&state, rx);
            let saved = pairing(&dir, false);
            state.edit(|v| {
                v.phone = View {
                    session: epoch + 2,
                    paired: saved.unwrap_or_else(|_| v.phone.paired.take()),
                    status: result.unwrap_or_else(|_| "手机文件连接已中断".into()),
                    ..View::default()
                }
            });
        });
        self.worker = Some(Worker {
            target,
            commands,
            thread,
        });
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        self.close();
    }
}

struct Invitation {
    dir: PathBuf,
    id: String,
    addr: SocketAddrV4,
    name: String,
    settings: files::Settings,
    discovery: Sender<discovery::Request>,
}

impl Invitation {
    fn send(&self, endpoint: &discovery::Endpoint, commands: &Receiver<Action>) -> bool {
        let (report, sent) = flume::bounded(1);
        // Discovery rechecks that this exact target and route remain fresh.
        // Closing the invitation also cancels a still queued UDP send.
        let request =
            discovery::Request::InvitePhone(self.id.clone(), self.addr, endpoint.clone(), report);
        self.discovery.try_send(request).is_ok()
            && flume::Selector::new()
                .recv(&sent, |r| r.unwrap_or(false))
                .recv(commands, |_| false)
                .wait_timeout(Duration::from_secs(2))
                .unwrap_or(false)
    }

    fn run(self, state: &State, commands: Receiver<Action>) -> Result<String> {
        let (dir, _lock) = settings::lock_profile(self.dir.clone())?;
        let paired = link::phone_pair(&dir, false)?;
        ensure!(paired.is_none_or(|p| p.id == self.id));
        let target = link::PhoneTarget {
            id: self.id.clone(),
            ip: *self.addr.ip(),
        };
        let config = link::Config {
            dir,
            name: self.name.clone(),
            port: 0,
            auto_reconnect: false,
            direct_only: false,
        };
        thread::scope(|scope| {
            let (control, requests) = flume::bounded(4);
            let (events, rx) = flume::bounded(16);
            scope.spawn(move || link::run_phone(config, requests, events, target));
            let mut deadline = Instant::now() + Duration::from_secs(60);
            // The Android discovery list ages out a single invite in ten seconds.
            // Reuse the same dedicated listener without extending its lifetime.
            let mut endpoint = None;
            let mut resend_at: Option<Instant> = None;
            let cooldown = Duration::from_secs(3);
            enum Next {
                Ui(Action),
                // Only the short invitation handshake uses this selector.
                // Full network snapshots need not inflate every UI event.
                Link(Box<link::Event>),
                Stop,
            }
            while !commands.is_disconnected() {
                let next = flume::Selector::new()
                    .recv(&commands, |r| r.map(Next::Ui).unwrap_or(Next::Stop))
                    .recv(&rx, |r| {
                        r.map(Box::new).map(Next::Link).unwrap_or(Next::Stop)
                    })
                    .wait_deadline(resend_at.unwrap_or(deadline).min(deadline));
                if commands.is_disconnected() {
                    break;
                }
                match next {
                    Err(_) if resend_at.is_some() && Instant::now() < deadline => {
                        resend_at = None;
                        state.edit(|v| v.phone.can_resend = true);
                    }
                    Err(_) => return Ok("手机邀请已超时".into()),
                    Ok(Next::Stop) => bail!("手机文件服务不可用"),
                    Ok(Next::Ui(Action::Resend)) => {
                        if let Some(endpoint) = &endpoint
                            && resend_at.is_none()
                            && Instant::now() < deadline
                        {
                            let sent = self.send(endpoint, &commands);
                            resend_at = Some(Instant::now() + cooldown);
                            state.edit(|v| {
                                v.phone.status = if sent {
                                    "已重新发送邀请，等待对方连接"
                                } else {
                                    "未能重发，请确认设备仍在同一局域网"
                                }
                                .into();
                            });
                        }
                    }
                    Ok(Next::Ui(Action::Confirm(code))) => {
                        control
                            .try_send(link::Command::Confirm(code))
                            .map_err(|_| anyhow::anyhow!("配对已结束"))?;
                        state.edit(|v| {
                            v.phone.code = None;
                            v.phone.status = "等待对方确认…".into();
                        });
                    }
                    Ok(Next::Ui(_)) => {}
                    Ok(Next::Link(event)) => match *event {
                        link::Event::Ready { id, fp, port } => {
                            let listener = discovery::Endpoint {
                                id,
                                fp,
                                port,
                                name: self.name.clone(),
                            };
                            let invited = self.send(&listener, &commands);
                            if commands.is_disconnected() {
                                break;
                            }
                            if !invited {
                                return Ok("未能发出邀请，请刷新后重试".into());
                            }
                            state.edit(|v| {
                                v.phone.pairing_address = Some((
                                    listener.id.clone(),
                                    listener.name.clone(),
                                    listener.port,
                                ));
                            });
                            endpoint = Some(listener);
                            resend_at = Some(Instant::now() + cooldown);
                        }
                        link::Event::Paired(p) => state.edit(|v| v.phone.paired = p),
                        link::Event::Status(text) => state.edit(|v| v.phone.status = text),
                        link::Event::Code { name, code } => {
                            deadline = Instant::now() + Duration::from_secs(65);
                            endpoint = None;
                            resend_at = None;
                            state.edit(|v| {
                                v.phone.can_resend = false;
                                v.phone.pairing_address = None;
                                v.phone.code = Some((name, code));
                            });
                        }
                        link::Event::Disconnected(reason) => return Ok(reason),
                        link::Event::Connected {
                            name,
                            id,
                            lan,
                            outgoing,
                            incoming,
                            ..
                        } => {
                            ensure!(id == self.id && lan);
                            state.edit(|v| {
                                v.phone.can_resend = false;
                                v.phone.code = None;
                                v.phone.pairing_address = None;
                                v.phone.peer = Some(name);
                                v.phone.status = "已连接".into();
                            });
                            serve(
                                self.settings,
                                state,
                                commands,
                                &rx,
                                incoming,
                                outgoing,
                                &self.dir,
                            )?;
                            break;
                        }
                        _ => {}
                    },
                }
            }
            Ok("已断开连接".into())
        })
    }
}

fn serve(
    settings: files::Settings,
    state: &State,
    commands: Receiver<Action>,
    link_events: &Receiver<link::Event>,
    incoming: Receiver<Value>,
    outgoing: Sender<Value>,
    dir: &Path,
) -> Result<()> {
    outgoing.try_send(
        json!({"t":"clip.policy","accept":false,"images":false,"files":false,"queue":false}),
    )?;
    outgoing.try_send(json!({"t":"drag.policy","accept":false}))?;
    enum Next {
        Wire(Value),
        Link(link::Event),
        File(files::Event),
        Ui(Action),
        Stop,
    }
    thread::scope(|scope| {
        let (tx, work) = flume::bounded(32);
        let (events, rx) = flume::bounded(64);
        let receive = settings.receive;
        let destination = settings.directory.clone();
        let mut backup = backup::Backup::default();
        let file_out = outgoing.clone();
        scope.spawn(move || files::run(settings, work, events, file_out));
        // Both features use hub.policy. Never turn on two scopes or
        // process a command that races the opening of the other one.
        let mut gallery = gallery::Gallery::default();
        let mut browser = browser::Browser::default();
        let mut meters = [Meter::default(), Meter::default()];
        while !commands.is_disconnected() && !incoming.is_disconnected() {
            let selector = flume::Selector::new()
                .recv(&commands, |r| r.map(Next::Ui).unwrap_or(Next::Stop))
                .recv(link_events, |r| r.map(Next::Link).unwrap_or(Next::Stop))
                .recv(&incoming, |r| r.map(Next::Wire).unwrap_or(Next::Stop))
                .recv(&rx, |r| r.map(Next::File).unwrap_or(Next::Stop));
            let next =
                if let Some(until) = gallery.deadline().or(browser.deadline).or(backup.deadline) {
                    if Instant::now() >= until {
                        if backup.view.active {
                            let can_poll = {
                                let v = state.view.lock().unwrap();
                                gallery.can_backup()
                                    && v.settings.receive_files
                                    && !v.phone.receiving
                                    && !v.phone.sending
                                    && v.mode == Mode::Home
                                    && !v.alternate_input
                                    && !v.professional.busy
                                    && v.code.is_none()
                            };
                            backup.on_deadline(&outgoing, &tx, can_poll)?;
                            backup.publish(state);
                        } else if browser.view.open {
                            browser.timeout();
                            browser.publish(state);
                        } else {
                            gallery.timeout();
                            gallery.publish(state);
                        }
                        continue;
                    }
                    let Ok(next) = selector.wait_deadline(until) else {
                        continue;
                    };
                    next
                } else {
                    selector.wait()
                };
            if commands.is_disconnected() || incoming.is_disconnected() {
                break;
            }
            let cmd = match next {
                Next::Stop => break,
                // The authenticated phone connection has its own sampler. Until
                // this queue is drained, the link skips newer observations.
                Next::Link(link::Event::Stats(stats)) => {
                    state.edit(|v| v.phone.stats = stats);
                    continue;
                }
                Next::Link(link::Event::Disconnected(_)) => break,
                Next::Link(_) => continue,
                Next::Ui(Action::Forward(receipt)) => files::Command::Forward(receipt),
                Next::Ui(Action::Send(items)) => files::Command::Send(items),
                Next::Ui(Action::Pause(on)) => files::Command::Pause(on),
                Next::Ui(Action::CancelFiles) => {
                    if backup.view.open {
                        backup.stop(&outgoing, &tx)?;
                        backup.publish(state);
                    }
                    files::Command::Cancel
                }
                Next::Ui(Action::Backup(revision, action)) if receive && gallery.can_backup() => {
                    if matches!(action, BackupAction::Stop) {
                        backup.stop(&outgoing, &tx)?;
                    } else {
                        let binding = state
                            .view
                            .lock()
                            .unwrap()
                            .phone
                            .paired
                            .as_ref()
                            .map(|p| p.binding);
                        if let Some(binding) = binding {
                            backup.act(revision, action, &outgoing, dir, &destination, binding);
                        }
                    }
                    backup.publish(state);
                    continue;
                }
                Next::Ui(Action::Gallery(revision, action)) if receive && !browser.view.open => {
                    if backup.view.open {
                        if !matches!(action, GalleryAction::Close) {
                            continue;
                        }
                        backup.stop(&outgoing, &tx)?;
                        backup.publish(state);
                    }
                    gallery.act(revision, action, &outgoing)?;
                    gallery.publish(state);
                    continue;
                }
                Next::Ui(Action::Browse(revision, action)) if receive && !gallery.open() => {
                    browser.act(revision, action, &outgoing)?;
                    browser.publish(state);
                    continue;
                }
                Next::Ui(_) => continue,
                Next::Wire(mut m)
                    if m["t"]
                        .as_str()
                        .is_some_and(|t| t.starts_with("file.") || t.starts_with("files.")) =>
                {
                    let active = (backup.view.active, backup.view.failed);
                    let forward = backup.file(&mut m, &outgoing);
                    if (backup.view.active, backup.view.failed) != active {
                        backup.publish(state);
                    }
                    if !forward {
                        continue;
                    }
                    files::Command::Wire(m)
                }
                Next::Wire(m) => {
                    if receive && backup.wire(&m, &outgoing) {
                        backup.publish(state);
                    } else if receive && browser.wire(&m, &outgoing) {
                        browser.publish(state);
                    } else if receive && gallery.wire(&m, &outgoing) {
                        if backup.view.open && !gallery.can_backup() {
                            backup.stop(&outgoing, &tx)?;
                            backup.publish(state);
                        }
                        gallery.publish(state);
                    }
                    continue;
                }
                Next::File(event) => {
                    if let files::Event::Done(path, Some(batch), _) = &event
                        && backup.done(batch, path, dir, &outgoing)
                    {
                        backup.publish(state);
                    }
                    state.edit(|v| v.phone.event(event, &mut meters));
                    continue;
                }
            };
            tx.send_timeout(cmd, Duration::from_millis(350))
                .ok()
                .context("文件队列不可用")?;
        }
        Ok(())
    })
}

impl View {
    fn event(&mut self, event: files::Event, meters: &mut [Meter; 2]) {
        match event {
            files::Event::SendState { active, paused } => {
                self.sending = active;
                self.paused = paused;
            }
            files::Event::TransferState { sending, receiving } => {
                self.receiving = receiving;
                for (i, active) in [sending, receiving].into_iter().enumerate() {
                    if !active {
                        self.progress[i] = None;
                        meters[i] = Meter::default();
                    }
                }
            }
            files::Event::Progress {
                name,
                received,
                bytes,
                total,
            } => {
                let i = usize::from(received);
                self.progress[i] = Some(meters[i].progress(name, bytes, total));
                self.files.clear();
            }
            files::Event::Status(text) | files::Event::PasteStatus(text) => self.files = text,
            files::Event::Done(path, _, receipt) => {
                self.saved_file = receipt;
                self.files = format!("已接收：{}", path.display());
            }
            files::Event::Completed { received, .. } => {
                let i = usize::from(received);
                self.progress[i] = None;
                meters[i] = Meter::default();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn state() -> State {
        State {
            view: Arc::new(Mutex::new(crate::View {
                port: 47800,
                peer: Some("Computer".into()),
                session: 42,
                ..Default::default()
            })),
            changed: flume::bounded(1).0,
            history_dirty: flume::bounded(1).0,
        }
    }

    #[test]
    fn phone_invitation_is_separate_and_expired_actions_cannot_reopen_it() {
        let root = tempfile::tempdir().unwrap();
        let state = state();
        let id = "ab".repeat(16);
        let addr = "192.168.1.2:47800".parse().unwrap();
        state.edit(|v| {
            v.nearby.push(discovery::Nearby {
                id: id.clone(),
                name: "Phone".into(),
                platform: discovery::Platform::Android,
                invited: false,
                invitation_sent: false,
                addresses: [addr].into(),
            });
        });
        let mut manager = Manager::new(root.path().join("phone-peer"), &state);
        let (tx, rx) = flume::bounded(1);
        let invite = || Action::Invite(id.clone(), addr);
        manager.handle(0, invite(), &state, &tx);
        let discovery::Request::InvitePhone(to, address, endpoint, report) =
            rx.recv_timeout(Duration::from_secs(3)).unwrap()
        else {
            panic!("wrong listener")
        };
        assert_eq!(to, id);
        assert_eq!(address, addr);
        assert_ne!(endpoint.port, 0);
        assert!(endpoint.name.ends_with(" · Mobile"));
        report.try_send(true).unwrap();
        state.edit(|v| v.phone.stats.rtt_ms = Some(23));
        manager.handle(1, Action::Close, &state, &tx);
        manager.handle(0, invite(), &state, &tx);
        let v = state.view.lock().unwrap();
        assert!(!v.phone.active && v.phone.session == 2 && rx.is_empty());
        assert_eq!(v.phone.stats, link::Stats::default());
        assert_eq!(v.peer.as_deref(), Some("Computer"));
        assert_eq!(v.session, 42);
        assert!(!root.path().join("session-v1").exists());
        drop(v);
        manager.handle(2, invite(), &state, &tx);
        let discovery::Request::InvitePhone(_, _, _, report) =
            rx.recv_timeout(Duration::from_secs(3)).unwrap()
        else {
            panic!("missing retry")
        };
        report.try_send(false).unwrap();
        let worker = manager.worker.take().unwrap();
        worker.thread.join().unwrap();
        let v = state.view.lock().unwrap();
        assert!(!v.phone.active && v.phone.session == 4);
        assert!(v.phone.status.contains("刷新"));
    }

    #[test]
    fn tablet_resend_keeps_the_mobile_listener_and_wired_main_session() {
        let root = tempfile::tempdir().unwrap();
        let state = state();
        let id = "ef".repeat(16);
        let addr = "192.168.1.4:47800".parse().unwrap();
        state.edit(|v| {
            Arc::make_mut(&mut v.settings).direct_only = true;
            v.nearby.push(discovery::Nearby {
                id: id.clone(),
                name: "Tablet".into(),
                platform: discovery::Platform::Android,
                invited: false,
                invitation_sent: false,
                addresses: [addr].into(),
            });
        });
        let mut manager = Manager::new(root.path().join("phone-peer"), &state);
        let (tx, rx) = flume::bounded(4);
        let next = || {
            let discovery::Request::InvitePhone(to, address, endpoint, report) =
                rx.recv_timeout(Duration::from_secs(3)).unwrap()
            else {
                panic!("expected an independent mobile invitation")
            };
            assert_eq!(to, id);
            assert_eq!(address, addr);
            (endpoint, report)
        };
        manager.handle(0, Action::Invite(id.clone(), addr), &state, &tx);
        let (first, report) = next();
        manager.handle(1, Action::Resend, &state, &tx);
        assert!(rx.is_empty());
        report.try_send(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(6);
        while !state.view.lock().unwrap().phone.can_resend {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        manager.handle(0, Action::Resend, &state, &tx);
        assert!(rx.is_empty());
        manager.handle(1, Action::Resend, &state, &tx);
        manager.handle(1, Action::Resend, &state, &tx);
        let (retry, pending) = next();
        assert_eq!(first.port, retry.port);
        assert_eq!(first.fp, retry.fp);
        assert_eq!(first.id, retry.id);
        manager.handle(1, Action::Close, &state, &tx);
        assert!(pending.is_disconnected() && rx.is_empty());
        let v = state.view.lock().unwrap();
        assert!(!v.phone.active && !v.phone.can_resend);
        assert!(v.settings.direct_only);
        assert_eq!(v.session, 42);
        assert_eq!(v.peer.as_deref(), Some("Computer"));
    }

    #[test]
    fn phone_samples_are_independent_of_the_primary_session() {
        let root = tempfile::tempdir().unwrap();
        let state = state();
        state.edit(|v| {
            v.stats.rtt_ms = Some(3);
            v.phone.active = true;
            v.phone.peer = Some("phone".into());
        });
        let (_commands, cmd) = flume::bounded(1);
        let (_wire, incoming) = flume::bounded(1);
        let (outgoing, rx) = flume::bounded(8);
        let (events, samples) = flume::bounded(3);
        for rtt in [72, 29] {
            events
                .try_send(link::Event::Stats(link::Stats {
                    rtt_ms: Some(rtt),
                    ..Default::default()
                }))
                .unwrap();
        }
        events
            .try_send(link::Event::Disconnected("done".into()))
            .unwrap();
        drop(events);
        let settings = file_settings(&Preferences {
            directory: root.path().to_owned(),
            ..Default::default()
        });
        serve(
            settings,
            &state,
            cmd,
            &samples,
            incoming,
            outgoing,
            root.path(),
        )
        .unwrap();
        assert!(samples.is_empty());
        assert!(rx.drain().all(|msg| msg["accept"] == false));
        let mut v = state.view.lock().unwrap();
        assert_eq!(v.stats.rtt_ms, Some(3));
        assert_eq!(v.phone.stats.rtt_ms, Some(29));
        v.reset_session();
        assert_eq!(v.stats, link::Stats::default());
        assert_eq!(v.phone.stats.rtt_ms, Some(29));
    }

    #[test]
    fn phone_can_exchange_files_without_clipboard_or_input() {
        let root = tempfile::tempdir().unwrap();
        let prefs = Preferences {
            directory: root.path().to_owned(),
            ..Default::default()
        };
        let settings = file_settings(&prefs);
        assert!(!settings.auto_paste && !settings.auto_copy && !settings.paste && !settings.copy);
        let state = state();
        let (commands, cmd) = flume::bounded(4);
        let (wire, incoming) = flume::bounded(16);
        let (outgoing, rx) = flume::bounded(16);
        let (_report, samples) = flume::bounded(1);
        thread::scope(|scope| {
            scope.spawn(|| {
                serve(
                    settings,
                    &state,
                    cmd,
                    &samples,
                    incoming,
                    outgoing,
                    root.path(),
                )
                .unwrap()
            });
            let next = || rx.recv_timeout(Duration::from_secs(3)).unwrap();
            assert_eq!(next()["accept"], false);
            assert_eq!(next()["accept"], false);
            wire.send(json!({"t":"kvm.take"})).unwrap();
            wire.send(json!({"t":"clip","text":"ignored"})).unwrap();
            wire.send(json!({"t":"file.offer","id":"test","name":"a.txt","size":3,
                "drop":"send","rel":"a.txt","batch":"in","index":0,"count":1,"bytes":3}))
                .unwrap();
            assert_eq!(next()["t"], "file.accept");
            wire.send(json!({"t":"file.chunk","id":"test","seq":0,"data":"YWJj"}))
                .unwrap();
            wire.send(json!({"t":"file.end","id":"test","sha256":
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}))
                .unwrap();
            assert_eq!(next()["ok"], true);
            assert_eq!(next()["t"], "files.done");
            let path = root.path().join("a.txt");
            assert_eq!(std::fs::read(&path).unwrap(), b"abc");
            commands.send(Action::Send(vec![path])).unwrap();
            let offer = next();
            assert_eq!(offer["drop"], "send");
            wire.send(json!({"t":"file.accept","id":offer["id"]}))
                .unwrap();
            assert_eq!(next()["data"], "YWJj");
            assert_eq!(next()["t"], "file.end");
            drop(commands);
        });
        let view = state.view.lock().unwrap();
        assert_eq!(view.mode, Mode::Home);
        assert!(view.history.is_empty() && view.last_received.is_none());
    }
    #[test]
    fn incremental_import_uses_the_verified_file_receipt() {
        let profile = tempfile::tempdir().unwrap();
        let destination = profile.path().join("received");
        let settings = file_settings(&Preferences {
            directory: destination.clone(),
            ..Default::default()
        });
        let state = state();
        state.edit(|v| {
            v.phone.paired = Some(link::Paired {
                binding: [8; 32],
                id: "ab".repeat(16),
                name: "Phone".into(),
                address: None,
            })
        });
        let (commands, cmd) = flume::bounded(4);
        let (wire, incoming) = flume::bounded(16);
        let (outgoing, rx) = flume::bounded(16);
        let (_report, samples) = flume::bounded(1);
        thread::scope(|scope| {
            scope.spawn(|| {
                serve(
                    settings,
                    &state,
                    cmd,
                    &samples,
                    incoming,
                    outgoing,
                    profile.path(),
                )
                .unwrap()
            });
            let next = || rx.recv_timeout(Duration::from_secs(3)).unwrap();
            let wait = |ready: fn(&BackupView) -> bool| {
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    let current = state.view.lock().unwrap().phone.backup.clone();
                    if ready(&current) {
                        break current.revision;
                    }
                    assert!(Instant::now() < deadline);
                    thread::sleep(Duration::from_millis(2));
                }
            };
            assert_eq!(next()["accept"], false);
            assert_eq!(next()["accept"], false);
            commands
                .send(Action::Gallery(0, GalleryAction::Open))
                .unwrap();
            let policy = next();
            assert_eq!(policy["backup"], false);
            wire.send(json!({"t":"hub.state","media":{"perm":"ok","backup":true}}))
                .unwrap();
            assert_eq!(next()["t"], "media.list");
            wire.send(json!({"t":"media.list","kind":"all","before":"","items":[
                {"id":"i1","name":"photo.jpg","video":false}]}))
                .unwrap();
            assert_eq!(next()["t"], "media.thumb");
            commands
                .send(Action::Backup(0, BackupAction::Albums))
                .unwrap();
            assert_eq!(next()["t"], "media.albums");
            wire.send(json!({"t":"media.albums","items":[{"id":"42","name":"Camera"}]}))
                .unwrap();
            let revision = wait(|v| !v.albums.is_empty());
            commands
                .send(Action::Backup(revision, BackupAction::Start(0)))
                .unwrap();
            assert_eq!(next()["t"], "media.index");
            wire.send(
                json!({"t":"media.index","album":"42","before":"","more":false,"items":[
                {"key":"i1","id":"i1","name":"photo.jpg","video":false,"size":3,"at":123}]}),
            )
            .unwrap();
            let request = next();
            assert_eq!(request["t"], "media.backup");
            wire.send(
                json!({"t":"file.offer","drop":"backup","batch":request["batch"],"id":"f","index":0,
                "count":1,"size":3,"bytes":3,"rel":"photo.jpg","name":"photo.jpg"}),
            )
            .unwrap();
            assert_eq!(next()["t"], "file.accept");
            let ledger = profile.path().join("photo-import-v1.json");
            assert!(!ledger.exists());
            wire.send(json!({"t":"file.chunk","id":"f","seq":0,"data":"YWJj"}))
                .unwrap();
            wire.send(json!({"t":"file.end","id":"f","sha256":
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}))
                .unwrap();
            assert_eq!(next()["ok"], true);
            assert_eq!(next()["t"], "files.done");
            wait(|v| v.imported == 1 && !v.active);
            assert_eq!(
                std::fs::read(destination.join("photo.jpg")).unwrap(),
                b"abc"
            );
            assert!(ledger.is_file());
            drop(commands);
        });
    }
}
