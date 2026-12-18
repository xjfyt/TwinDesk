//! TD-013. Media is opt-in per stream, per authenticated desktop session.
//! Keep capture, JPEG decode, playback and helper lifecycle off the GPUI thread.
mod native;
mod outputs;
mod rate;
pub use native::display_status;
pub use rate::{Quality, VideoStats};

use anyhow::Result;
use base64_simd::STANDARD;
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

/// Local read-only PnP observation. Never included in session messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DisplayStatus {
    Missing,
    Active,
    Inactive,
    Disabled,
    Restart,
    Problem,
    Multiple,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SourceList {
    Windows {
        mtt: DisplayStatus,
        sources: Vec<Source>,
    },
    // macOS and previous Windows helper versions return a flat array.
    Legacy(Vec<Source>),
}

impl Source {
    pub fn requests_display(&self) -> bool {
        cfg!(windows) && self.kind == Kind::Extend && self.key == "sudovda-temporary"
    }

    pub fn move_target(&self) -> bool {
        matches!(self.kind, Kind::Screen | Kind::Extend)
            && self.key != "default"
            && !self.requests_display()
    }
}

#[derive(Clone, Debug)]
pub enum Action {
    Quality(Quality),
    Refresh,
    Offer(Source),
    OfferToApp(Source),
    RefreshOutputs,
    Route(String, Source),
    ExtendWindow(Source),
    MoveWindow {
        id: String,
        target: Source,
        temporary: bool,
    },
    RestoreWindow(String),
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
    /// Local handle used by UI, helper callbacks and the pop-out viewer.
    /// Never use a peer-supplied ID to address these objects.
    pub id: String,
    pub kind: Kind,
    pub sending: bool,
    pub live: bool,
    pub for_app: bool,
    pub video: Option<VideoStats>,
    pub moving: bool,
    pub temporary_display: Option<String>,
    pub creates_display: bool,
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
    Output,
    DisplayChanged,
    TemporaryDisplay,
    MoveFailed,
    MoveSkipped,
}

impl Stream {
    fn helper_error(&self) -> Notice {
        if self.for_app && !self.sending {
            Notice::Output
        } else if self.creates_display {
            Notice::TemporaryDisplay
        } else if cfg!(windows) && self.sending && matches!(self.kind, Kind::Screen | Kind::Extend)
        {
            Notice::DisplayChanged
        } else {
            Notice::Device
        }
    }
}

#[derive(Clone, Default)]
pub struct View {
    pub quality: Quality,
    pub ready: bool,
    pub local_helper: bool,
    pub peer_audio: bool,
    pub peer_camera_output: bool,
    pub peer_audio_output: bool,
    pub active: bool,
    pub listing: bool,
    pub display_status: Option<DisplayStatus>,
    pub sources: Arc<Vec<Source>>,
    pub outputs: Arc<Vec<Source>>,
    pub checked_outputs: bool,
    pub streams: Vec<Stream>,
    pub frame: Option<Arc<image::Frame>>,
    pub notice: Option<Notice>,
}

enum MoveEvent {
    Held,
    Done,
    Skipped,
    Failed,
}

struct Movement {
    token: Uuid,
    target: String,
    worker: native::Worker,
    waiting: Option<Instant>,
}

enum Sample {
    List(Uuid, Option<SourceList>),
    Outputs(Uuid, Option<Vec<Source>>),
    Moved(Uuid, MoveEvent),
    Data(Uuid, Vec<u8>, Instant),
    Decoded(Uuid, Option<Arc<Frame>>),
    Failed(Uuid),
}

struct Channel {
    wire_id: String,
    stream: Stream,
    local: Option<Source>,
    worker: Option<native::Worker>,
    movement: Option<Movement>,
    seen: Instant,
    heartbeat: Instant,
    last_frame: Option<Instant>,
    audio_budget: u8,
    previous_video: Vec<u8>,
    seq: u64,
    acknowledged: u64,
    decoder: Option<Sender<Vec<u8>>>,
    generation: Uuid,
    sent: Option<Instant>,
    rate: rate::Rate,
}

