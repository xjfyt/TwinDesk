//! Blocking entry point for one bidirectional TwinDesk v1 WSS session.
//! `Connect` dials as guest; otherwise the worker listens as host. Each
//! `Connected` event owns fresh, bounded channels for business messages.
mod auth;
mod binary;
mod fx;
mod lane;
mod recovery;
mod schedule;
mod stats;
mod store;
#[cfg(windows)]
pub use store::{stage_enrollment, stage_machine};
#[cfg(test)]
mod loopback;
pub mod usb;
mod wire;

use anyhow::{Context, Result, anyhow, bail, ensure};
use flume::{Receiver, Sender};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    cell::{Cell, OnceCell},
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    runtime::Builder,
    sync::oneshot,
    time::{Instant, MissedTickBehavior, interval, timeout},
};

use auth::{Attempts, Remote};
use recovery::Recovery;
pub use stats::{MotionGaps, Stats};
use store::Store;
use wire::{Incoming, Listener, SILENCE, Socket, error, kind};

pub struct Config {
    pub dir: PathBuf,
    pub name: String,
    pub port: u16,
    pub auto_reconnect: bool,
    pub direct_only: bool,
}

/// The user-selected discovery route narrows which phone may try to
/// authenticate. It never replaces a comparison code or a saved token.
#[derive(Clone)]
pub struct PhoneTarget {
    pub id: String,
    pub ip: Ipv4Addr,
}

// This role is selected only by the local caller, never by hello fields.
struct Invited {
    target: PhoneTarget,
    tablet: bool,
    wired: bool,
}

pub enum Command {
    Connect(SocketAddrV4),
    Usb(usb::Request),
    /// Full, untrusted discovery snapshot, including removals.
    Discovered(Vec<crate::discovery::Nearby>),
    AutoReconnect(bool),
    DirectOnly(bool),
    /// Suspend both directions until the local maintenance guard is dropped.
    Maintenance(Receiver<()>),
    Shutdown,
    Confirm(String),
    Cancel,
    Disconnect,
    Forget,
}

#[derive(Clone)]
pub struct Paired {
    /// Local-only generation tag. Re-pairing with the same ID rotates it.
    pub binding: [u8; 32],
    pub id: String,
    pub name: String,
    pub address: Option<SocketAddrV4>,
}

pub enum Event {
    Paired(Option<Paired>),
    Ready {
        id: String,
        fp: String,
        port: u16,
    },
    Status(String),
    UsbOpening {
        guest: bool,
    },
    Code {
        name: String,
        code: String,
    },
    Connected {
        name: String,
        id: String,
        lan: bool,
        direct: Option<Ipv4Addr>,
        usb: bool,
        binary: bool,
        input_lane: bool,
        fast_files: Option<&'static str>,
        /// Reserved for ordered input messages, including Android tablet events. Bulk backpressure must never fill this queue.
        input_outgoing: Sender<Value>,
        outgoing: Sender<Value>,
        incoming: Receiver<Value>,
    },
    Disconnected(String),
    MaintenanceReady(Receiver<()>),
    Stats(Stats),
}

/// Run on a dedicated worker thread. Dropping the last command sender stops
/// listening and interrupts any dial, pairing, authentication or active session.
pub fn run(config: Config, commands: Receiver<Command>, events: Sender<Event>) -> Result<()> {
    let store = Store::open(&config.dir)?;
    run_with_store(config, commands, events, store, None)
}

/// Listen on a fresh port for the invited phone, using a separate identity.
/// The caller must hold the dedicated phone profile lock until shutdown.
pub fn run_phone(
    config: Config,
    commands: Receiver<Command>,
    events: Sender<Event>,
    target: PhoneTarget,
) -> Result<()> {
    run_invited(config, commands, events, target, false)
}

/// The Android control invitation has a different local identity from
/// file-only mobile invitations. Only the selected Android device can reply.
pub fn run_tablet(
    config: Config,
    commands: Receiver<Command>,
    events: Sender<Event>,
    target: PhoneTarget,
) -> Result<()> {
    run_invited(config, commands, events, target, true)
}

/// USB reconnects only. An Android reverse tunnel must never start a
/// new pairing or publish this temporary port on any network interface.
pub fn run_tablet_usb(
    mut config: Config,
    commands: Receiver<Command>,
    events: Sender<Event>,
    target: PhoneTarget,
) -> Result<()> {
    ensure!(crate::discovery::phone_id(&target.id) && target.ip == Ipv4Addr::LOCALHOST);
    let store = Store::open(&config.dir)?;
    ensure!(
        store.peer().is_some_and(|p| p.id == target.id),
        "请先在局域网配对平板"
    );
    config.port = 0;
    config.auto_reconnect = false;
    run_with_store(
        config,
        commands,
        events,
        store,
        Some(Invited {
            target,
            tablet: true,
            wired: true,
        }),
    )
}

