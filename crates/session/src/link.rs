//! Blocking entry point for one bidirectional TwinDesk v1 WSS session.
//! `Connect` dials as guest; otherwise the worker listens as host. Each
//! `Connected` event owns fresh, bounded channels for business messages.
mod auth;
mod store;
mod wire;

use anyhow::{Context, Result, anyhow, bail, ensure};
use flume::{Receiver, Sender};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    cell::Cell,
    net::SocketAddrV4,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    runtime::Builder,
    sync::oneshot,
    time::{Instant, MissedTickBehavior, interval, timeout},
};

use auth::{Attempts, Remote};
use store::Store;
use wire::{Incoming, Listener, SILENCE, Socket, error, kind, recv, send};

pub struct Config {
    pub dir: PathBuf,
    pub name: String,
    pub port: u16,
}

pub enum Command {
    Connect(SocketAddrV4),
    Confirm(String),
    Cancel,
    Disconnect,
    Forget,
}

#[derive(Clone)]
pub struct Paired {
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
    Code {
        name: String,
        code: String,
    },
    Connected {
        name: String,
        id: String,
        outgoing: Sender<Value>,
        incoming: Receiver<Value>,
    },
    Disconnected(String),
}

/// Run on a dedicated worker thread. Dropping the last command sender stops
/// listening and interrupts any dial, pairing, authentication or active session.
pub fn run(config: Config, commands: Receiver<Command>, events: Sender<Event>) -> Result<()> {
    let store = Store::open(&config.dir)?;
    let mut worker = Worker {
        name: crate::display_name(&config.name, "TwinDesk"),
        store,
        attempts: Attempts::default(),
        commands,
        events,
        retry: None,
        retries: 0,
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
    retry: Option<(SocketAddrV4, Instant)>,
    retries: usize,
}

enum Start {
    Guest(SocketAddrV4),
    Host(Box<Incoming>),
}

enum End {
    Stop,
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
        let saved = self.store.peer().map(|peer| Paired {
            name: crate::display_name(&peer.name, "已配对设备"),
            address: peer.pin.as_ref().and_then(|pin| pin.address),
        });
        emit(&self.events, Event::Paired(saved)).await
    }

    async fn listen(&mut self, port: u16) -> Result<()> {
        let mut listener = Listener::bind(port, &self.store).await?;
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
        // Only a previously authenticated dialler has an address and a pin.
        // A peer with both credentials elects a single side to redial on boot.
        if let Some(peer) = self.store.peer()
            && (peer.token_hash.is_none() || self.store.id() < peer.id.as_str())
            && let Some(addr) = peer.pin.as_ref().and_then(|p| p.address)
        {
            self.retry = Some((addr, Instant::now() + Duration::from_secs(1)));
        }
        loop {
            let pending = self.retry;
            let start = tokio::select! {
                biased;
                cmd = self.commands.recv_async() => match cmd {
                    Err(_) => return Ok(()),
                    Ok(Command::Connect(addr)) => {
                        self.retry=None;
                        self.retries=0;
                        Start::Guest(addr)
                    }
                    Ok(Command::Forget) => {
                        self.retry=None;
                        let message = self.forget();
                        self.report_pair().await?;
                        emit(&self.events, Event::Status(message)).await?;
                        continue;
                    }
                    Ok(Command::Cancel|Command::Disconnect) => {
                        self.retry=None;
                        emit(&self.events, Event::Status("等待连接".into())).await?;
                        continue;
                    }
                    Ok(Command::Confirm(_)) => continue,
                },
                incoming = listener.next() => Start::Host(Box::new(incoming)),
                addr = async {
                    let (addr,at)=pending.unwrap();
                    tokio::time::sleep_until(at).await;
                    addr
                }, if pending.is_some() => {
                    self.retry=None;
                    Start::Guest(addr)
                }
            };
            tokio::select! {
                stop = self.drive(start) => if stop? { return Ok(()); },
                () = listener.busy() => unreachable!(),
            }
        }
    }

    fn forget(&mut self) -> String {
        match self.store.forget() {
            Ok(()) => "已忘记配对设备".to_owned(),
            Err(err) => err.to_string(),
        }
    }

    async fn drive(&mut self, start: Start) -> Result<bool> {
        let address = match &start {
            Start::Guest(addr) => Some(*addr),
            Start::Host(_) => None,
        };
        let guest = address.is_some();
        let control = Control {
            name: &self.name,
            events: &self.events,
            phase: Cell::new(Phase::Login),
            confirm: Cell::new(None),
            prompted: Cell::new(false),
        };
        let mut socket = None;
        let mut online_since = None;
        let end = {
            // Keep the socket outside the cancellable future so an explicit
            // disconnect can send the appropriate last v1 message.
            let session = async {
                let remote = match start {
                    Start::Guest(addr) => {
                        control.status("正在连接对方设备");
                        let pin = self.store.peer().and_then(|p| p.pin.as_ref()).map(|p| p.fp);
                        let (ws, fp) = wire::dial(addr, pin).await?;
                        auth::guest(socket.insert(ws), &control, &mut self.store, fp, addr).await?
                    }
                    Start::Host(incoming) => {
                        let Incoming {
                            socket: ws,
                            first,
                            ip,
                        } = *incoming;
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
                self.retry = None;
                if self.store.peer().is_some_and(|p| {
                    p.name != remote.name
                        || (address.is_some() && p.pin.as_ref().and_then(|p| p.address) != address)
                }) {
                    self.store.remember(&remote.id, |peer| {
                        peer.name = remote.name.clone();
                        if let (Some(addr), Some(pin)) = (address, &mut peer.pin) {
                            pin.address = Some(addr);
                        }
                    })?;
                }
                emit(
                    control.events,
                    Event::Paired(Some(Paired {
                        name: remote.name.clone(),
                        address: self.store.peer().and_then(|p| p.pin.as_ref()?.address),
                    })),
                )
                .await?;
                control.phase.set(Phase::Online);
                online_since = Some(Instant::now());
                relay(socket.as_mut().context("连接已关闭")?, &control, remote).await
            };
            tokio::pin!(session);
            loop {
                tokio::select! {
                    biased;
                    cmd = self.commands.recv_async() => match cmd {
                        Err(_) => break End::Stop,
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
                        Ok(Command::Connect(addr)) if guest && address != Some(addr)
                            && !control.prompted.get() && control.phase.get() == Phase::Login =>
                            break End::Redial(addr),
                        Ok(Command::Connect(_)) => control.status("已有连接或配对正在进行"),
                    },
                    result = &mut session => {
                        break End::Lost(result.err().unwrap_or_else(||anyhow!("连接已断开")));
                    }
                }
            }
        };

        let phase = control.phase.get();
        let visible = guest || control.prompted.get() || phase == Phase::Online;
        let last = match (&end, guest, phase) {
            (End::Lost(_), _, _) => None,
            (_, true, Phase::Pair) => Some(json!({"t": "pair.cancel"})),
            (_, false, Phase::Pair) => Some(error("pair_refused", "配对已取消")),
            (_, true, _) => Some(json!({"t": "bye"})),
            (End::Forget, false, _) => Some(error("bad_token", "已忘记配对")),
            (_, false, _) => Some(error("released", "连接已断开")),
        };
        if let Some(mut ws) = socket {
            wire::finish(&mut ws, last).await;
        }
        let message = match end {
            End::Stop => return Ok(true),
            End::Redial(addr) => {
                self.retries = 0;
                self.retry = Some((addr, Instant::now()));
                return Ok(false);
            }
            End::Forget => {
                self.retry = None;
                self.forget()
            }
            End::Cancel => {
                self.retry = None;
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
                // A welcome followed by an immediate reset or the first
                // unanswered heartbeat window isn't a recovery.
                if online_since.is_some_and(|at| at.elapsed() >= SILENCE * 2) {
                    self.retries = 0;
                }
                if let Some(addr) = address
                    && err.is::<wire::Interrupted>()
                    && self.retries < 5
                    && self.store.peer().and_then(|p| p.pin.as_ref()?.address) == Some(addr)
                {
                    self.retries += 1;
                    let delay = Duration::from_secs(self.retries.min(3) as u64);
                    self.retry = Some((addr, Instant::now() + delay));
                    format!("{err}，准备重连（{}/5）", self.retries)
                } else {
                    err.to_string()
                }
            }
        };
        self.report_pair().await?;
        emit(&self.events, Event::Disconnected(message)).await?;
        Ok(false)
    }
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

async fn relay(socket: &mut Socket, control: &Control<'_>, remote: Remote) -> Result<()> {
    let (outgoing, outbox) = flume::bounded(64);
    let (inbox, incoming) = flume::bounded(16);
    let (pong, pongs) = flume::bounded(8);
    emit(
        control.events,
        Event::Connected {
            name: remote.name,
            id: remote.id,
            outgoing,
            incoming,
        },
    )
    .await?;

    // Poll both directions independently: simultaneous large transfers must
    // not leave both peers waiting for the other one's socket to drain.
    let (mut write, mut read) = socket.split();
    let receive = async {
        loop {
            let msg = timeout(SILENCE, recv(&mut read, true))
                .await
                .map_err(|_| wire::Interrupted)
                .context("对方响应超时")??;
            let kind = kind(&msg);
            match kind {
                "ping" | "pong" => {
                    if kind == "ping" {
                        let ts = msg["ts"].as_u64().context("心跳时间戳无效")?;
                        pong.try_send(ts).map_err(|_| anyhow!("对方心跳过于频繁"))?;
                    }
                    // Legacy KVM routes use these beats instead of kvm.keepalive.
                    if let Err(flume::TrySendError::Disconnected(_)) =
                        inbox.try_send(json!({"t":kind}))
                    {
                        bail!("接收消息通道已关闭");
                    }
                }
                "idle" => continue,
                t if business(t) => timeout(SILENCE, inbox.send_async(msg))
                    .await
                    .context("接收消息队列已满")?
                    .map_err(|_| anyhow!("接收消息通道已关闭"))?,
                _ => bail!("已登录的连接收到意外的认证消息"),
            }
        }
    };
    let transmit = async {
        let mut beat = interval(Duration::from_secs(1));
        beat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            let msg = tokio::select! {
                _ = beat.tick() => {
                    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
                    json!({"t": "ping", "ts": ts})
                }
                ts = pongs.recv_async() => json!({"t": "pong", "ts": ts.context("心跳通道已关闭")?}),
                msg = outbox.recv_async() => {
                    let msg = msg.context("发送消息通道已关闭")?;
                    ensure!(business(kind(&msg)), "不能通过业务通道发送会话控制消息");
                    msg
                }
            };
            send(&mut write, &msg).await?;
        }
    };
    tokio::select! {
        result = receive => result,
        result = transmit => result,
    }
}
