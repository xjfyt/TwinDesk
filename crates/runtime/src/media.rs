//! TD-013. Media is opt-in per stream, per authenticated desktop session.
//! Keep capture, JPEG decode, playback and helper lifecycle off the GPUI thread.
mod native;

use anyhow::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use flume::{Receiver, Sender};
pub use image::Frame;
use image::{DynamicImage, ImageDecoder, codecs::jpeg::JpegDecoder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::Cursor,
    sync::Arc,
    time::{Duration, Instant},
};
use twindesk_core::Mode;
use uuid::Uuid;

const MAX_BYTES: usize = 360 * 1024;
const BLOCK: usize = 960 * 2 * 2; // 20 ms of signed stereo PCM, 48 kHz LE
const OFFER_TIMEOUT: Duration = Duration::from_secs(45);
const LIVE_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Screen,
    Window,
    Extend,
    Camera,
    Sound,
    Mic,
}

impl Kind {
    pub fn audio(self) -> bool {
        matches!(self, Self::Mic | Self::Sound)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Source {
    pub kind: Kind,
    pub key: String,
    pub name: String,
}

#[derive(Clone, Debug)]
pub enum Action {
    Refresh,
    Offer(Source),
    ExtendWindow(Source),
    Accept(String, Kind),
    Stop(String),
}

pub enum Command {
    Wire(Value),
    Act(Action),
    Mode(Mode),
}

#[derive(Clone)]
pub struct Stream {
    pub id: String,
    pub kind: Kind,
    pub sending: bool,
    pub live: bool,
    /// Local selection only. No window titles or process IDs in invitations.
    pub name: String,
}

#[derive(Clone, Copy)]
pub enum Notice {
    Device,
    Timeout,
    Invalid,
    List,
    Busy,
}

#[derive(Clone, Default)]
pub struct View {
    pub ready: bool,
    pub local_helper: bool,
    pub peer_audio: bool,
    pub active: bool,
    pub listing: bool,
    pub sources: Arc<Vec<Source>>,
    pub streams: Vec<Stream>,
    pub frame: Option<Arc<image::Frame>>,
    pub notice: Option<Notice>,
}

enum Sample {
    List(Option<Vec<Source>>),
    Data(String, Vec<u8>),
    Failed(String),
}

struct Channel {
    stream: Stream,
    local: Option<Source>,
    worker: Option<native::Worker>,
    seen: Instant,
    heartbeat: Instant,
    last_frame: Option<Instant>,
    audio_budget: u8,
    previous_video: Vec<u8>,
    seq: u64,
    acknowledged: u64,
}

impl Channel {
    fn new(id: String, kind: Kind, local: Option<Source>) -> Self {
        Self {
            stream: Stream {
                id,
                kind,
                sending: local.is_some(),
                live: false,
                name: local.as_ref().map(|s| s.name.clone()).unwrap_or_default(),
            },
            local,
            worker: None,
            seen: Instant::now(),
            heartbeat: Instant::now(),
            last_frame: None,
            audio_budget: 0,
            previous_video: vec![],
            seq: 0,
            acknowledged: 0,
        }
    }

    fn ack(&mut self, tx: &Sender<Value>) {
        let seq = if self.stream.sending { 0 } else { self.seq };
        if tx
            .try_send(json!({"t":"media.ack","id":self.stream.id,"seq":seq}))
            .is_ok()
        {
            self.heartbeat = Instant::now();
        }
    }
}

struct Session {
    view: View,
    dirty: bool,
    channels: Vec<Channel>,
    mode: Mode,
    list: Option<(native::Worker, Instant)>,
    wire: Sender<Value>,
    samples: Sender<Sample>,
}

fn defaults() -> Vec<Source> {
    let mut kinds = vec![Kind::Screen, Kind::Camera, Kind::Sound, Kind::Mic];
    if cfg!(target_os = "macos") {
        kinds.push(Kind::Extend);
    }
    kinds
        .into_iter()
        .map(|kind| Source {
            kind,
            key: "default".into(),
            name: String::new(),
        })
        .collect()
}

fn decode(data: &[u8]) -> Option<image::Frame> {
    let mut decoder = JpegDecoder::new(Cursor::new(data)).ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(1280);
    limits.max_image_height = Some(720);
    limits.max_alloc = Some(12 * 1024 * 1024);
    decoder.set_limits(limits).ok()?;
    let mut rgba = DynamicImage::from_decoder(decoder).ok()?.into_rgba8();
    // GPUI expects BGRA. Convert once on the media worker, not on every redraw.
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(image::Frame::new(rgba))
}

impl Session {
    fn new(wire: Sender<Value>, samples: Sender<Sample>) -> Self {
        Self {
            view: View {
                sources: Arc::new(defaults()),
                local_helper: cfg!(any(windows, target_os = "macos")) && native::path().is_file(),
                ..View::default()
            },
            dirty: false,
            channels: vec![],
            mode: Mode::Home,
            list: None,
            wire,
            samples,
        }
    }

    fn busy(&self, kind: Kind, sending: bool) -> bool {
        self.channels
            .iter()
            .any(|c| c.stream.sending == sending && c.stream.kind.audio() == kind.audio())
    }

    fn position(&self, id: &str) -> Option<usize> {
        self.channels.iter().position(|c| c.stream.id == id)
    }

    fn notice(&mut self, notice: Option<Notice>) {
        self.view.notice = notice;
        self.dirty = true;
    }

    fn stop(&mut self, i: usize, notify_peer: bool, why: Option<Notice>) {
        let c = self.channels.remove(i);
        if !c.stream.sending && !c.stream.kind.audio() {
            self.view.frame = None;
        }
        if notify_peer {
            let _ = self
                .wire
                .try_send(json!({"t":"media.stop", "id":c.stream.id}));
        }
        self.notice(why);
        // Dropping the channel kills and reaps its local helper synchronously.
    }

    fn act(&mut self, action: Action) {
        if let Action::Stop(id) = action {
            if let Some(i) = self.position(&id) {
                self.stop(i, true, None);
            }
            return;
        }
        if self.mode != Mode::Home || !self.view.ready {
            return;
        }
        let extend = matches!(action, Action::ExtendWindow(_));
        match action {
            Action::Refresh if self.view.local_helper && self.list.is_none() => {
                match native::Worker::list(self.samples.clone()) {
                    Ok(worker) => {
                        self.list = Some((worker, Instant::now()));
                        self.view.listing = true;
                        self.notice(None);
                    }
                    Err(_) => self.notice(Some(Notice::List)),
                }
            }
            Action::Offer(mut source) | Action::ExtendWindow(mut source)
                if self.view.local_helper
                    && (!source.kind.audio() || self.view.peer_audio)
                    && self.view.sources.contains(&source)
                    && !self.busy(source.kind, true) =>
            {
                if extend {
                    if !cfg!(target_os = "macos") || source.kind != Kind::Window {
                        return;
                    }
                    source.kind = Kind::Extend;
                }
                let id = Uuid::new_v4().simple().to_string();
                if self
                    .wire
                    .try_send(json!({"t":"media.offer","id":id,"kind":source.kind}))
                    .is_err()
                {
                    self.notice(Some(Notice::Busy));
                    return;
                }
                self.channels
                    .push(Channel::new(id, source.kind, Some(source)));
                self.notice(None);
            }
            Action::Accept(id, kind) => {
                let Some(i) = self.position(&id) else { return };
                let c = &mut self.channels[i];
                // A stale button cannot approve a replacement invitation of
                // another kind, even if a peer reuses the same wire id.
                if c.stream.kind != kind
                    || c.stream.sending
                    || c.stream.live
                    || c.seen.elapsed() >= OFFER_TIMEOUT
                {
                    return;
                }
                if c.stream.kind.audio() {
                    let Ok(worker) = native::Worker::play(id.clone(), self.samples.clone()) else {
                        self.stop(i, true, Some(Notice::Device));
                        return;
                    };
                    c.worker = Some(worker);
                }
                if self
                    .wire
                    .try_send(json!({"t":"media.accept","id":id}))
                    .is_err()
                {
                    self.stop(i, true, Some(Notice::Busy));
                    return;
                }
                c.stream.live = true;
                c.seen = Instant::now();
                self.notice(None);
            }
            _ => {}
        }
    }

    fn wire(&mut self, msg: Value) {
        let Some(t) = msg["t"].as_str() else { return };
        if t == "media.hello" && msg["desktop"] == 1 && !self.view.ready {
            self.view.ready = true;
            self.view.peer_audio = msg["audio"] == true;
            self.dirty = true;
            return;
        }
        if !self.view.ready {
            return;
        }
        let Some(id) = msg["id"]
            .as_str()
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            return;
        };
        if t == "media.offer" {
            let Ok(kind) = serde_json::from_value::<Kind>(msg["kind"].clone()) else {
                return;
            };
            if self.position(id).is_some() {
                return;
            }
            if self.busy(kind, false) || (kind.audio() && !self.view.local_helper) {
                let _ = self.wire.try_send(json!({"t":"media.stop","id":id}));
                return;
            }
            self.channels.push(Channel::new(id.into(), kind, None));
            self.dirty = true;
            return;
        }
        let Some(i) = self.position(id) else { return };
        let c = &mut self.channels[i];
        match t {
            "media.stop" => self.stop(i, false, None),
            "media.accept" if c.stream.sending && !c.stream.live => {
                if self.mode != Mode::Home || c.seen.elapsed() >= OFFER_TIMEOUT {
                    self.stop(i, true, Some(Notice::Timeout));
                    return;
                }
                let Some(source) = &c.local else { return };
                let Ok(worker) = native::Worker::capture(id.into(), source, self.samples.clone())
                else {
                    self.stop(i, true, Some(Notice::Device));
                    return;
                };
                c.worker = Some(worker);
                c.stream.live = true;
                c.seen = Instant::now();
                self.notice(None);
            }
            "media.ack" if c.stream.live => {
                let Some(seq) = msg["seq"].as_u64().filter(|seq| *seq <= c.seq) else {
                    return;
                };
                c.seen = Instant::now();
                c.acknowledged = seq.max(c.acknowledged);
            }
            "media.frame" | "media.audio" if !c.stream.sending && c.stream.live => {
                let audio = c.stream.kind.audio();
                let Some(seq) = msg["seq"].as_u64().filter(|seq| *seq > c.seq) else {
                    return;
                };
                if audio != (t == "media.audio") {
                    return;
                }
                c.seq = seq;
                c.seen = Instant::now();
                // Bound decode cost even for an authenticated but misbehaving desktop.
                // Microphone drivers deliver bursts. Permit a short batch of
                // audio instead of dropping every packet after its first one.
                let gap = Duration::from_millis(if audio { 100 } else { 60 });
                if c.last_frame.is_none_or(|at| at.elapsed() >= gap) {
                    c.last_frame = Some(c.seen);
                    c.audio_budget = if audio { 8 } else { 1 };
                }
                if c.audio_budget == 0 {
                    c.ack(&self.wire);
                    return;
                }
                c.audio_budget -= 1;
                let max = if audio { BLOCK } else { MAX_BYTES };
                let Some(data) = msg["data"]
                    .as_str()
                    .filter(|s| s.len() <= max.div_ceil(3) * 4)
                    .and_then(|s| STANDARD.decode(s).ok())
                    .filter(|b| {
                        if audio {
                            b.len() == BLOCK
                        } else {
                            b.len() <= MAX_BYTES
                        }
                    })
                else {
                    self.stop(i, true, Some(Notice::Invalid));
                    return;
                };
                if audio {
                    if let Some(worker) = &c.worker {
                        worker.write(data);
                    }
                } else {
                    let Some(frame) = decode(&data) else {
                        self.stop(i, true, Some(Notice::Invalid));
                        return;
                    };
                    self.view.frame = Some(Arc::new(frame));
                    self.dirty = true;
                }
                c.ack(&self.wire);
            }
            _ => {}
        }
    }

    fn sample(&mut self, sample: Sample) {
        match sample {
            Sample::List(items) => {
                self.list = None;
                self.view.listing = false;
                let mut sources = defaults();
                if let Some(items) = items {
                    sources.extend(
                        items
                            .into_iter()
                            .filter(|item| {
                                matches!(item.kind, Kind::Screen | Kind::Window)
                                    && !item.name.is_empty()
                                    && item.key.len() <= 96
                                    && item.name.len() <= 512
                            })
                            .take(64),
                    );
                    self.notice(None);
                } else {
                    self.notice(Some(Notice::List));
                }
                self.view.sources = Arc::new(sources);
            }
            Sample::Failed(id) => {
                if let Some(i) = self.position(&id) {
                    self.stop(i, true, Some(Notice::Device));
                }
            }
            Sample::Data(id, data) => {
                let Some(i) = self.position(&id) else { return };
                let c = &mut self.channels[i];
                let audio = c.stream.kind.audio();
                // Reserve headroom for keyboard and clipboard. No retransmission
                // queue and at most two video frames or six audio blocks in flight.
                if !c.stream.sending
                    || !c.stream.live
                    || self.wire.len() >= if audio { 8 } else { 4 }
                    || (!audio
                        && c.previous_video == data
                        && c.last_frame
                            .is_some_and(|at| at.elapsed() < Duration::from_secs(2)))
                    || c.seq - c.acknowledged >= if audio { 6 } else { 2 }
                {
                    return;
                }
                let t = if audio { "media.audio" } else { "media.frame" };
                let seq = c.seq + 1;
                if self
                    .wire
                    .try_send(json!({"t":t,"id":id,"seq":seq,"data":STANDARD.encode(&data)}))
                    .is_ok()
                {
                    c.seq = seq;
                    if !audio {
                        c.previous_video = data;
                        c.last_frame = Some(Instant::now());
                    }
                }
            }
        }
    }

    fn tick(&mut self) {
        if self
            .list
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() > LIVE_TIMEOUT)
        {
            self.list = None;
            self.view.listing = false;
            self.notice(Some(Notice::List));
        }
        for i in (0..self.channels.len()).rev() {
            let c = &mut self.channels[i];
            if c.seen.elapsed()
                >= if c.stream.live {
                    LIVE_TIMEOUT
                } else {
                    OFFER_TIMEOUT
                }
            {
                self.stop(i, true, Some(Notice::Timeout));
            } else if c.worker.as_mut().is_some_and(native::Worker::ended) {
                self.stop(i, true, Some(Notice::Device));
            } else if c.stream.live && c.heartbeat.elapsed() >= Duration::from_secs(2) {
                c.ack(&self.wire);
            }
        }
    }
}