fn run_invited(
    mut config: Config,
    commands: Receiver<Command>,
    events: Sender<Event>,
    target: PhoneTarget,
    tablet: bool,
) -> Result<()> {
    ensure!(
        crate::discovery::phone_id(&target.id)
            && (local_network(target.ip) || cfg!(test) && target.ip == Ipv4Addr::LOCALHOST),
        "请选择局域网中的手机"
    );
    config.port = 0;
    config.auto_reconnect = false;
    let store = Store::open(&config.dir)?;
    run_with_store(
        config,
        commands,
        events,
        store,
        Some(Invited {
            target,
            tablet,
            wired: false,
        }),
    )
}

/// Read or revoke a saved pairing while the caller exclusively owns the
/// phone profile and its listener is stopped.
pub fn phone_pair(dir: &Path, forget: bool) -> Result<Option<Paired>> {
    let mut store = Store::open(dir)?;
    if forget && store.peer().is_some() {
        store.forget()?;
    }
    Ok(saved_pair(&store))
}

fn saved_pair(store: &Store) -> Option<Paired> {
    store.peer().map(|peer| Paired {
        binding: peer.binding(),
        id: peer.id.clone(),
        name: crate::display_name(&peer.name, "已配对设备"),
        address: peer.pin.as_ref().and_then(|pin| pin.address),
    })
}

#[cfg(windows)]
pub fn run_machine(
    config: Config,
    commands: Receiver<Command>,
    events: Sender<Event>,
) -> Result<()> {
    let store = Store::machine(&config.dir)?;
    run_with_store(config, commands, events, store, None)
}

fn run_with_store(
    config: Config,
    commands: Receiver<Command>,
    events: Sender<Event>,
    store: Store,
    phone: Option<Invited>,
) -> Result<()> {
    let mut recovery = Recovery::new(&store, config.auto_reconnect);
    recovery.direct_only = config.direct_only && phone.is_none() && !store.is_machine();
    let mut worker = Worker {
        name: crate::display_name(&config.name, "TwinDesk"),
        recovery,
        store,
        attempts: Attempts::default(),
        commands,
        events,
        manual: None,
        phone,
    };
    Builder::new_current_thread()
        .enable_all()
        .build()
        .context("无法初始化会话服务")?
        .block_on(worker.listen(config.port))
}

struct Worker {
    name: String,
    store: Store,
    attempts: Attempts,
    commands: Receiver<Command>,
    events: Sender<Event>,
    recovery: Recovery,
    manual: Option<SocketAddrV4>,
    phone: Option<Invited>,
}

enum Start {
    Guest {
        address: SocketAddrV4,
        automatic: bool,
    },
    Host(Box<Incoming>),
    Usb(usb::Request),
}

enum End {
    Stop,
    Maintenance(Receiver<()>),
    Cancel,
    Forget,
    Redial(SocketAddrV4),
    Lost(anyhow::Error),
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Pair,
    Login,
    Online,
}

// The command loop and protocol future are polled on the same task. A fresh
// one-shot exists only while this attempt is displaying a comparison code.
struct Control<'a> {
    name: &'a str,
    events: &'a Sender<Event>,
    phase: Cell<Phase>,
    confirm: Cell<Option<(String, oneshot::Sender<()>)>>,
    prompted: Cell<bool>,
    machine: bool,
    phone: Option<&'a Invited>,
}

impl Control<'_> {
    fn status(&self, message: &str) {
        let _ = self.events.try_send(Event::Status(message.to_owned()));
    }

    async fn show(&self, code: Event) -> Result<oneshot::Receiver<()>> {
        let (tx, rx) = oneshot::channel();
        let Event::Code { code: digits, .. } = &code else {
            unreachable!()
        };
        let digits = digits.clone();
        emit(self.events, code).await?;
        self.prompted.set(true);
        self.confirm.set(Some((digits, tx)));
        Ok(rx)
    }
}

async fn emit(events: &Sender<Event>, event: Event) -> Result<()> {
    timeout(Duration::from_secs(2), events.send_async(event))
        .await
        .context("界面未及时处理会话事件")?
        .map_err(|_| anyhow!("会话事件通道已关闭"))
}

impl Worker {
    async fn report_pair(&self) -> Result<()> {
        emit(&self.events, Event::Paired(saved_pair(&self.store))).await
    }

