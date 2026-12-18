//! One authenticated connection, one cross-edge drag at a time. Only local
//! input can supply source paths, and only local settings or the native helper can
//! name a drop destination. No peer-supplied command is forwarded to the helper.
mod manifest;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod native;
#[cfg(all(unix, not(target_os = "linux")))]
#[path = "promises.rs"]
mod native;
#[cfg(windows)]
#[path = "virtual_files.rs"]
mod native;
mod receive;
mod send;

use anyhow::{Context, Result, bail, ensure};
use flume::{Receiver, Sender};
use receive::Receiving;
use send::Sending;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use twindesk_core::Mode;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub send: bool,
    pub receive: bool,
    #[cfg(target_os = "linux")]
    pub directory: PathBuf,
}

#[derive(Debug)]
pub enum Command {
    Settings(Settings),
    Wire(Value),
    Helper(Value),
    Start(String, Vec<PathBuf>),
    Mode(Mode),
    Drop,
    Cancel,
}

#[derive(Debug)]
pub enum Event {
    Status(String),
    Arm {
        wire_id: String,
        command: Value,
    },
    Helper(Value),
    Policy(bool),
    /// Forget any outstanding file IDs for this incoming manifest only.
    Retired(String),
}

struct Ports {
    outgoing: Sender<Value>,
    events: Sender<Event>,
}

impl Ports {
    fn wire(&self, msg: Value) -> Result<()> {
        self.outgoing
            .send_timeout(msg, Duration::from_millis(250))
            .map_err(|_| anyhow::anyhow!("拖放发送队列不可用"))
    }

    fn event(&self, event: Event) -> Result<()> {
        self.events
            .send_timeout(event, Duration::from_millis(200))
            .map_err(|_| anyhow::anyhow!("拖放事件队列不可用"))
    }

    fn helper(&self, msg: Value) -> Result<()> {
        self.event(Event::Helper(msg))
    }

    fn status(&self, text: impl Into<String>) {
        let _ = self.events.try_send(Event::Status(text.into()));
    }
}

struct Worker {
    ports: Ports,
    settings: Settings,
    peer_accepts: bool,
    peer_accepts_return: bool,
    mode: Mode,
    expected: Option<Expected>,
    tx: Option<Sending>,
    rx: Option<Receiving>,
}

// Local input grants one drag at the crossing. Its event and the wire
// manifest travel through different queues and can arrive in either order.
struct Expected {
    tag: uuid::Uuid,
    count: usize,
    wire_id: Option<String>,
    since: Instant,
}

enum Wake {
    Command(Result<Command, flume::RecvError>),
    Output(Result<Result<Value>, flume::RecvError>),
}

pub fn run(
    settings: Settings,
    commands: Receiver<Command>,
    events: Sender<Event>,
    outgoing: Sender<Value>,
) -> Result<()> {
    let mut worker = Worker {
        ports: Ports { events, outgoing },
        settings,
        peer_accepts: false,
        peer_accepts_return: true,
        mode: Mode::Home,
        expected: None,
        tx: None,
        rx: None,
    };
    worker.policy(true)?;
    while !commands.is_disconnected() && !worker.ports.outgoing.is_disconnected() {
        let wake = worker.wait(&commands);
        if commands.is_disconnected() || worker.ports.outgoing.is_disconnected() {
            break;
        }
        let result = match wake {
            Some(Wake::Command(Err(_))) => break,
            Some(Wake::Command(Ok(command))) => worker.command(command),
            Some(Wake::Output(output)) => worker.output(output),
            None => Ok(()),
        };
        if let Err(e) = result.and_then(|()| worker.tick()) {
            worker.abort("failed");
            worker.ports.status(format!("文件拖放失败：{e}"));
        }
    }
    worker.abort("cancelled");
    let _ = worker.ports.event(Event::Policy(false));
    Ok(())
}

