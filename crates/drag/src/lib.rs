//! One authenticated connection, one cross-edge drag at a time. Only local
//! input can supply source paths, and only the native helper can name a drop
//! destination. No peer-supplied command is forwarded to the helper.
mod manifest;
#[cfg(unix)]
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
use std::{path::PathBuf, time::Duration};
use twindesk_core::Mode;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub send: bool,
    pub receive: bool,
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
    Arm { wire_id: String, command: Value },
    Helper(Value),
    Policy(bool),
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
    mode: Mode,
    released_before_start: bool,
    tx: Option<Sending>,
    rx: Option<Receiving>,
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
        mode: Mode::Home,
        released_before_start: false,
        tx: None,
        rx: None,
    };
    worker.policy(true)?;
    while !commands.is_disconnected() && !worker.ports.outgoing.is_disconnected() {
        let wake = worker.wait(&commands);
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

    fn policy(&self, advertise: bool) -> Result<()> {
        self.ports
            .event(Event::Policy(self.settings.send && self.peer_accepts))?;
        if advertise {
            self.ports
                .wire(json!({"t":"drag.policy", "accept":self.settings.receive}))?;
        }
        Ok(())
    }

    fn command(&mut self, command: Command) -> Result<()> {
        match command {
            Command::Settings(settings) => {
                self.settings = settings;
                if (!settings.send && self.tx.is_some()) || (!settings.receive && self.rx.is_some())
                {
                    self.cancel();
                }
                self.policy(true)?;
            }
            Command::Mode(mode) => {
                if self.mode != mode {
                    self.released_before_start = false;
                }
                self.mode = mode;
                if let Some(rx) = &mut self.rx {
                    if mode == Mode::Driven {
                        rx.arm(&self.ports)?;
                    } else if !rx.released() {
                        self.cancel();
                    }
                }
                if mode != Mode::Driving && self.tx.as_ref().is_some_and(|tx| !tx.released) {
                    self.cancel();
                }
            }
            Command::Start(tag, paths) => {
                if !self.settings.send || !self.peer_accepts || self.mode == Mode::Driven {
                    self.ports.status("对方或本机未启用跨屏文件拖放");
                } else if self.tx.is_some() || self.rx.is_some() {
                    self.ports.status("上一次文件拖放尚未完成");
                } else {
                    // Start is trusted local input, sent immediately after
                    // kvm.take, possibly just before Mode(Driving).
                    self.tx = Some(Sending::start(tag, paths)?);
                    self.ports.status("正在发送拖放文件");
                }
            }
            Command::Drop => {
                if let Some(rx) = &mut self.rx {
                    rx.release();
                } else if let Some(tx) = &mut self.tx {
                    tx.released = true;
                } else if self.mode == Mode::Driven {
                    // A slow directory walk may finish after the button-up.
                    // Don't manufacture a new held button in that case.
                    self.released_before_start = true;
                }
            }
            Command::Cancel => self.cancel(),
            Command::Wire(msg) => self.wire(msg)?,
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
                if !self.peer_accepts && self.tx.is_some() {
                    self.cancel();
                }
                self.policy(false)?;
            }
            Some("drag.start") => self.incoming(msg)?,
            Some("drag.cancel") => {
                if self.rx.as_ref().is_some_and(|rx| msg["drag"] == rx.drag) {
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

    fn incoming(&mut self, msg: Value) -> Result<()> {
        let Some(id) = msg["drag"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 64)
        else {
            return Ok(());
        };
        if !self.settings.receive
            || self.mode == Mode::Driving
            || self.released_before_start
            || self.tx.is_some()
            || self.rx.is_some()
        {
            self.ports
                .wire(json!({"t":"drag.end", "drag":id, "result":"cancelled"}))?;
            return Ok(());
        }
        let id = id.to_owned();
        let rx = match Receiving::new(id.clone(), msg) {
            Ok(rx) => rx,
            Err(e) => {
                self.ports
                    .wire(json!({"t":"drag.end", "drag":id, "result":"failed"}))?;
                return Err(e);
            }
        };
        let rx = self.rx.insert(rx);
        if self.mode == Mode::Driven {
            rx.arm(&self.ports)?;
        }
        self.ports.status("正在接收拖放文件");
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
            self.ports.status("已接收拖放文件");
        }
        Ok(())
    }

    fn cancel(&mut self) {
        if self.tx.is_some() || self.rx.is_some() {
            self.abort("cancelled");
            self.ports.status("文件拖放已取消");
        }
    }

    fn abort(&mut self, result: &str) {
        if let Some(tx) = self.tx.take() {
            if tx.announced {
                let _ = self.ports.wire(json!({"t":"drag.cancel", "drag":tx.drag}));
            }
            if let Some(id) = tx.current {
                let _ = self.ports.wire(json!({"t":"file.cancel", "id":id}));
            }
        }
        if let Some(rx) = self.rx.take() {
            rx.finish(result, &self.ports);
        }
    }
}