    async fn listen(&mut self, port: u16) -> Result<()> {
        // During the Windows login handoff the outgoing node can still own
        // the listener until the console service notices the new user.
        let mut attempts = if cfg!(windows) && port == 47800 {
            12
        } else {
            0
        };
        let mut listener = loop {
            match Listener::bind_at(
                port,
                &self.store,
                self.phone.as_ref().is_some_and(|p| p.wired),
            )
            .await
            {
                Ok(listener) => break listener,
                Err(err)
                    if attempts > 0
                        && err
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() == std::io::ErrorKind::AddrInUse) =>
                {
                    if self.commands.is_disconnected() {
                        return Ok(());
                    }
                    attempts -= 1;
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                Err(err) => return Err(err),
            }
        };
        emit(
            &self.events,
            Event::Ready {
                id: self.store.id().to_owned(),
                fp: hex::encode(self.store.fp),
                port: listener.port()?,
            },
        )
        .await?;
        self.report_pair().await?;
        loop {
            listener.set_direct_only(self.recovery.direct_only);
            let paused = self.recovery.paused().cloned();
            let pending = self.recovery.deadline();
            let start = tokio::select! {
                biased;
                cmd = self.commands.recv_async() => match cmd {
                    Err(_) | Ok(Command::Shutdown) => return Ok(()),
                    Ok(Command::Maintenance(until)) => {
                        self.pause(until).await?;
                        continue;
                    }
                    Ok(Command::Discovered(devices)) => {
                        self.recovery.discovered(self.store.peer().map(|p| p.id.as_str()), devices);
                        continue;
                    }
                    Ok(Command::AutoReconnect(enabled)) => {
                        self.recovery.enable(enabled && self.phone.is_none());
                        if !enabled && pending.is_some() {
                            emit(&self.events, Event::Status("等待连接".into())).await?;
                        }
                        continue;
                    }
                    Ok(Command::DirectOnly(enabled)) => {
                        if self.phone.is_none() && !self.store.is_machine() {
                            self.manual = None;
                            self.recovery.switch_route(enabled);
                            emit(&self.events, Event::Status("等待连接".into())).await?;
                        }
                        continue;
                    }
                    Ok(Command::Usb(request)) => {
                        if self.phone.is_some() || self.store.is_machine() || paused.is_some() {
                            continue;
                        }
                        self.manual = None;
                        self.recovery.stop();
                        emit(&self.events, Event::UsbOpening { guest: request.guest }).await?;
                        Start::Usb(request)
                    }
                    Ok(Command::Connect(_)) if self.phone.is_some() || self.store.is_machine() || paused.is_some() => continue,
                    Ok(Command::Connect(address)) => {
                        if self.recovery.direct_only && !address.ip().is_link_local() {
                            emit(&self.events, Event::Status("有线直连仅接受 169.254.x.x 地址".into())).await?;
                            continue;
                        }
                        self.manual = None;
                        self.recovery.stop();
                        Start::Guest { address, automatic: false }
                    }
                    Ok(Command::Forget) => {
                        self.manual = None;
                        let message = self.forget();
                        self.report_pair().await?;
                        emit(&self.events, Event::Status(message)).await?;
                        continue;
                    }
                    Ok(Command::Cancel|Command::Disconnect) => {
                        self.manual = None;
                        self.recovery.stop();
                        emit(&self.events, Event::Status("等待连接".into())).await?;
                        continue;
                    }
                    Ok(Command::Confirm(_)) => continue,
                },
                _ = async { paused.as_ref().unwrap().recv_async().await }, if paused.is_some() => continue,
                () = std::future::ready(()), if self.manual.is_some() && paused.is_none() => {
                    Start::Guest { address: self.manual.take().unwrap(), automatic: false }
                }
                mut incoming = listener.next(None) => {
                    if paused.is_some() {
                        wire::restart(&mut incoming.socket).await;
                        continue;
                    }
                    Start::Host(Box::new(incoming))
                }
                () = async {tokio::time::sleep_until(pending.unwrap()).await}, if pending.is_some() => {
                    let Some(address) = self.recovery.dial(&self.store) else { continue };
                    Start::Guest { address, automatic: true }
                }
            };
            let (files, requests) = flume::bounded(16);
            tokio::select! {
                stop = self.drive(start,requests) => if stop? { return Ok(()); },
                () = listener.busy(files) => unreachable!(),
            }
        }
    }

    async fn pause(&mut self, until: Receiver<()>) -> Result<()> {
        self.manual = None;
        self.recovery.pause(until.clone());
        emit(&self.events, Event::MaintenanceReady(until)).await
    }

    fn forget(&mut self) -> String {
        self.recovery.stop();
        self.recovery.discovered(None, Vec::new());
        match self.store.forget() {
            Ok(()) => "已忘记配对设备".to_owned(),
            Err(err) => err.to_string(),
        }
    }

