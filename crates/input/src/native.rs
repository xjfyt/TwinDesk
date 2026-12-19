//! Only this module owns the native process. Neither a full pipe nor a full
//! event channel may keep the worker from noticing a disconnect or timeout.
use super::motion::Pressure;
use anyhow::{Context, Result, bail, ensure};
use flume::{Receiver, Sender};
use serde_json::{Value, json};
#[cfg(windows)]
mod service;
#[cfg(test)]
mod tests;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub const DISPLAYS: u64 = 1;
const PING: u64 = 2;
const FIRST_CONFIG: u64 = 3;

pub struct Helper {
    child: Option<Child>,
    tx: Option<Sender<Value>>,
    pub messages: Receiver<Value>,
    pub ready: bool,
    pub configuring: Option<Instant>,
    config_id: u64,
    ping: Option<Instant>,
    #[cfg(windows)]
    pub via_service: bool,
}

impl Helper {
    pub fn start(path: &Path) -> Result<Self> {
        let mut process = Command::new(path);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            process.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let child = process
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("无法启动键鼠助手：{}", path.display()))?;
        let (tx, input) = flume::bounded(256);
        let (output, messages) = flume::bounded(512);
        let (ended, drag_ends) = flume::bounded(4);
        let mut helper = Self {
            child: Some(child),
            tx: Some(tx),
            messages,
            ready: false,
            configuring: None,
            config_id: FIRST_CONFIG,
            ping: None,
            #[cfg(windows)]
            via_service: false,
        };
        let child = helper.child.as_mut().unwrap();
        let stdin = child.stdin.take().context("无法写入键鼠助手")?;
        let stdout = child.stdout.take().context("无法读取键鼠助手")?;
        thread::Builder::new()
            .name("input-stdout".into())
            .spawn(move || read(stdout, output, ended))
            .context("无法启动键鼠助手读取线程")?;
        thread::Builder::new()
            .name("input-stdin".into())
            .spawn(move || write(stdin, input, drag_ends))
            .context("无法启动键鼠助手写入线程")?;
        Ok(helper)
    }

    #[cfg(windows)]
    pub fn machine() -> Result<Self> {
        // Session 0 has no interactive desktop. Only the installed service
        // can supply input here; never start the per-user helper.
        let (tx, input) = flume::bounded(256);
        let (output, messages) = flume::bounded(512);
        thread::Builder::new()
            .name("login-input".into())
            .spawn(move || {
                let _ = service::machine(input, output);
            })?;
        Ok(Self {
            child: None,
            tx: Some(tx),
            messages,
            ready: false,
            configuring: None,
            config_id: FIRST_CONFIG,
            ping: None,
            via_service: true,
        })
    }

    #[cfg(windows)]
    pub fn attach_service(&mut self) -> Result<()> {
        let local = self.tx.take().context("本机助手未启动")?;
        let (tx, input) = flume::bounded(256);
        let (output, messages) = flume::bounded(512);
        let events = std::mem::replace(&mut self.messages, messages);
        thread::Builder::new()
            .name("input-full-kvm".into())
            .spawn(move || {
                // Closing either channel makes the worker release the route.
                let _ = service::run(input, output, local, events);
            })?;
        self.tx = Some(tx);
        self.via_service = true;
        Ok(())
    }

    pub fn motion_pressure(&self) -> Pressure {
        self.tx.as_ref().map_or(Pressure::Ready, Pressure::on)
    }

    pub fn send(&self, message: Value) -> Result<()> {
        let tx = self.tx.as_ref().context("键鼠助手已关闭")?;
        tx.try_send(message)
            .map_err(|_| anyhow::anyhow!("键鼠助手无法接收指令"))
    }

    pub fn configure(&mut self, mut message: Value) -> Result<()> {
        self.config_id += 1;
        message["id"] = json!(self.config_id);
        self.configuring.get_or_insert_with(Instant::now);
        self.send(message)
    }

    pub fn reply(&mut self, message: &Value) -> Result<()> {
        match message["id"].as_u64() {
            Some(PING) if message["ok"] == true => self.ping = None,
            Some(id) if id == self.config_id => {
                if message["ok"] != true {
                    #[cfg(target_os = "macos")]
                    bail!(
                        "无法启用键鼠共享，请在系统设置的“隐私与安全性”中允许辅助功能和输入监控，然后重新开启共享"
                    );
                    #[cfg(not(target_os = "macos"))]
                    bail!("键鼠助手配置失败，请检查系统权限后重新开启共享");
                }
                self.configuring = None;
                self.ready = true;
            }
            _ => {}
        }
        Ok(())
    }

    pub fn keepalive(&mut self, driven: bool) -> Result<()> {
        self.send(json!({"cmd":"keepalive", "driven":driven}))?;
        // keepalive itself is fire-and-forget on macOS. A ping also verifies
        // that the UI thread which actually injects events is still running.
        // During a Windows desktop transition the old agent can leave before
        // replying. Probe its replacement without moving the original deadline.
        #[cfg(windows)]
        let retry = self.via_service;
        #[cfg(not(windows))]
        let retry = false;
        self.ping_agent(retry)
    }

    pub fn ping_agent(&mut self, retry: bool) -> Result<()> {
        if self.ping.is_none() || retry {
            self.send(json!({"cmd":"ping", "id":PING}))?;
            self.ping.get_or_insert_with(Instant::now);
        }
        Ok(())
    }

    pub fn check(&self) -> Result<()> {
        ensure!(
            !self.messages.is_disconnected()
                && self.tx.as_ref().is_some_and(|tx| !tx.is_disconnected()),
            "键鼠助手已退出"
        );
        // A Windows desktop switch starts a new agent; allow it time to
        // launch and answer before treating the service channel as dead.
        #[cfg(windows)]
        let ping_wait = if self.via_service {
            Duration::from_secs(5)
        } else {
            Duration::from_millis(1500)
        };
        #[cfg(not(windows))]
        let ping_wait = Duration::from_millis(1500);
        if self
            .configuring
            .is_some_and(|t| t.elapsed() > Duration::from_secs(5))
            || self.ping.is_some_and(|t| t.elapsed() > ping_wait)
        {
            bail!("键鼠助手响应超时");
        }
        Ok(())
    }

    pub fn awaiting_reply(&self) -> bool {
        self.configuring.is_some() || self.ping.is_some()
    }
}

