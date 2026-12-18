//! Explicit, session-bound gamepad forwarding. The native client receives
//! exactly twelve bytes per sample. No remote command or path crosses this API.
use super::Worker;
use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use flume::{Receiver, Sender};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const INVITE: Duration = Duration::from_secs(25);
const SAMPLE: Duration = Duration::from_millis(8);
const HEARTBEAT: Duration = Duration::from_millis(250);
const SILENCE: Duration = Duration::from_millis(1200);
const FEEDBACK: Duration = Duration::from_millis(32);
#[cfg(any(windows, test))]
const MOTOR_GUARD: Duration = Duration::from_millis(350);

// A separate deadline keeps a stalled input thread from leaving motors on.
struct Motors {
    tx: Option<Sender<[u8; 2]>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Motors {
    #[cfg(any(windows, test))]
    fn start(mut apply: impl FnMut([u8; 2]) + Send + 'static) -> Result<Self> {
        let (tx, rx) = flume::bounded(1);
        let worker = thread::Builder::new()
            .name("gamepad-rumble".into())
            .spawn(move || {
                let mut running = false;
                loop {
                    let level = if running {
                        match rx.recv_timeout(MOTOR_GUARD) {
                            Ok(v) => v,
                            Err(flume::RecvTimeoutError::Timeout) => [0, 0],
                            Err(flume::RecvTimeoutError::Disconnected) => break,
                        }
                    } else if let Ok(v) = rx.recv() {
                        v
                    } else {
                        break;
                    };
                    if rx.is_disconnected() {
                        break;
                    }
                    apply(level);
                    running = level != [0, 0];
                }
                if running {
                    apply([0, 0]);
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            thread: Some(worker),
        })
    }
}

impl Drop for Motors {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Default)]
struct Feedback {
    levels: [u8; 2],
    last_sent: [u8; 2],
    last_sample: Option<Instant>,
    last_write: Option<Instant>,
    seq: u64,
}

impl Feedback {
    fn sample(&mut self, raw: u32, now: Instant) -> Option<[u8; 2]> {
        if raw != 0 {
            self.levels = [raw as u8, (raw >> 8) as u8];
            self.last_sample = Some(now);
        } else if self
            .last_sample
            .is_some_and(|at| now.duration_since(at) >= Duration::from_secs(1))
        {
            self.levels = [0, 0];
        }
        if self.levels == self.last_sent
            && (self.levels == [0, 0]
                || self
                    .last_write
                    .is_some_and(|at| now.duration_since(at) < Duration::from_millis(120)))
        {
            return None;
        }
        self.last_sent = self.levels;
        self.last_write = Some(now);
        self.seq += 1;
        Some(self.levels)
    }