impl Worker {
    fn wait(&self, commands: &Receiver<Command>) -> Option<Wake> {
        if self.rx.as_ref().is_some_and(Receiving::busy) {
            return commands.try_recv().ok().map(|c| Wake::Command(Ok(c)));
        }
        if self.tx.is_none() && self.rx.is_none() && self.expected.is_none() {
            return match commands.recv_timeout(Duration::from_secs(2)) {
                Ok(c) => Some(Wake::Command(Ok(c))),
                Err(_) => None,
            };
        }
        let mut selector = flume::Selector::new().recv(commands, Wake::Command);
        let mut timeout = Duration::from_millis(50);
        if let Some(rx) = self.tx.as_ref().and_then(|tx| tx.output.as_ref()) {
            // Leave room for input, heartbeat and control frames even if
            // the connection uses an unbounded outbox.
            if self.ports.outgoing.len() < 8 {
                selector = selector.recv(rx, Wake::Output);
            } else {
                timeout = Duration::from_millis(2);
            }
        }
        selector.wait_timeout(timeout).ok()
    }

    fn can_send(&self) -> bool {
        self.settings.send
            && self.peer_accepts
            && (self.mode != Mode::Driven || self.peer_accepts_return)
    }

    fn policy(&self, advertise: bool) -> Result<()> {
        self.ports.event(Event::Policy(self.can_send()))?;
        if advertise {
            self.ports
                .wire(json!({"t":"drag.policy", "accept":self.settings.receive, "acceptReturn":!cfg!(target_os="linux")}))?;
        }
        Ok(())
    }

    fn command(&mut self, command: Command) -> Result<()> {
        match command {
            Command::Settings(settings) => {
                #[cfg(target_os = "linux")]
                if settings.directory != self.settings.directory
                    && (self.rx.is_some() || self.expected.is_some())
                {
                    self.cancel();
                }
                if !settings.receive {
                    self.clear_expected();
                }
                if (!settings.send && self.tx.is_some()) || (!settings.receive && self.rx.is_some())
                {
                    self.cancel();
                }
                self.settings = settings;
                self.policy(true)?;
            }
            Command::Mode(mode) => {
                if self.mode == mode {
                    return Ok(());
                }
                // An early manifest may race Home -> Driven (take) or
                // Driving -> Home (new files brought back by the driver).
                let entering = matches!(
                    (self.mode, mode),
                    (Mode::Home, Mode::Driven) | (Mode::Driving, Mode::Home)
                );
                self.clear_expected();
                let previous = self.can_send();
                self.mode = mode;
                if self.can_send() != previous {
                    self.policy(false)?;
                }
                if self
                    .rx
                    .as_ref()
                    .is_some_and(|rx| !rx.released() && (rx.armed() || !entering))
                {
                    self.cancel();
                }
                if mode != Mode::Driving && self.tx.as_ref().is_some_and(|tx| !tx.released) {
                    self.cancel();
                }
            }
            Command::Start(tag, paths) => {
                if !self.can_send() {
                    self.ports.status("对方或本机未启用跨屏文件拖放");
                } else if self.tx.is_some() || self.rx.is_some() {
                    self.ports.status("上一次文件拖放尚未完成");
                } else {
                    // A local return edge starts a new transfer just before
                    // Mode(Home). The other machine now owns the release.
                    let mut tx = Sending::start(tag, paths)?;
                    tx.released = self.mode == Mode::Driven;
                    self.tx = Some(tx);
                    self.ports.status("正在发送拖放文件");
                }
            }
            Command::Drop => {
                if let Some(rx) = &mut self.rx {
                    rx.release();
                } else if let Some(tx) = &mut self.tx {
                    tx.released = true;
                }
            }
            Command::Cancel => self.cancel(),
            Command::Wire(msg) => self.wire(msg)?,
            Command::Helper(msg) if msg["event"] == "dragExpected" => {
                // Only the local input worker emits this, never Command::Wire.
                if self.settings.receive
                    && self.mode != Mode::Driving
                    && (!cfg!(target_os = "linux") || self.mode == Mode::Driven)
                    && self.tx.is_none()
                    && !self.rx.as_ref().is_some_and(Receiving::armed)
                {
                    self.expected = Some(Expected {
                        tag: msg["tag"].as_str().context("缺少本机拖放编号")?.parse()?,
                        count: msg["count"].as_u64().context("缺少拖放项目数")? as usize,
                        wire_id: msg["wireId"].as_str().map(str::to_owned),
                        since: Instant::now(),
                    });
                    self.arm()?;
                } else {
                    self.ports
                        .helper(json!({"cmd":"dragCancel","drag":msg["tag"]}))?;
                }
            }
            Command::Helper(msg) => {
                if let Some(rx) = self.rx.as_mut().filter(|rx| msg["drag"] == rx.tag) {
                    if rx.event(&msg, &self.ports)? {
                        self.cancel();
                    }
                } else {
                    receive::reject_write(&msg, &self.ports);
                }
            }
        }
        Ok(())
    }