fn read(stdout: ChildStdout, output: Sender<Value>, ended: Sender<String>) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut reader)
            .take(1024 * 1024)
            .read_until(b'\n', &mut line)
            .is_err()
            || !line.ends_with(b"\n")
        {
            return;
        }
        let Ok(message) = serde_json::from_slice::<Value>(&line) else {
            // A lost key-up is worse than returning control to the user.
            return;
        };
        if matches!(
            message["event"].as_str(),
            Some("dragEnded" | "dragState" | "dragDone")
        ) && let Some(tag) = message["drag"].as_str()
        {
            let _ = ended.try_send(tag.to_owned());
        }
        if output
            .send_timeout(message, Duration::from_millis(100))
            .is_err()
        {
            return;
        }
    }
}

fn write(mut stdin: ChildStdin, input: Receiver<Value>, drag_ends: Receiver<String>) {
    let mut bytes = Vec::with_capacity(512);
    let mut drag = None;
    while let Ok(message) = input.recv() {
        if input.is_disconnected()
            && message["cmd"] != "dragCancel"
            && !(message["cmd"] == "gesture" && message["phase"] == "cancel")
        {
            continue; // never replay queued input on shutdown
        }
        if message["cmd"] == "dragStart" || message["cmd"] == "dragLocal" {
            while drag_ends.try_recv().is_ok() {}
            drag = message["drag"].as_str().map(str::to_owned);
        }
        bytes.clear();
        if serde_json::to_writer(&mut bytes, &message).is_err() {
            break;
        }
        bytes.push(b'\n');
        if stdin.write_all(&bytes).is_err() {
            return;
        }
    }
    // Even if the command queue was full, cancel before releaseAll. Swift
    // releases the synthetic button asynchronously over its refusal panel;
    // EOF would terminate the helper before that mouse-up. OLE likewise
    // needs its drag thread to wake and observe cancellation.
    let drag = drag.filter(|tag| !drag_ends.try_iter().any(|id| id == *tag));
    if let Some(tag) = &drag {
        let _ = writeln!(stdin, "{}", json!({"cmd":"dragCancel", "drag":tag}));
    }
    let _ = stdin.write_all(
        concat!(
            "{\"cmd\":\"capture\",\"on\":false}\n",
            "{\"cmd\":\"armReturn\",\"on\":false}\n",
            "{\"cmd\":\"releaseAll\"}\n",
            "{\"cmd\":\"selectInput\",\"restore\":true}\n",
            "{\"cmd\":\"emergencyActive\",\"on\":false}\n",
        )
        .as_bytes(),
    );
    if let Some(tag) = drag {
        let until = Instant::now() + Duration::from_millis(250);
        while let Ok(id) = drag_ends.recv_deadline(until) {
            if id == tag {
                break;
            }
        }
    }
    // EOF makes both native helpers release again, restore the cursor and exit.
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.tx.take();
        let Some(child) = &mut self.child else { return };
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            // Keep stdout flowing until the native cleanup has run.
            self.messages.try_iter().take(512).for_each(drop);
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}