impl Channel {
    fn new(wire_id: String, kind: Kind, local: Option<Source>) -> Self {
        let generation = Uuid::new_v4();
        Self {
            wire_id,
            stream: Stream {
                id: generation.simple().to_string(),
                kind,
                sending: local.is_some(),
                live: false,
                for_app: false,
                video: None,
                moving: false,
                temporary_display: None,
                creates_display: local.as_ref().is_some_and(Source::requests_display),
                name: local.as_ref().map(|s| s.name.clone()).unwrap_or_default(),
            },
            local,
            worker: None,
            movement: None,
            seen: Instant::now(),
            heartbeat: Instant::now(),
            last_frame: None,
            audio_budget: 0,
            previous_video: vec![],
            seq: 0,
            acknowledged: 0,
            decoder: None,
            generation,
            sent: None,
            rate: rate::Rate::new(),
        }
    }

    fn ack(&mut self, tx: &Sender<Value>) {
        let seq = if self.stream.sending { 0 } else { self.seq };
        if tx
            .try_send(json!({"t":"media.ack","id":self.wire_id,"seq":seq}))
            .is_ok()
        {
            self.heartbeat = Instant::now();
        }
    }

    fn adjust_video(&mut self, quality: Quality, control: bool, force: bool) -> bool {
        if !self.stream.sending || !self.stream.live || self.stream.kind.audio() {
            return false;
        }
        let Some(stats) = self.rate.update(Instant::now(), quality, control, force) else {
            return false;
        };
        if self.stream.video.is_none_or(|old| old.tier != stats.tier)
            && let Some(helper) = &self.worker
        {
            helper.quality(stats.tier);
        }
        self.stream.video = Some(stats);
        true
    }

    fn enqueue_video(&mut self, data: Vec<u8>, results: &Sender<Sample>) -> bool {
        // JPEG decoding must never hold up control, audio or the session router.
        // One decoding job and one waiting frame at most. Bind results to a
        // locally generated token: a peer can reuse a wire id after a stop.
        let token = self.generation;
        let decoder = self.decoder.get_or_insert_with(|| {
            let (jobs, input) = flume::bounded::<Vec<u8>>(1);
            let results = results.clone();
            std::thread::spawn(move || {
                while let Ok(bytes) = input.recv() {
                    if input.is_disconnected() {
                        break;
                    }
                    let frame = decode(&bytes).map(Arc::new);
                    if results.send(Sample::Decoded(token, frame)).is_err() {
                        break;
                    }
                }
            });
            jobs
        });
        decoder.try_send(data).is_ok()
    }
}

struct Listing {
    token: Uuid,
    started: Instant,
    outputs: bool,
    // Dropping cancels an unfinished enumeration. Linux may complete inline.
    _worker: Option<native::Worker>,
}

struct Session {
    view: View,
    dirty: bool,
    channels: Vec<Channel>,
    mode: Mode,
    list: Option<Listing>,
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

    fn begin_listing(&mut self, token: Uuid, outputs: bool, worker: Option<native::Worker>) {
        self.list = Some(Listing {
            token,
            started: Instant::now(),
            outputs,
            _worker: worker,
        });
        self.view.listing = true;
        self.notice(None);
    }