    async fn drive(&mut self, start: Start, requests: Receiver<fx::Request>) -> Result<bool> {
        let (address, automatic) = match &start {
            Start::Guest { address, automatic } => (Some(*address), *automatic),
            Start::Host(_) | Start::Usb(_) => (None, false),
        };
        let paired_id = OnceCell::new();
        if let Some(peer) = self.store.peer() {
            let _ = paired_id.set(peer.id.clone());
        }
        let usb_rate = match &start {
            Start::Usb(r) => Some(r.rate),
            _ => None,
        };
        let usb = usb_rate.is_some();
        let guest = address.is_some() || matches!(&start, Start::Usb(request) if request.guest);
        let direct_only = self.recovery.direct_only;
        let control = Control {
            name: &self.name,
            events: &self.events,
            phase: Cell::new(Phase::Login),
            confirm: Cell::new(None),
            prompted: Cell::new(false),
            machine: self.store.is_machine(),
            phone: self.phone.as_ref(),
        };
        let mut socket = None;
        let mut online_since = None;
        let end = {
            // Keep the socket outside the cancellable future so an explicit
            // disconnect can send the appropriate last v1 message.
            let session = async {
                let remote = match start {
                    Start::Guest { address: addr, .. } => {
                        ensure!(
                            !self.store.is_machine() || local_network(*addr.ip()),
                            "登录屏幕仅支持局域网"
                        );
                        control.status("正在连接对方设备");
                        let pin = self.store.peer().and_then(|p| p.pin.as_ref()).map(|p| p.fp);
                        ensure!(!automatic || pin.is_some(), "自动恢复需要配对凭据");
                        let local = direct_only.then(|| wire::direct_source(addr)).transpose()?;
                        let (ws, fp) = wire::dial(addr, local, pin).await?;
                        auth::guest(socket.insert(ws), &control, &mut self.store, fp, Some(addr))
                            .await?
                    }
                    Start::Usb(request) => {
                        let stream = request.open().await?;
                        if guest {
                            let pin = self.store.peer().and_then(|p| p.pin.as_ref()).map(|p| p.fp);
                            let (ws, fp) = wire::usb_guest(stream, pin).await?;
                            auth::guest(socket.insert(ws), &control, &mut self.store, fp, None)
                                .await?
                        } else {
                            let (ws, first) = wire::usb_host(stream, &self.store).await?;
                            // A single, local rate-limit bucket for all serial pairing attempts.
                            auth::host(
                                socket.insert(ws),
                                &control,
                                &mut self.store,
                                &mut self.attempts,
                                Ipv4Addr::LOCALHOST,
                                first,
                            )
                            .await?
                        }
                    }
                    Start::Host(incoming) => {
                        let Incoming {
                            socket: ws,
                            first,
                            ip,
                        } = *incoming;
                        ensure!(
                            !self.store.is_machine() || local_network(ip),
                            "登录屏幕仅支持局域网"
                        );
                        auth::host(
                            socket.insert(ws),
                            &control,
                            &mut self.store,
                            &mut self.attempts,
                            ip,
                            first,
                        )
                        .await?
                    }
                };
                paired_id.get_or_init(|| remote.id.clone());
                if self.store.peer().is_some_and(|p| {
                    p.name != remote.name
                        || p.last_guest != Some(guest)
                        || p.last_usb != usb
                        || (address.is_some() && p.pin.as_ref().and_then(|p| p.address) != address)
                }) {
                    self.store.remember(&remote.id, |peer| {
                        peer.name = remote.name.clone();
                        peer.last_guest = Some(guest);
                        peer.last_usb = usb;
                        if let (Some(addr), Some(pin)) = (address, &mut peer.pin) {
                            pin.address = Some(addr);
                        }
                    })?;
                }
                emit(control.events, Event::Paired(saved_pair(&self.store))).await?;
                control.phase.set(Phase::Online);
                online_since = Some(Instant::now());
                relay(
                    socket.as_mut().context("连接已关闭")?,
                    &control,
                    remote,
                    requests,
                    usb_rate,
                )
                .await
            };
            tokio::pin!(session);
            loop {
                tokio::select! {
                    biased;
                    cmd = self.commands.recv_async() => match cmd {
                        Err(_) | Ok(Command::Shutdown) => break End::Stop,
                        Ok(Command::Maintenance(until)) => {
                            if !until.is_disconnected() {
                                break End::Maintenance(until);
                            }
                        }
                        Ok(Command::Discovered(devices)) => {
                            self.recovery.discovered(paired_id.get().map(String::as_str), devices);
                        }
                        Ok(Command::AutoReconnect(enabled)) => {
                            self.recovery.enable(enabled && self.phone.is_none());
                            if !enabled && automatic && control.phase.get() == Phase::Login {
                                break End::Cancel;
                            }
                        }
                        Ok(Command::DirectOnly(enabled)) => {
                            if self.phone.is_none() && !control.machine && enabled != direct_only {
                                self.recovery.switch_route(enabled);
                                break End::Cancel;
                            }
                        }
                        Ok(Command::Confirm(shown)) => {
                            if let Some((digits,tx)) = control.confirm.take() {
                                if shown==digits {let _ = tx.send(());}
                                else {control.confirm.set(Some((digits,tx)));}
                            }
                        }
                        Ok(Command::Cancel | Command::Disconnect) => break End::Cancel,
                        Ok(Command::Forget) => break End::Forget,
                        // The saved address may be stale after a network change.
                        // A manual choice can supersede an in-flight dial before
                        // any code or session has been shown.
                        Ok(Command::Connect(addr)) if !usb && guest && address != Some(addr)
                            && !control.prompted.get() && control.phase.get() == Phase::Login =>
                            break End::Redial(addr),
                        Ok(Command::Connect(_) | Command::Usb(_)) => control.status("已有连接或配对正在进行"),
                    },
                    result = &mut session => {
                        break End::Lost(result.err().unwrap_or_else(||anyhow!("连接已断开")));
                    }
                }
            }
        };

        let phase = control.phase.get();
        let visible = usb || guest || control.prompted.get() || phase == Phase::Online;
        let last = match (&end, guest, phase) {
            (End::Lost(_), _, _) => None,
            (_, true, Phase::Pair) => Some(json!({"t": "pair.cancel"})),
            (_, false, Phase::Pair) => Some(error("pair_refused", "配对已取消")),
            (_, true, _) => Some(json!({"t": "bye"})),
            (End::Forget, false, _) => Some(error("bad_token", "已忘记配对")),
            (_, false, _) => Some(error("released", "连接已断开")),
        };
        // A heartbeat timeout on the host must not turn into a clean,
        // user-requested close on the dialler.
        if let Some(mut ws) = socket
            && !matches!(&end, End::Lost(err) if err.is::<wire::Interrupted>())
        {
            if !guest
                && phase == Phase::Online
                && self.recovery.enabled()
                && matches!(end, End::Stop | End::Maintenance(_))
            {
                wire::restart(&mut ws).await;
            } else {
                wire::finish(&mut ws, last).await;
            }
        }
        let eligible = !usb
            && !self.store.is_machine()
            && guest
            && self
                .store
                .peer()
                .and_then(|p| p.pin.as_ref())
                .is_some_and(|pin| automatic || pin.address == address)
            && phase != Phase::Pair;
        let message = match end {
            End::Stop => return Ok(true),
            End::Maintenance(until) => {
                // An inbound, unauthenticated probe must not cancel the
                // existing recovery plan or arm a reverse connection.
                if visible {
                    self.recovery
                        .lost(wire::Interrupted.into(), eligible, phase == Phase::Online);
                    self.report_pair().await?;
                    emit(&self.events, Event::Disconnected("等待连接".into())).await?;
                }
                self.pause(until).await?;
                return Ok(false);
            }
            End::Redial(addr) => {
                self.recovery.stop();
                self.manual = Some(addr);
                return Ok(false);
            }
            End::Forget => self.forget(),
            End::Cancel => {
                self.recovery.stop();
                if phase == Phase::Pair {
                    "已取消配对"
                } else {
                    "已断开连接"
                }
                .to_owned()
            }
            // Ignore unauthenticated probes which never reached the user.
            End::Lost(_) if !visible => return Ok(false),
            End::Lost(err) => {
                let stable = online_since.is_some_and(|at| at.elapsed() >= SILENCE * 2);
                self.recovery.lost(err, eligible, stable)
            }
        };
        self.report_pair().await?;
        emit(&self.events, Event::Disconnected(message)).await?;
        // A tablet invitation grants a single connection, even if the UI
        // has not yet processed the disconnect notification.
        Ok(self.phone.as_ref().is_some_and(|invite| invite.tablet))
    }
}