    fn read(&mut self, m: &Value, now: Instant) -> Option<[u8; 2]> {
        let seq = m["seq"].as_u64().filter(|n| *n > self.seq)?;
        let levels = [
            u8::try_from(m["left"].as_u64()?).ok()?,
            u8::try_from(m["right"].as_u64()?).ok()?,
        ];
        self.seq = seq;
        if levels != [0, 0]
            && self
                .last_write
                .is_some_and(|at| now.duration_since(at) < FEEDBACK)
        {
            return None;
        }
        if levels == [0, 0] && self.levels == levels {
            return None;
        }
        self.last_write = Some(now);
        self.levels = levels;
        Some(levels)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DirectPad {
    #[default]
    Idle,
    Waiting,
    Incoming,
    Starting,
    Sending,
    Receiving,
}

impl DirectPad {
    pub fn exclusive(self) -> bool {
        !matches!(self, Self::Idle | Self::Incoming)
    }
}

#[cfg(windows)]
use super::gamepad::snapshot;
#[cfg(not(windows))]
fn snapshot(_: u32) -> Option<[u8; 12]> {
    None
}

pub(super) struct Channel {
    id: Uuid,
    index: u32,
    last: Option<[u8; 12]>,
    seq: u64,
    next: Instant,
    deadline: Instant,
    beat: Instant,
    sink: Option<Sink>,
    motors: Option<Motors>,
    feedback: Feedback,
}

impl Channel {
    pub(super) fn new(id: Uuid, index: u32) -> Self {
        let now = Instant::now();
        Self {
            id,
            index,
            last: None,
            seq: 0,
            next: now + INVITE,
            deadline: now + INVITE,
            beat: now,
            sink: None,
            motors: None,
            feedback: Feedback::default(),
        }
    }

    pub fn wait(&self) -> Duration {
        self.next
            .min(self.deadline)
            .saturating_duration_since(Instant::now())
    }
}

struct Sink {
    child: Child,
    ready: Receiver<()>,
    tx: Option<Sender<[u8; 12]>>,
    feedback: Arc<AtomicU32>,
}

impl Sink {
    fn open(path: &Path, ds4: bool, feedback: bool) -> Result<Self> {
        let mut cmd = Command::new(path);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000).arg("feed");
        }
        if feedback {
            cmd.arg(if ds4 { "ds4" } else { "xbox" }).arg("rumble");
        } else if ds4 {
            cmd.arg("ds4");
        }
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let (tx, rx) = flume::bounded::<[u8; 12]>(8);
        let (started, ready) = flume::bounded(1);
        let latest = Arc::new(AtomicU32::new(0));
        let mut sink = Self {
            child,
            ready,
            tx: Some(tx),
            feedback: latest.clone(),
        };
        let mut out = sink.child.stdout.take().context("无法获取手柄就绪状态")?;
        let mut input = sink.child.stdin.take().context("无法写入手柄状态")?;
        thread::Builder::new()
            .name("gamepad-feed".into())
            .spawn(move || {
                let mut marker = [0u8; 5];
                if out.read_exact(&mut marker).is_err()
                    || &marker != b"ready"
                    || started.send(()).is_err()
                {
                    return;
                }
                if feedback {
                    let _ = thread::Builder::new()
                        .name("gamepad-output".into())
                        .spawn(move || {
                            let mut bytes = [0; 2];
                            while out.read_exact(&mut bytes).is_ok() {
                                latest.store(
                                    0x10000 | u32::from(u16::from_le_bytes(bytes)),
                                    Ordering::Relaxed,
                                );
                            }
                            latest.store(0x10000, Ordering::Relaxed);
                        });
                }
                // Independently neutralize the pad if the input worker stalls.
                while let Ok(frame) = rx.recv_timeout(SILENCE) {
                    if rx.is_disconnected() || input.write_all(&frame).is_err() {
                        break;
                    }
                }
                let _ = input.write_all(&[0; 12]);
            })?;
        Ok(sink)
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        self.tx.take();
        let end = Instant::now() + Duration::from_millis(250);
        while Instant::now() < end {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn parse_frame(data: &Value) -> Option<[u8; 12]> {
    let data = data.as_str().filter(|s| s.len() == 16)?;
    let mut frame = [0; 12];
    if B64.decode_slice(data, &mut frame).ok()? != 12 || frame[1] & 0xc0 != 0 {
        return None;
    }
    Some(frame)
}

impl Worker {
    fn pad_path(&self) -> Option<PathBuf> {
        let helper = self.path.as_ref().filter(|p| p.is_absolute())?;
        Some(helper.with_file_name(if cfg!(windows) {
            "twindesk-pad.exe"
        } else {
            "twindesk-pad"
        }))
    }

    pub(super) fn pad_available(&self) -> bool {
        cfg!(any(windows, target_os = "linux"))
            && self.ready()
            && self.ordinary_desktop()
            && self.settings.enabled
            && self.settings.driven
            && !self.controls.locked
            && self.pad_path().is_some_and(|p| p.is_file())
    }

    pub(super) fn pad_authorized(&self) -> bool {
        self.ready()
            && self.ordinary_desktop()
            && self.settings.enabled
            && self.path.is_some()
            && !self.controls.locked
            && self.peer.linked
            && self.peer.mouse
            && self.route.is_none()
            && match self.controls.direct {
                DirectPad::Waiting | DirectPad::Sending => {
                    self.settings.drive && self.peer.driven && self.peer.direct_pad
                }
                DirectPad::Incoming | DirectPad::Starting | DirectPad::Receiving => {
                    self.settings.driven && self.peer.drive
                }
                DirectPad::Idle => false,
            }
    }

    fn pad_state(&mut self, stage: DirectPad) {
        if stage == DirectPad::Idle {
            self.controls.feedback_requested = false;
            self.controls.feedback_enabled = false;
        }
        self.controls.direct = stage;
        self.controls.pad_token = self.direct.as_ref().map_or(0, |c| c.id.as_u128());
        self.publish_controls();
    }

    pub(super) fn request_direct(&mut self, feedback: bool) -> Result<()> {
        if self.direct.is_some()
            || !self.can_drive()
            || !self.peer.direct_pad
            || !self.ordinary_desktop()
            || !self.settings.enabled
            || !self.peer.mouse
            || (feedback && (!cfg!(windows) || !self.peer.pad_feedback))
        {
            return Ok(());
        }
        let Some(index) = (0..4).find(|&i| {
            snapshot(i).is_some_and(|state| state[..2] == [0, 0] && state[10..] == [0, 0])
        }) else {
            self.status("请连接 XInput 手柄并松开按钮与扳机后重试");
            return Ok(());
        };
        let id = Uuid::new_v4();
        self.direct = Some(Channel::new(id, index));
        self.controls.feedback_requested = feedback;
        self.pad_state(DirectPad::Waiting);
        self.configure()?;
        self.send(json!({"t":"kvm.pad","op":"offer","id":id.to_string(),"rumble":feedback}))
    }

    pub(super) fn approve_direct(&mut self, token: u128, ds4: bool) -> Result<()> {
        if self.controls.direct != DirectPad::Incoming
            || self.controls.pad_token != token
            || !self.pad_authorized()
        {
            return Ok(());
        }
        let Some(link) = self.direct.as_ref() else {
            return Ok(());
        };
        if Instant::now() >= link.deadline || !self.pad_available() {
            return self.close_direct(true);
        }
        let Some(sink) = self
            .pad_path()
            .and_then(|p| Sink::open(&p, ds4, self.controls.feedback_enabled).ok())
        else {
            self.status("无法启动本机虚拟手柄助手");
            return self.close_direct(true);
        };
        if let Some(link) = &mut self.direct {
            link.sink = Some(sink);
            link.next = Instant::now();
            link.deadline = link.next + Duration::from_secs(4);
        }
        self.pad_state(DirectPad::Starting);
        self.configure()
    }

    pub(super) fn close_direct(&mut self, tell_peer: bool) -> Result<()> {
        let Some(link) = self.direct.take() else {
            return Ok(());
        };
        let id = link.id;
        let exclusive = self.controls.direct.exclusive();
        drop(link);
        self.pad_state(DirectPad::Idle);
        if tell_peer {
            self.send(json!({"t":"kvm.pad","op":"close","id":id.to_string()}))?;
        }
        if exclusive && self.helper.is_some() {
            self.native(json!({"cmd":"emergencyActive","on":false}))?;
            self.configure()?;
        }
        Ok(())
    }

    pub(super) fn pad_wire(&mut self, m: &Value) -> Result<()> {
        let Some(id) = m["id"]
            .as_str()
            .filter(|s| s.len() == 36)
            .and_then(|s| Uuid::parse_str(s).ok())
            .filter(|id| !id.is_nil())
        else {
            return Ok(());
        };
        let op = m["op"].as_str().unwrap_or_default();
        if op == "offer" {
            if self.direct.is_none()
                && self.route.is_none()
                && self.peer.linked
                && self.peer.mouse
                && self.peer.drive
                && self.pad_available()
            {
                self.direct = Some(Channel::new(id, 0));
                self.controls.feedback_requested =
                    cfg!(windows) && self.peer.pad_feedback && m["rumble"] == true;
                self.pad_state(DirectPad::Incoming);
            } else if self.direct.as_ref().is_none_or(|link| link.id != id) {
                self.send(json!({"t":"kvm.pad","op":"close","id":id.to_string()}))?;
            }
            return Ok(());
        }
        if !self.pad_authorized() {
            return Ok(());
        }
        let Some(link) = self.direct.as_mut().filter(|c| c.id == id) else {
            return Ok(());
        };
        let now = Instant::now();
        if now >= link.deadline {
            return self.close_direct(true);
        }
        match (op, self.controls.direct) {
            ("close", _) => {
                if self.controls.direct == DirectPad::Waiting {
                    self.status("对方未接受手柄直通，请检查接收端的虚拟手柄支持");
                }
                self.close_direct(false)?;
            }
            ("accept", DirectPad::Waiting) => {
                #[cfg(windows)]
                if self.controls.feedback_requested && self.peer.pad_feedback && m["rumble"] == true
                {
                    let index = link.index;
                    link.motors =
                        Motors::start(move |levels| crate::gamepad::vibrate(index, levels)).ok();
                    self.controls.feedback_enabled = link.motors.is_some();
                }
                link.next = now;
                link.deadline = now + SILENCE;
                self.pad_state(DirectPad::Sending);
                self.native(json!({"cmd":"emergencyActive","on":true}))?;
            }
            ("alive", DirectPad::Sending) => link.deadline = now + SILENCE,
            ("rumble", DirectPad::Sending) if self.controls.feedback_enabled => {
                if let Some(tx) = link.motors.as_ref().and_then(|m| m.tx.as_ref())
                    && let Some(levels) = link.feedback.read(m, now)
                    && tx.try_send(levels).is_err()
                {
                    link.motors.take();
                    self.controls.feedback_enabled = false;
                    self.publish_controls();
                }
            }
            ("state", DirectPad::Receiving) => {
                let Some(frame) = parse_frame(&m["data"]) else {
                    return self.close_direct(true);
                };
                if link.seq.checked_add(1) != m["seq"].as_u64() || link.seq == u64::MAX {
                    return self.close_direct(true);
                }
                let tx = link.sink.as_ref().and_then(|s| s.tx.as_ref());
                if tx.is_none_or(|tx| tx.try_send(frame).is_err()) {
                    return self.close_direct(true);
                }
                link.seq += 1;
                link.deadline = now + SILENCE;
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn tick_direct(&mut self) -> Result<()> {
        let now = Instant::now();
        if !self.pad_authorized() {
            return self.close_direct(true);
        }
        let Some(link) = &mut self.direct else {
            return Ok(());
        };
        if now >= link.deadline {
            self.status("手柄直通等待超时，已停止");
            return self.close_direct(true);
        }
        if now < link.next {
            return Ok(());
        }
        if link
            .sink
            .as_mut()
            .is_some_and(|s| !matches!(s.child.try_wait(), Ok(None)))
        {
            self.status(if cfg!(windows) {
                "虚拟手柄未连接，请检查本机是否已有可用的 ViGEmBus"
            } else {
                "虚拟手柄未连接，请检查本机 /dev/uinput 访问权限"
            });
            return self.close_direct(true);
        }
        let id = link.id;
        match self.controls.direct {
            DirectPad::Starting => {
                link.next = now + Duration::from_millis(20);
                if link
                    .sink
                    .as_ref()
                    .is_some_and(|s| s.ready.try_recv().is_ok())
                {
                    link.deadline = now + SILENCE;
                    self.pad_state(DirectPad::Receiving);
                    self.native(json!({"cmd":"emergencyActive","on":true}))?;
                    self.send(json!({"t":"kvm.pad","op":"accept","id":id.to_string(),"rumble":self.controls.feedback_enabled}))?;
                }
            }
            DirectPad::Receiving => {
                link.next = now
                    + if self.controls.feedback_enabled {
                        FEEDBACK
                    } else {
                        HEARTBEAT
                    };
                let alive = now >= link.beat;
                if alive {
                    link.beat = now + HEARTBEAT;
                }
                if self.controls.feedback_enabled
                    && self.outgoing.len() < 8
                    && let Some(sink) = &link.sink
                    && let Some([left, right]) = link
                        .feedback
                        .sample(sink.feedback.swap(0, Ordering::Relaxed), now)
                {
                    let seq = link.feedback.seq;
                    self.send(json!({"t":"kvm.pad","op":"rumble","id":id.to_string(),"seq":seq,"left":left,"right":right}))?;
                }
                if alive {
                    self.send(json!({"t":"kvm.pad","op":"alive","id":id.to_string()}))?;
                }
            }
            DirectPad::Sending => {
                link.next = now + SAMPLE;
                let Some(state) = snapshot(link.index) else {
                    self.status("本机手柄已断开，已停止直通");
                    return self.close_direct(true);
                };
                if link.last != Some(state) || now >= link.beat {
                    if self.outgoing.len() >= 16 {
                        return self.close_direct(true);
                    }
                    link.last = Some(state);
                    link.seq += 1;
                    link.beat = now + HEARTBEAT;
                    let seq = link.seq;
                    self.send(json!({"t":"kvm.pad","op":"state","id":id.to_string(),"seq":seq,"data":B64.encode(state)}))?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[test]
fn reports_are_fixed_size_and_reserved_buttons_are_rejected() {
    let neutral = [0; 12];
    assert_eq!(parse_frame(&json!(B64.encode(neutral))), Some(neutral));
    assert_eq!(parse_frame(&json!(B64.encode([0; 11]))), None);
    assert_eq!(parse_frame(&json!(B64.encode([255; 12]))), None);
}

#[test]
fn feedback_rejects_duplicates_caps_rate_and_allows_an_immediate_stop() {
    let mut feedback = Feedback::default();
    let now = Instant::now();
    let frame = |seq, left| json!({"seq":seq,"left":left,"right":0});
    assert_eq!(feedback.read(&frame(1, 255), now), Some([255, 0]));
    assert_eq!(feedback.read(&frame(2, 100), now), None);
    assert_eq!(feedback.read(&frame(3, 0), now), Some([0, 0]));
    assert_eq!(feedback.read(&frame(1, 255), now + FEEDBACK), None);
    assert_eq!(feedback.read(&frame(4, 256), now + FEEDBACK), None);
    let mut receiver = Feedback::default();
    assert_eq!(receiver.sample(0x10203, now), Some([3, 2]));
    assert_eq!(
        receiver.sample(0, now + Duration::from_secs(1)),
        Some([0, 0])
    );
}

#[test]
fn stalled_or_closed_motor_channel_neutralizes_without_hardware() {
    let (tx, rx) = flume::bounded(8);
    let motors = Motors::start(move |m| tx.send(m).unwrap()).unwrap();
    let next = || rx.recv_timeout(Duration::from_secs(2)).unwrap();
    motors.tx.as_ref().unwrap().send([10, 20]).unwrap();
    assert_eq!(next(), [10, 20]);
    assert_eq!(next(), [0, 0]);
    motors.tx.as_ref().unwrap().send([1, 2]).unwrap();
    assert_eq!(next(), [1, 2]);
    drop(motors);
    assert_eq!(next(), [0, 0]);
}