    fn wire(&mut self, msg: Value) -> Result<()> {
        match msg["t"].as_str() {
            Some("drag.policy") => {
                self.peer_accepts = msg["accept"] == true;
                // Older peers only advertised native bidirectional drops.
                self.peer_accepts_return = msg.get("acceptReturn").is_none_or(|v| v == true);
                if !self.peer_accepts && self.tx.is_some() {
                    self.cancel();
                }
                self.policy(false)?;
            }
            Some("drag.start") => {
                let Some(id) = msg["drag"]
                    .as_str()
                    .filter(|id| !id.is_empty() && id.len() <= 64)
                    .map(str::to_owned)
                else {
                    return Ok(());
                };
                if self.rx.as_ref().is_some_and(|rx| rx.drag == id) {
                    return Ok(());
                }
                let result = self.incoming(&id, msg);
                if self.rx.as_ref().is_none_or(|rx| rx.drag != id) {
                    self.ports.event(Event::Retired(id))?;
                }
                result?;
            }
            Some("drag.cancel") => {
                if self.rx.as_ref().is_some_and(|rx| msg["drag"] == rx.drag)
                    || self
                        .expected
                        .as_ref()
                        .and_then(|e| e.wire_id.as_ref())
                        .is_some_and(|id| msg["drag"] == *id)
                {
                    self.cancel();
                }
            }
            Some("drag.end") => {
                if let Some(tx) = self.tx.as_ref().filter(|tx| msg["drag"] == tx.drag) {
                    match msg["result"].as_str() {
                        Some("dropped") if tx.complete() => {
                            self.tx = None;
                            self.ports.status("对方已接收拖放文件");
                        }
                        Some("cancelled") => self.cancel(),
                        _ => bail!("对方未能完成文件拖放"),
                    }
                }
            }
            Some("file.offer") if msg["drop"] == "drag" => {
                let Some(id) = msg["id"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 128)
                else {
                    return Ok(());
                };
                if let Some(rx) = self.rx.as_mut().filter(|rx| msg["drag"] == rx.drag) {
                    if let Err(e) = rx.offer(id, &msg, &self.ports) {
                        self.ports
                            .wire(json!({"t":"file.refuse", "id":id, "why":"not_allowed"}))?;
                        return Err(e);
                    }
                } else {
                    self.ports
                        .wire(json!({"t":"file.refuse", "id":id, "why":"not_allowed"}))?;
                }
            }
            Some("file.chunk" | "file.end" | "file.cancel") if self.rx.is_some() => {
                if let Some(rx) = &mut self.rx {
                    rx.frame(msg, &self.ports)?;
                }
            }
            Some("file.accept" | "file.refuse" | "file.cancel" | "file.done") => {
                if let Some(tx) = &mut self.tx {
                    tx.reply(&msg)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn incoming(&mut self, id: &str, msg: Value) -> Result<()> {
        if !self.settings.receive || self.tx.is_some() || self.rx.is_some() {
            self.ports
                .wire(json!({"t":"drag.end", "drag":id, "result":"cancelled"}))?;
            return Ok(());
        }
        let rx = match Receiving::new(
            id.to_owned(),
            msg,
            #[cfg(target_os = "linux")]
            &self.settings.directory,
        ) {
            Ok(rx) => rx,
            Err(e) => {
                self.ports
                    .wire(json!({"t":"drag.end", "drag":id, "result":"failed"}))?;
                return Err(e);
            }
        };
        self.rx = Some(rx);
        self.arm()?;
        self.ports.status("正在接收拖放文件");
        Ok(())
    }

    fn arm(&mut self) -> Result<()> {
        if let Some(rx) = &mut self.rx
            && let Some(expected) = &self.expected
        {
            ensure!(
                expected.since.elapsed() < Duration::from_secs(3)
                    && expected.wire_id.as_ref().is_none_or(|id| id == &rx.drag),
                "拖放与当前跨屏操作不符"
            );
            rx.arm(expected.tag.to_string(), expected.count, &self.ports)?;
            self.expected = None;
        }
        Ok(())
    }

    fn output(&mut self, output: Result<Result<Value>, flume::RecvError>) -> Result<()> {
        let tx = self.tx.as_mut().context("发送任务已取消")?;
        match output {
            Ok(msg) => tx.send(msg?, &self.ports)?,
            Err(_) => {
                tx.output = None;
                ensure!(tx.complete(), "发送拖放文件时意外中断");
            }
        }
        Ok(())
    }

    fn tick(&mut self) -> Result<()> {
        ensure!(
            !self.tx.as_ref().is_some_and(Sending::timed_out),
            "等待对方接收拖放文件超时"
        );
        if let Some(rx) = &mut self.rx
            && rx.step(&self.ports)?
            && let Some(rx) = self.rx.take()
        {
            rx.finish("dropped", &self.ports);
            self.ports.status(if cfg!(target_os = "linux") {
                "已保存拖放文件，见接收目录中的 TwinDesk-Drag 文件夹"
            } else {
                "已接收拖放文件"
            });
        }
        Ok(())
    }

    fn cancel(&mut self) {
        if self.tx.is_some() || self.rx.is_some() || self.expected.is_some() {
            self.abort("cancelled");
            self.ports.status("文件拖放已取消");
        }
    }

    fn clear_expected(&mut self) {
        if let Some(expected) = self.expected.take() {
            // Release the input queue even if manifest validation failed
            // before we could start the native session.
            let _ = self
                .ports
                .helper(json!({"cmd":"dragCancel", "drag":expected.tag.to_string()}));
        }
    }

    fn abort(&mut self, result: &str) {
        self.clear_expected();
        if let Some(tx) = self.tx.take() {
            // A Rust receiver may already be waiting for this ID from the
            // crossing, even if the directory walk failed before drag.start.
            let _ = self.ports.wire(json!({"t":"drag.cancel", "drag":tx.drag}));
            if let Some(id) = tx.current {
                let _ = self.ports.wire(json!({"t":"file.cancel", "id":id}));
            }
        }
        if let Some(rx) = self.rx.take() {
            rx.finish(result, &self.ports);
        }
    }
}

#[test]
fn inbox_only_peer_disables_picking_up_new_files_on_return() -> Result<()> {
    let (outgoing, _wire) = flume::bounded(4);
    let (events, replies) = flume::bounded(8);
    let mut worker = Worker {
        ports: Ports { events, outgoing },
        settings: Settings {
            send: true,
            receive: false,
            #[cfg(target_os = "linux")]
            directory: PathBuf::new(),
        },
        peer_accepts: false,
        peer_accepts_return: true,
        mode: Mode::Home,
        expected: None,
        tx: None,
        rx: None,
    };
    worker.wire(json!({"t":"drag.policy","accept":true,"acceptReturn":false}))?;
    assert!(matches!(replies.try_recv(), Ok(Event::Policy(true))));
    worker.command(Command::Mode(Mode::Driven))?;
    assert!(matches!(replies.try_recv(), Ok(Event::Policy(false))));
    worker.command(Command::Mode(Mode::Home))?;
    assert!(matches!(replies.try_recv(), Ok(Event::Policy(true))));
    worker.wire(json!({"t":"drag.policy","accept":true}))?;
    worker.command(Command::Mode(Mode::Driven))?;
    assert!(worker.can_send());
    Ok(())
}