    fn finish_listing(&mut self, token: Uuid) -> bool {
        if self.list.as_ref().is_none_or(|list| list.token != token) {
            return false;
        }
        self.list = None;
        self.view.listing = false;
        self.dirty = true;
        true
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
        if c.stream.for_app
            && !c.stream.sending
            && !self
                .channels
                .iter()
                .any(|other| other.stream.for_app && !other.stream.sending && !other.stream.live)
        {
            if self.list.as_ref().is_some_and(|list| list.outputs) {
                self.list = None;
                self.view.listing = false;
            }
            self.view.outputs = Arc::default();
            self.view.checked_outputs = false;
        }
        if notify_peer {
            let _ = self
                .wire
                .try_send(json!({"t":"media.stop", "id":c.wire_id}));
        }
        self.notice(why);
        // Dropping the channel stops capture. A Windows temporary display
        // helper owns asynchronous, bounded cleanup of its monitor.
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
        let for_app = matches!(action, Action::OfferToApp(_));
        match action {
            Action::RestoreWindow(id) => {
                let Some(i) = self.position(&id) else { return };
                let channel = &mut self.channels[i];
                if let Some(movement) = channel.movement.as_mut()
                    && movement.waiting.is_none()
                {
                    movement.worker.request_restore();
                    movement.waiting = Some(Instant::now());
                    channel.stream.moving = true;
                    self.dirty = true;
                }
            }
            Action::MoveWindow {
                id,
                target,
                temporary,
            } if cfg!(windows)
                && self.list.is_none()
                && target.move_target()
                && self.view.sources.contains(&target) =>
            {
                let Some(i) = self.position(&id) else { return };
                let channel = &mut self.channels[i];
                let Some(source) = channel.local.as_ref().filter(|s| {
                    s.kind == Kind::Window && channel.stream.live && channel.movement.is_none()
                }) else {
                    return;
                };
                let token = Uuid::new_v4();
                match native::Worker::move_window(
                    source,
                    &target,
                    token,
                    temporary,
                    self.samples.clone(),
                ) {
                    Ok(worker) => {
                        channel.movement = Some(Movement {
                            token,
                            target: target.name,
                            worker,
                            waiting: Some(Instant::now()),
                        });
                        channel.stream.moving = true;
                        self.notice(None);
                    }
                    Err(_) => self.notice(Some(Notice::MoveFailed)),
                }
            }
            Action::Quality(quality) => {
                self.view.quality = quality;
                for channel in &mut self.channels {
                    channel.adjust_video(quality, false, true);
                }
                self.dirty = true;
            }
            Action::RefreshOutputs
                if self.list.is_none()
                    && self
                        .channels
                        .iter()
                        .any(|c| c.stream.for_app && !c.stream.sending && !c.stream.live) =>
            {
                self.view.outputs = Arc::default();
                self.view.checked_outputs = false;
                let token = Uuid::new_v4();
                match native::Worker::outputs(token, self.samples.clone()) {
                    Ok(worker) => self.begin_listing(token, true, worker),
                    Err(_) => self.notice(Some(Notice::Output)),
                }
            }
            Action::Refresh if self.view.local_helper && self.list.is_none() => {
                self.view.display_status = None;
                let token = Uuid::new_v4();
                match native::Worker::list(token, self.samples.clone()) {
                    Ok(worker) => self.begin_listing(token, false, Some(worker)),
                    Err(_) => self.notice(Some(Notice::List)),
                }
            }
            Action::Offer(mut source)
            | Action::ExtendWindow(mut source)
            | Action::OfferToApp(mut source)
                if self.view.local_helper
                    && (for_app || !source.kind.audio() || self.view.peer_audio)
                    && self.view.sources.contains(&source)
                    && !self.busy(source.kind, true) =>
            {
                if for_app && !self.view.can_offer_to_app(source.kind) {
                    return;
                }
                if extend {
                    if !cfg!(target_os = "macos") || source.kind != Kind::Window {
                        return;
                    }
                    source.kind = Kind::Extend;
                }
                let id = Uuid::new_v4().simple().to_string();
                if self
                    .wire
                    .try_send(
                        json!({"t":"media.offer","id":id,"kind":source.kind,"forApp":for_app}),
                    )
                    .is_err()
                {
                    self.notice(Some(Notice::Busy));
                    return;
                }
                let mut channel = Channel::new(id, source.kind, Some(source));
                channel.stream.for_app = for_app;
                self.channels.push(channel);
                self.notice(None);
            }
            Action::Accept(_, _) | Action::Route(_, _) => {
                let (id, kind, output) = match action {
                    Action::Accept(id, kind) => (id, kind, None),
                    Action::Route(id, device) if self.view.outputs.contains(&device) => {
                        (id, device.kind, Some(device))
                    }
                    _ => return,
                };
                let Some(i) = self.position(&id) else { return };
                let c = &mut self.channels[i];
                // A stale button cannot approve a replacement invitation of
                // another kind, even if a peer reuses the same wire id.
                if c.stream.kind != kind
                    || c.stream.for_app != output.is_some()
                    || c.stream.sending
                    || c.stream.live
                    || c.seen.elapsed() >= OFFER_TIMEOUT
                {
                    return;
                }
                if let Some(output) = output {
                    let Ok(worker) =
                        native::Worker::route(c.generation, &output, self.samples.clone())
                    else {
                        self.notice(Some(Notice::Output));
                        return;
                    };
                    c.stream.name = output.name;
                    c.worker = Some(worker);
                } else if c.stream.kind.audio() {
                    let Ok(worker) = native::Worker::play(c.generation, self.samples.clone())
                    else {
                        self.stop(i, true, Some(Notice::Device));
                        return;
                    };
                    c.worker = Some(worker);
                }
                if self
                    .wire
                    .try_send(json!({"t":"media.accept","id":c.wire_id,"forApp":c.stream.for_app}))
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
            self.view.peer_camera_output = msg["cameraOutput"] == true;
            self.view.peer_audio_output = msg["micOutput"] == true;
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
            if self.channels.iter().any(|c| c.wire_id == id) {
                return;
            }
            let for_app = msg["forApp"] == true;
            if self.busy(kind, false)
                || (for_app && !self.view.supports_output(kind))
                || (!for_app && kind.audio() && !self.view.local_helper)
            {
                let _ = self.wire.try_send(json!({"t":"media.stop","id":id}));
                return;
            }
            let mut channel = Channel::new(id.into(), kind, None);
            channel.stream.for_app = for_app;
            self.channels.push(channel);
            self.dirty = true;
            return;
        }
        let Some(i) = self.channels.iter().position(|c| c.wire_id == id) else {
            return;
        };
        let c = &mut self.channels[i];
        match t {
            "media.stop" => self.stop(i, false, None),
            "media.accept" if c.stream.sending && !c.stream.live => {
                if c.stream.for_app != (msg["forApp"] == true) {
                    return;
                }
                if self.mode != Mode::Home || c.seen.elapsed() >= OFFER_TIMEOUT {
                    self.stop(i, true, Some(Notice::Timeout));
                    return;
                }
                let Some(source) = &c.local else { return };
                let Ok(worker) =
                    native::Worker::capture(c.generation, source, self.samples.clone())
                else {
                    self.stop(i, true, Some(Notice::Device));
                    return;
                };
                c.worker = Some(worker);
                c.stream.live = true;
                c.seen = Instant::now();
                c.adjust_video(self.view.quality, false, true);
                self.notice(None);
            }
            "media.ack" if c.stream.live => {
                let Some(seq) = msg["seq"].as_u64().filter(|seq| *seq <= c.seq) else {
                    return;
                };
                c.seen = Instant::now();
                if seq > c.acknowledged && !c.stream.kind.audio() {
                    c.rate.ack(seq, c.seen);
                }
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
                    .and_then(|s| STANDARD.decode_to_vec(s).ok())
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
                } else if c.enqueue_video(data, &self.samples) {
                    return; // acknowledge when decoding finishes
                }
                c.ack(&self.wire);
            }
            _ => {}
        }
    }