pub fn run(
    commands: Receiver<Command>,
    events: Sender<View>,
    outgoing: Sender<Value>,
) -> Result<()> {
    if std::env::var_os("TWINDESK_MACHINE_DIR").is_some() {
        while commands.recv().is_ok() {}
        return Ok(());
    }
    let (tx, rx) = flume::bounded(4);
    let mut s = Session::new(outgoing, tx);
    // Linux can view pictures. Offer audio playback only with a packaged helper.
    s.wire.send_timeout(
        json!({"t":"media.hello","desktop":1,"audio":s.view.local_helper}),
        Duration::from_millis(250),
    )?;
    enum Next {
        Command(Command),
        Sample(Sample),
        Done,
    }
    while !commands.is_disconnected() && !events.is_disconnected() && !s.wire.is_disconnected() {
        s.tick();
        if s.dirty && events.is_empty() {
            s.view.streams = s.channels.iter().map(|c| c.stream.clone()).collect();
            s.view.active = s.view.streams.iter().any(|c| c.sending && c.live);
            s.dirty = events.try_send(s.view.clone()).is_err();
        }
        let next = flume::Selector::new()
            .recv(&commands, |r| r.map(Next::Command).unwrap_or(Next::Done))
            .recv(&rx, |r| r.map(Next::Sample).unwrap_or(Next::Done))
            .wait_timeout(Duration::from_millis(if s.dirty { 10 } else { 200 }));
        if commands.is_disconnected() {
            break;
        }
        match next {
            Ok(Next::Command(Command::Wire(msg))) => s.wire(msg),
            Ok(Next::Command(Command::Act(action))) => s.act(action),
            Ok(Next::Command(Command::Mode(mode))) => s.mode = mode,
            Ok(Next::Sample(sample)) => s.sample(sample),
            Ok(Next::Done) => break,
            Err(_) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