fn local_network(ip: std::net::Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local()
}

const MAX_PREVIEW_BASE64: usize = 256 * 1024;

// Android remote.* is an offer to the tablet adapter, never a direct
// input command. Raw desktop k.* and kvm.take are intentionally excluded.
fn tablet_message(msg: &Value) -> bool {
    let t = kind(msg);
    let exact = |count| msg.as_object().is_some_and(|fields| fields.len() == count);
    let id = |key: &str| {
        msg[key].as_str().is_some_and(|s| {
            s.len() == 32
                && s.bytes().all(|b| matches!(b,b'0'..=b'9' | b'a'..=b'f'))
                && s.bytes().any(|b| b != b'0')
        })
    };
    let seq = || msg["seq"].as_i64().is_some_and(|n| n > 0);
    match t {
        "td.chat.hello" => exact(2) && msg["version"] == 1,
        "td.chat.ready" => exact(2) && (msg.get("id") == Some(&Value::Null) || id("id")),
        "td.chat.text" | "td.chat.ack" => {
            id("from")
                && id("to")
                && seq()
                && if t == "td.chat.text" {
                    exact(5)
                        && msg["text"]
                            .as_str()
                            .is_some_and(|s| !s.is_empty() && s.len() <= 8192)
                } else {
                    exact(4)
                }
        }
        "deck.hello" => exact(1),
        "deck.run" => exact(2) && id("id"),
        "td.preview.state" => {
            exact(3)
                && id("id")
                && matches!(
                    msg["state"].as_str(),
                    Some("waiting" | "started" | "ended" | "denied" | "error")
                )
        }
        "td.preview.frame" => {
            exact(4)
                && id("id")
                && seq()
                && msg["data"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && s.len() <= MAX_PREVIEW_BASE64)
        }
        "pair.sync" => {
            (msg["feature"] == "cursor" && msg["dir"] == "in" && msg["on"].is_boolean())
                || matches!(
                    msg["key"].as_str(),
                    Some("keyboard" | "speed" | "reverseScroll")
                )
        }
        "kvm.link" => msg["on"].is_boolean(),
        // The tablet may only report a state to its explicit local request.
        "phone.playback.state" => {
            msg["id"]
                .as_str()
                .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                && msg["rev"].as_i64().is_some_and(|rev| rev > 0)
                && matches!(
                    msg["state"].as_str(),
                    Some("permission" | "waiting" | "idle" | "track" | "ended")
                )
                && msg.as_object().is_some_and(|o| {
                    o.iter().all(|(k, v)| match k.as_str() {
                        "t" | "id" | "rev" | "state" => true,
                        "app" | "title" | "artist" => v.as_str().is_some_and(|s| s.len() <= 640),
                        "toggle" | "next" | "prev" | "playing" => v.is_boolean(),
                        _ => false,
                    })
                })
        }
        "clip" | "phone.info" | "phone.input" | "remote.hello" | "remote.release" | "remote.mm"
        | "remote.wh" | "remote.md" | "remote.mu" | "remote.kd" | "remote.ku" => true,
        _ => t.starts_with("files.") || t.starts_with("clip."),
    }
}