    fn sample(&mut self, sample: Sample) {
        match sample {
            Sample::Moved(token, result) => {
                let Some(channel) = self
                    .channels
                    .iter_mut()
                    .find(|c| c.movement.as_ref().is_some_and(|m| m.token == token))
                else {
                    return;
                };
                channel.stream.moving = false;
                if matches!(result, MoveEvent::Held) {
                    if let Some(movement) = &mut channel.movement {
                        movement.waiting = None;
                        channel.stream.temporary_display = Some(movement.target.clone());
                    }
                } else {
                    channel.movement = None;
                    channel.stream.temporary_display = None;
                }
                self.notice(match result {
                    MoveEvent::Failed => Some(Notice::MoveFailed),
                    MoveEvent::Skipped => Some(Notice::MoveSkipped),
                    _ => None,
                });
            }
            Sample::Decoded(token, frame) => {
                let Some(i) = self.channels.iter().position(|c| c.generation == token) else {
                    return;
                };
                let Some(frame) = frame else {
                    self.stop(i, true, Some(Notice::Invalid));
                    return;
                };
                let c = &mut self.channels[i];
                if let Some(worker) = &c.worker {
                    worker.video(frame.clone());
                }
                self.view.frame = Some(frame);
                self.dirty = true;
                c.ack(&self.wire);
            }
            Sample::Outputs(token, items) => {
                if !self.finish_listing(token) {
                    return;
                }
                if !self
                    .channels
                    .iter()
                    .any(|c| c.stream.for_app && !c.stream.sending && !c.stream.live)
                {
                    self.dirty = true;
                    return;
                }
                self.view.checked_outputs = true;
                self.view.outputs = Arc::new(
                    items
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|s| {
                            self.view.supports_output(s.kind)
                                && !s.name.is_empty()
                                && !s.key.is_empty()
                                && s.key.len() <= 256
                                && s.name.len() <= 512
                        })
                        .take(64)
                        .collect(),
                );
                self.notice(if self.view.outputs.is_empty() {
                    Some(Notice::Output)
                } else {
                    None
                });
            }
            Sample::List(token, items) => {
                if !self.finish_listing(token) {
                    return;
                }
                self.view.display_status = None;
                let mut sources = defaults();
                if let Some(items) = items {
                    let items = match items {
                        SourceList::Windows { mtt, sources } => {
                            self.view.display_status = Some(mtt);
                            sources
                        }
                        SourceList::Legacy(sources) => sources,
                    };
                    sources.extend(
                        items
                            .into_iter()
                            .filter(|item| {
                                (matches!(item.kind, Kind::Screen | Kind::Window)
                                    || (cfg!(windows) && item.kind == Kind::Extend))
                                    && !item.key.is_empty()
                                    && item.key != "default"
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
            Sample::Failed(token) => {
                if let Some(i) = self.channels.iter().position(|c| c.generation == token) {
                    let stream = &self.channels[i].stream;
                    let issue = stream.helper_error();
                    self.stop(i, true, Some(issue));
                }
            }
            Sample::Data(token, data, captured) => {
                let Some(i) = self.channels.iter().position(|c| c.generation == token) else {
                    return;
                };
                let c = &mut self.channels[i];
                let audio = c.stream.kind.audio();
                let control = self.mode != Mode::Home;
                // Dropped data or acknowledgements must not stall the stream.
                // Discard the old credit once and probe with fresh content.
                if c.seq > c.acknowledged
                    && c.sent
                        .is_some_and(|at| at.elapsed() >= Duration::from_millis(750))
                {
                    c.acknowledged = c.seq;
                    c.previous_video.clear();
                    if !audio {
                        c.rate.drop_frame();
                    }
                }
                // Reserve headroom for keyboard and clipboard. No retransmission
                // queue and at most two video frames or six audio blocks in flight.
                if !c.stream.sending
                    || !c.stream.live
                    || (!audio
                        && !c.stream.for_app
                        && c.previous_video == data
                        && c.last_frame
                            .is_some_and(|at| at.elapsed() < Duration::from_secs(2)))
                {
                    return;
                }
                if captured.elapsed() > Duration::from_millis(if audio { 80 } else { 150 })
                    || self.wire.len()
                        >= if audio {
                            6
                        } else if control {
                            1
                        } else {
                            3
                        }
                    || c.seq - c.acknowledged
                        >= if audio {
                            6
                        } else if control {
                            1
                        } else {
                            2
                        }
                {
                    if !audio {
                        c.rate.drop_frame();
                    }
                    return;
                }
                let t = if audio { "media.audio" } else { "media.frame" };
                let seq = c.seq + 1;
                if self
                    .wire
                    .try_send(
                        json!({"t":t,"id":c.wire_id,"seq":seq,"data":STANDARD.encode_to_string(&data)}),
                    )
                    .is_ok()
                {
                    c.seq = seq;
                    let now = Instant::now();
                    c.sent = Some(now);
                    if !audio {
                        c.rate.sent(seq, data.len(), now);
                    }
                    if !audio && !c.stream.for_app {
                        c.previous_video = data;
                        c.last_frame = Some(Instant::now());
                    }
                } else if !audio {
                    c.rate.drop_frame();
                }
            }
        }
    }

    fn tick(&mut self) {
        if let Some(list) = &self.list
            && list.started.elapsed() > LIVE_TIMEOUT
        {
            let issue = if list.outputs {
                Notice::Output
            } else {
                Notice::List
            };
            self.finish_listing(list.token);
            self.notice(Some(issue));
        }
        for i in (0..self.channels.len()).rev() {
            let c = &mut self.channels[i];
            self.dirty |= c.adjust_video(self.view.quality, self.mode != Mode::Home, false);
            if c.movement
                .as_ref()
                .and_then(|m| m.waiting)
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(5))
            {
                c.movement = None;
                c.stream.temporary_display = None;
                c.stream.moving = false;
                self.view.notice = Some(Notice::MoveFailed);
                self.dirty = true;
            }
            if c.seen.elapsed()
                >= if c.stream.live {
                    LIVE_TIMEOUT
                } else {
                    OFFER_TIMEOUT
                }
            {
                self.stop(i, true, Some(Notice::Timeout));
            } else if c.worker.as_mut().is_some_and(native::Worker::ended) {
                let issue = c.stream.helper_error();
                self.stop(i, true, Some(issue));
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
        json!({"t":"media.hello","desktop":1,"audio":s.view.local_helper,
            "cameraOutput":s.view.supports_output(Kind::Camera),"micOutput":s.view.supports_output(Kind::Mic)}),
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