#[test]
fn tablet_channels_reject_unrelated_fields_and_wrong_directions() {
    let id = "ab".repeat(16);
    for mut message in [
        json!({"t":"deck.hello"}),
        json!({"t":"deck.run","id":id}),
        json!({"t":"td.chat.hello","version":1}),
        json!({"t":"td.chat.ready","id":null}),
        json!({"t":"td.chat.text","from":id,"to":id,"seq":1,"text":"你好"}),
        json!({"t":"td.chat.ack","from":id,"to":id,"seq":1}),
        json!({"t":"td.preview.state","id":id,"state":"started"}),
        json!({"t":"td.preview.frame","id":id,"seq":1,"data":"AQID"}),
    ] {
        assert!(tablet_message(&message));
        message["command"] = "extra".into();
        assert!(!tablet_message(&message));
    }
    for message in [
        json!({"t":"deck.run","id":"volume"}),
        json!({"t":"td.chat.ready","other":null}),
        json!({"t":"td.chat.text","from":id,"to":id,"seq":1,"text":"x".repeat(8193)}),
        json!({"t":"td.preview.open","id":id}),
        json!({"t":"td.preview.close","id":id}),
        json!({"t":"td.preview.ack","id":id,"seq":1}),
        json!({"t":"td.preview.frame","id":id,"seq":0,"data":"AQID"}),
        json!({"t":"td.preview.frame","id":id,"seq":2,"data":"x".repeat(256*1024+1)}),
    ] {
        assert!(!tablet_message(&message));
    }
}

#[test]
fn tablet_playback_only_accepts_bounded_metadata() {
    let mut frame = json!({"t":"phone.playback.state","id":"ab".repeat(16),"rev":1,
        "state":"track","app":"Player","title":"Track","artist":"Artist","playing":true,
        "next":true,"prev":false,"toggle":true});
    assert!(tablet_message(&frame));
    for t in [
        "phone.playback.open",
        "phone.playback.control",
        "phone.media",
        "phone.media.ctl",
    ] {
        frame["t"] = t.into();
        assert!(!tablet_message(&frame));
    }
    frame["t"] = "phone.playback.state".into();
    frame["title"] = "x".repeat(641).into();
    assert!(!tablet_message(&frame));
    frame["title"] = "Title".into();
    frame["art"] = "image".into();
    assert!(!tablet_message(&frame));
}

fn business(kind: &str) -> bool {
    !matches!(
        kind,
        "" | "hello"
            | "welcome"
            | "ping"
            | "pong"
            | "idle"
            | "error"
            | "bye"
            | "pair.start"
            | "pair.nonce"
            | "pair.reveal"
            | "pair.confirm"
            | "pair.cancel"
            | "pair.ok"
    )
}

// A small look-ahead avoids queueing a key-up behind a burst of file chunks.
// Keep the entire input stream ordered (including take, caps and release).
async fn dispatch(
    outbox: Receiver<Value>,
    keys: Sender<Value>,
    bulk: tokio::sync::mpsc::Sender<Value>,
) -> Result<()> {
    let mut pending = schedule::Pending::default();
    loop {
        tokio::select! {
            msg=outbox.recv_async(), if pending.len()<12 => {
                let msg=msg.context("发送消息通道已关闭")?;
                let t=kind(&msg);
                ensure!(business(t), "不能通过业务通道发送会话控制消息");
                if t.starts_with("k.") || t.starts_with("kvm.") {
                    timeout(SILENCE,keys.send_async(msg)).await?.context("键鼠发送队列已关闭")?;
                } else {
                    pending.push(msg);
                }
            }
            slot=bulk.reserve(), if pending.len() > 0 => {
                slot.context("文件发送队列已关闭")?.send(pending.take());
            }
        }
    }
}

async fn relay(
    socket: &mut Socket,
    control: &Control<'_>,
    remote: Remote,
    requests: Receiver<fx::Request>,
    usb_rate: Option<u32>,
) -> Result<()> {
    let (outgoing, outbox) = flume::bounded(64);
    let (inbox, incoming) = flume::bounded(16);
    let (key_tx, keys) = flume::bounded(64);
    let (bulk_tx, bulk) = tokio::sync::mpsc::channel(2);
    let (urgent, priority) = flume::bounded(64);
    let (normal, messages) = flume::bounded(4);
    let fast_files = remote
        .files
        .as_ref()
        .map(|peer| if peer.v2() { "fx2" } else { "fx" });
    let bridge = fx::Bridge::new(remote.files, normal, inbox.clone());
    let binary = remote.binary;
    let mut lane = remote.lane;
    let tablet = control.phone.is_some_and(|invite| invite.tablet);
    let lan = wire::tcp(socket)
        .and_then(|tcp| tcp.peer_addr().ok())
        .is_some_and(|addr| matches!(addr.ip(), std::net::IpAddr::V4(ip) if local_network(ip)));
    emit(
        control.events,
        Event::Connected {
            name: remote.name,
            id: remote.id,
            lan,
            direct: wire::direct_local(socket),
            usb: wire::tcp(socket).is_none(),
            binary: binary != binary::Format::Text,
            input_lane: lane.is_some(),
            fast_files,
            input_outgoing: key_tx.clone(),
            outgoing,
            incoming,
        },
    )
    .await?;

    // Poll both directions independently: simultaneous large transfers must
    // not leave both peers waiting for the other one's socket to drain.
    let (mut write, mut read) = socket.split();
    let heartbeat = stats::Heartbeat::default();
    // A phone returns an entire folder in one message. Admit at most one
    // reply for the last requested path, never a backlog of unsolicited lists.
    let listing = std::cell::RefCell::new(None::<String>);
    let receive = async {
        let mut sampler = stats::Sampler::new();
        let mut downloads = fx::Downloads::default();
        let mut deadline = Instant::now() + SILENCE;
        let mut ready = Vec::new();
        let mut assembly = usb_rate.map(|_| usb::Assembly::default());
        loop {
            let mut reliable_input = None;
            tokio::select! {
                _ = tokio::time::sleep_until(sampler.deadline()), if !control.machine => {
                    sampler.publish(control.events, &bridge.traffic, &heartbeat, lane.as_ref(), fast_files);
                }
                result = tokio::time::timeout_at(deadline,wire::receive_frame(&mut read,true,binary,assembly.as_mut())) => {
                    let (msg,len)=result.map_err(|_|wire::Interrupted).context("对方响应超时")??;
                    bridge.traffic.wss(false, len, kind(&msg));
                    deadline=Instant::now()+SILENCE;
                    match kind(&msg) {
                        t @ ("ping"|"pong") => {
                            if t=="ping" {
                                let ts=msg["ts"].as_u64().context("心跳时间戳无效")?;
                                urgent.try_send(json!({"t":"pong","ts":ts})).map_err(|_|anyhow!("对方心跳过于频繁"))?;
                            } else if let Some(ts) = msg["ts"].as_u64() {
                                heartbeat.pong(ts);
                            }
                            // Legacy KVM routes use these beats instead of kvm.keepalive.
                            if let Err(flume::TrySendError::Disconnected(_))=inbox.try_send(json!({"t":t})) {
                                bail!("接收消息通道已关闭");
                            }
                        }
                        "idle"=>{}
                        t if t.starts_with("file.") => {
                            if let Some(msg)=downloads.incoming(&bridge,msg)? {ready.push(msg);}
                        }
                        "fs.list" => {
                            let mut expected = listing.borrow_mut();
                            if expected.as_ref().is_some_and(|path| msg["path"] == *path) {
                                *expected = None;
                                ready.push(msg);
                            }
                        }
                        // Only the selected tablet session owns a remote adapter.
                        t if tablet && business(t) => {
                            if tablet_message(&msg) {
                                ready.push(msg);
                            }
                        }
                        "td.preview.frame" | "td.preview.state" | "deck.hello" | "deck.run" | "td.chat.hello" => {}
                        // The mobile gallery is a narrow file import protocol.
                        // Never route arbitrary media.*, hub.* or desktop actions.
                        t if control.phone.is_some() && business(t) => {
                            if t.starts_with("files.") || matches!(t,
                                "hub.state"|"hub.set"|"media.list"|"media.thumb"
                                |"media.albums"|"media.index"|"media.backup"
                            ) {
                                ready.push(msg);
                            }
                        }
                        t if business(t) => {
                            if let Some(lane)=&mut lane {lane.incoming(msg,&mut ready)?;}
                            else {ready.push(msg);}
                        }
                        _=>bail!("已登录的连接收到意外的认证消息"),
                    }
                }
                msg=keys.recv_async() => {
                    let mut msg=msg.context("键鼠通道已关闭")?;
                    let t = kind(&msg);
                    ensure!(if tablet {
                        matches!(t, "phone.in" | "phone.pointer" | "phone.input.ask" | "remote.state" | "kvm.layout")
                    } else {
                        t.starts_with("k.") || t.starts_with("kvm.")
                    }, "键鼠通道收到非输入消息");
                    if !control.machine {
                        sampler.input_queue(&bridge.traffic, keys.len());
                        sampler.motion(false, t);
                    }
                    let send=if let Some(lane)=&mut lane {lane.outgoing(&mut msg)?} else {true};
                    if send {
                        reliable_input=Some(msg);
                    }
                }
                result = async {lane.as_mut().unwrap().next(&mut ready).await}, if lane.is_some() => {
                    reliable_input=result?;
                }
                result = downloads.next(&bridge,&requests) => result?,
            }
            if let Some(msg) = reliable_input {
                if !control.machine {
                    sampler.input_queue(&bridge.traffic, urgent.len());
                }
                // UDP recovery emits one final position fence. Like a key-up,
                // it must survive a temporarily full priority queue in FIFO order.
                schedule::send_input(&urgent, msg).await?;
            }
            if let Some(reply) = downloads.take_reply() {
                if kind(&reply) == "file.cancel" {
                    ready.push(reply.clone());
                }
                timeout(SILENCE, urgent.send_async(reply))
                    .await
                    .context("文件控制队列已满")?
                    .context("文件通道已关闭")?;
            }
            for msg in ready.drain(..) {
                if !control.machine {
                    sampler.motion(true, kind(&msg));
                }
                timeout(SILENCE, inbox.send_async(msg))
                    .await
                    .context("接收消息队列已满")?
                    .map_err(|_| anyhow!("接收消息通道已关闭"))?;
            }
        }
    };
    let transmit = async {
        let mut beat = interval(Duration::from_secs(1));
        beat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut burst = 0u8;
        let mut writer = schedule::Writer::default();
        let mut parts: Option<usb::Parts> = None;
        loop {
            let next_part = parts.as_ref().map(|p| p.next);
            let mut ordinary = false;
            let msg = tokio::select! {
                biased;
                _ = beat.tick() => {
                    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
                    heartbeat.ping(ts);
                    json!({"t": "ping", "ts": ts})
                }
                msg=priority.recv_async(), if writer.allow_input(burst, next_part, &messages, &bridge.traffic) => {
                    burst=burst.saturating_add(1);
                    msg.context("键鼠通道已关闭")?
                }
                _ = async { if let Some(deadline) = next_part && deadline > tokio::time::Instant::now() { tokio::time::sleep_until(deadline).await } }, if next_part.is_some() => {
                    let (frame,last) = parts.as_mut().unwrap().take();
                    let len = wire::send_frame(&mut write,frame).await?;
                    bridge.traffic.wss(true, len, "usb.part");
                    if last { parts = None; }
                    burst=0;
                    continue;
                }
                msg=writer.next(&messages, &bridge.traffic), if parts.is_none() => {
                    ordinary = true;
                    burst=0;
                    msg?
                }
            };
            if control.phone.is_some() && !tablet {
                match kind(&msg) {
                    "fs.list" => *listing.borrow_mut() = msg["path"].as_str().map(str::to_owned),
                    "hub.policy" => *listing.borrow_mut() = None,
                    _ => {}
                }
            }
            let started = Instant::now();
            let frame = wire::frame(&msg, binary)?;
            if ordinary
                && let Some(rate) = usb_rate
                && frame.len() > usb::slice_size(rate)
            {
                writer.sent(&msg, frame.len(), started, bridge.traffic.pressure());
                bridge.traffic.wss(true, 0, kind(&msg));
                parts = Some(usb::Parts::new(frame, rate));
                continue;
            }
            let len = wire::send_frame(&mut write, frame).await?;
            writer.sent(&msg, len, started, bridge.traffic.pressure());
            bridge.traffic.wss(true, len, kind(&msg));
        }
    };
    tokio::select! {
        result = receive => result,
        result = transmit => result,
        result = dispatch(outbox,key_tx,bulk_tx) => result,
        result = bridge.send(bulk) => result,
    }
}
