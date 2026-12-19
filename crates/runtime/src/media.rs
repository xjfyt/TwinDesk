//! TD-013. Media is opt-in per stream, per authenticated desktop session.
//! Keep capture, JPEG decode, playback and helper lifecycle off the GPUI thread.
mod audio;
mod ima;
mod native;
mod outputs;
mod rate;
pub use audio::{AudioCodec, AudioStats};
pub use native::display_status;
pub use rate::{PlaybackStats, Quality, VideoStats};

use anyhow::Result;
use base64_simd::STANDARD;
use flume::{Receiver, Sender};
pub use image::Frame;
use image::{DynamicImage, ImageDecoder, codecs::jpeg::JpegDecoder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::Cursor,
    sync::Arc,
    time::{Duration, Instant},
};
use twindesk_core::Mode;
use uuid::Uuid;

const MAX_BYTES: usize = 360 * 1024;
const BLOCK: usize = 960 * 2 * 2; // 20 ms of signed stereo PCM, 48 kHz LE
// At most four active streams. Keep room for their stop notifications even
// when a peer keeps offering streams while the shared outbox is saturated.
const STOP_CAPACITY: usize = 8;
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
    Audio(AudioCodec),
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
    Pressure(u8),
    Presentation(bool),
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
    pub pressure: u8,
    pub video: Option<VideoStats>,
    pub playback: Option<PlaybackStats>,
    pub audio: Option<AudioStats>,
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
    pub audio_codec: AudioCodec,
    pub peer_ima: bool,
    pub ready: bool,
    pub local_helper: bool,
    pub peer_audio: bool,
    pub peer_profiles: bool,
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

impl View {
    fn profile_support(&self, kind: Kind) -> bool {
        self.peer_profiles && matches!(kind, Kind::Screen | Kind::Window | Kind::Extend)
    }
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
    Decoded(Uuid, u64, Option<Arc<Frame>>),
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
    audio_meter: audio::Meter,
    previous_video: Vec<u8>,
    seq: u64,
    acknowledged: u64,
    // Unlike the cumulative ACK, this sequence never includes skipped frames.
    // On the sender it stays None for peers without decoded-frame feedback.
    decoded: Option<u64>,
    decoder: Option<Sender<(u64, Vec<u8>)>>,
    decoding: VecDeque<u64>,
    generation: Uuid,
    sent: Option<Instant>,
    rate: rate::Rate,
    profiles: bool,
    peer_pressure: u8,
}

fn peer_pressure(message: &Value) -> u8 {
    message["mediaPressure"]
        .as_u64()
        .filter(|n| *n <= 2)
        .unwrap_or(0) as u8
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
                pressure: 0,
                video: None,
                playback: None,
                audio: None,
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
            audio_meter: audio::Meter::new(Instant::now()),
            previous_video: vec![],
            seq: 0,
            acknowledged: 0,
            decoded: None,
            decoder: None,
            decoding: VecDeque::new(),
            generation,
            sent: None,
            rate: rate::Rate::new(),
            profiles: false,
            peer_pressure: 0,
        }
    }

    fn ack(&mut self, tx: &Sender<Value>, pressure: u8) {
        // A cumulative ACK may skip discarded frames, never an outstanding
        // decode. This also applies to heartbeats and rate-limited samples.
        let seq = if self.stream.sending {
            0
        } else {
            self.decoding.front().map_or(self.seq, |first| first - 1)
        };
        let mut ack = json!({"t":"media.ack","id":self.wire_id,"seq":seq});
        if !self.stream.sending && pressure != 0 {
            ack["mediaPressure"] = pressure.into();
        }
        if !self.stream.sending && self.profiles {
            ack["videoDecoded"] = self.decoded.unwrap_or(0).into();
            if self.rate.skips() != 0 {
                ack["videoSkips"] = self.rate.skips().into();
            }
        }
        if tx.try_send(ack).is_ok() {
            self.heartbeat = Instant::now();
        }
    }

    fn repeat(&mut self, data: &[u8]) -> bool {
        if self.stream.for_app || self.previous_video != data || self.seq == 0 {
            return false;
        }
        if self.decoded == Some(self.seq) {
            // The peer retained this exact picture. Heartbeats still flow
            // independently and a changed image can be sent immediately.
            self.rate.repeated();
            return true;
        }
        // A skipped sample counts as acknowledged but the peer can still be
        // showing an earlier image. Probe with fresh content after one gap.
        let delay = if self.decoded.is_some() && self.acknowledged == self.seq {
            Duration::from_millis(100)
        } else {
            Duration::from_secs(2)
        };
        self.last_frame.is_some_and(|at| at.elapsed() < delay)
    }

    fn start(&mut self) {
        self.stream.live = true;
        self.seen = Instant::now();
        if self.stream.kind.audio() {
            self.audio_meter = audio::Meter::new(self.seen);
        } else {
            self.rate = rate::Rate::new();
        }
    }

    fn adjust_video(&mut self, quality: Quality, priority: u8, force: bool) -> bool {
        if !self.stream.live || self.stream.kind.audio() {
            return false;
        }
        let now = Instant::now();
        if !self.stream.sending {
            if let Some(stats) = self.rate.playback(now) {
                return self.stream.playback.replace(stats) != Some(stats);
            }
            return false;
        }
        let quality = if quality.extended() && !self.profiles {
            Quality::Detail
        } else {
            quality
        };
        let priority = priority.max(self.peer_pressure);
        let stats = if let Some(stats) = self.rate.update(now, quality, priority, force) {
            stats
        } else if let Some(tier) = self.rate.constrain(quality, priority) {
            VideoStats {
                tier,
                ..self.stream.video.unwrap_or_default()
            }
        } else {
            return false;
        };
        if let Some(helper) = &mut self.worker {
            helper.quality(stats.tier);
        }
        // The capture clock and ACKs keep running even if the visible
        // statistics have not changed. Avoid a redundant GPUI wakeup.
        self.stream.video.replace(stats) != Some(stats)
    }

    fn enqueue_video(&mut self, data: Vec<u8>, results: &Sender<Sample>) -> bool {
        // JPEG decoding must never hold up control, audio or the session router.
        // One decoding job and one waiting frame at most. Bind results to a
        // locally generated token: a peer can reuse a wire id after a stop.
        if self.decoding.len() >= 2 {
            return false;
        }
        let token = self.generation;
        let profiles = self.profiles;
        let decoder = self.decoder.get_or_insert_with(|| {
            let (jobs, input) = flume::bounded::<(u64, Vec<u8>)>(1);
            let results = results.clone();
            std::thread::spawn(move || {
                while let Ok((seq, bytes)) = input.recv() {
                    if input.is_disconnected() {
                        break;
                    }
                    let frame = decode(&bytes, profiles).map(Arc::new);
                    if results.send(Sample::Decoded(token, seq, frame)).is_err() {
                        break;
                    }
                }
            });
            jobs
        });
        if decoder.try_send((self.seq, data)).is_err() {
            return false;
        }
        self.decoding.push_back(self.seq);
        true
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
    pending_stops: VecDeque<String>,
    mode: Mode,
    pressure: u8,
    presentation: bool,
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

fn decode(data: &[u8], profiles: bool) -> Option<image::Frame> {
    decode_frame(
        data,
        if profiles { 1920 } else { 1280 },
        if profiles { 1080 } else { 720 },
    )
}

pub(crate) fn decode_frame(data: &[u8], width: u32, height: u32) -> Option<image::Frame> {
    let mut decoder = JpegDecoder::new(Cursor::new(data)).ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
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
            pending_stops: VecDeque::new(),
            mode: Mode::Home,
            pressure: 0,
            presentation: false,
            list: None,
            wire,
            samples,
        }
    }

    fn set_pressure(&mut self, value: u8) {
        let pressure = value.min(2);
        if self.pressure != pressure {
            self.pressure = pressure;
            for c in &mut self.channels {
                if c.stream.live && !c.stream.sending {
                    c.ack(&self.wire, pressure);
                }
            }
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

    fn flush_stops(&mut self) {
        while let Some(id) = self.pending_stops.front() {
            if self.wire.is_full()
                || self
                    .wire
                    .try_send(json!({"t":"media.stop","id":id}))
                    .is_err()
            {
                break;
            }
            self.pending_stops.pop_front();
        }
    }

    fn queue_stop(&mut self, id: String) {
        // Every accepted channel reserves a slot until it is removed.
        if self.pending_stops.len() + self.channels.len() < STOP_CAPACITY {
            self.pending_stops.push_back(id);
            self.flush_stops();
        }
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
            self.queue_stop(c.wire_id);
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
            Action::Audio(codec) if codec == AudioCodec::Pcm || self.view.peer_ima => {
                self.view.audio_codec = codec;
                self.dirty = true;
            }
            Action::Quality(quality) if !quality.extended() || self.view.peer_profiles => {
                self.view.quality = quality;
                for channel in &mut self.channels {
                    channel.adjust_video(quality, self.pressure, true);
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
                self.flush_stops();
                if !self.pending_stops.is_empty() {
                    self.notice(Some(Notice::Busy));
                    return;
                }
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
                channel.profiles = self.view.profile_support(channel.stream.kind);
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
                let mut accepted =
                    json!({"t":"media.accept","id":c.wire_id,"forApp":c.stream.for_app});
                if self.pressure != 0 {
                    accepted["mediaPressure"] = self.pressure.into();
                }
                if self.wire.try_send(accepted).is_err() {
                    self.stop(i, true, Some(Notice::Busy));
                    return;
                }
                c.start();
                self.notice(None);
            }
            _ => {}
        }
    }

    fn wire(&mut self, mut msg: Value) {
        let Some(t) = msg["t"].as_str() else { return };
        if t == "media.hello" && msg["desktop"] == 1 && !self.view.ready {
            self.view.ready = true;
            self.view.peer_audio = msg["audio"] == true;
            self.view.peer_ima = msg["imaAdpcm"] == 1;
            self.view.peer_profiles = msg["videoProfiles"] == 1;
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
            if self.channels.iter().any(|c| c.wire_id == id)
                || self.pending_stops.iter().any(|stopped| stopped == id)
            {
                return;
            }
            let for_app = msg["forApp"] == true;
            if self.presentation
                || self.busy(kind, false)
                || self.pending_stops.len() + self.channels.len() >= STOP_CAPACITY
                || (for_app && !self.view.supports_output(kind))
                || (!for_app && kind.audio() && !self.view.local_helper)
            {
                self.queue_stop(id.to_owned());
                return;
            }
            let mut channel = Channel::new(id.into(), kind, None);
            channel.profiles = self.view.profile_support(kind);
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
                c.peer_pressure = peer_pressure(&msg);
                c.start();
                c.adjust_video(self.view.quality, self.pressure, true);
                self.notice(None);
            }
            "media.ack" if c.stream.live => {
                let Some(seq) = msg["seq"].as_u64().filter(|seq| *seq <= c.seq) else {
                    return;
                };
                c.seen = Instant::now();
                if c.stream.sending && seq >= c.acknowledged {
                    // A receiver can only lower the local ceiling for its own
                    // stream. Never echo remote pressure back to the link.
                    c.peer_pressure = peer_pressure(&msg);
                }
                if seq > c.acknowledged && !c.stream.kind.audio() {
                    c.rate.ack(seq, c.seen);
                }
                if c.stream.sending && c.profiles {
                    if let Some(skips) = msg["videoSkips"].as_u64().filter(|n| *n <= c.seq) {
                        c.rate.peer_skips(skips);
                    }
                    if let Some(decoded) = msg["videoDecoded"].as_u64().filter(|n| *n <= seq) {
                        c.decoded = Some(c.decoded.unwrap_or(0).max(decoded));
                        if decoded != 0 && decoded == c.seq {
                            c.rate.confirm_picture();
                        }
                    }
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
                    if audio {
                        c.audio_meter.skip();
                    } else {
                        c.rate.skipped();
                    }
                    c.ack(&self.wire, self.pressure);
                    return;
                }
                c.audio_budget -= 1;
                if audio {
                    let Some((codec, pcm)) = AudioCodec::decode(&mut msg, self.view.peer_ima)
                    else {
                        self.stop(i, true, Some(Notice::Invalid));
                        return;
                    };
                    c.audio_meter.record(codec);
                    if !c.worker.as_ref().is_some_and(|worker| worker.write(pcm)) {
                        c.audio_meter.skip();
                    }
                } else {
                    let Some(data) = msg["data"]
                        .as_str()
                        .filter(|s| s.len() <= MAX_BYTES.div_ceil(3) * 4)
                        .and_then(|s| STANDARD.decode_to_vec(s).ok())
                        .filter(|b| b.len() <= MAX_BYTES)
                    else {
                        self.stop(i, true, Some(Notice::Invalid));
                        return;
                    };
                    if c.enqueue_video(data, &self.samples) {
                        return; // acknowledge when decoding finishes
                    }
                    c.rate.skipped();
                }
                c.ack(&self.wire, self.pressure);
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
            Sample::Decoded(token, seq, frame) => {
                let Some(i) = self.channels.iter().position(|c| c.generation == token) else {
                    return;
                };
                if self.channels[i].decoding.front() != Some(&seq) {
                    return;
                }
                self.channels[i].decoding.pop_front();
                let Some(frame) = frame else {
                    self.stop(i, true, Some(Notice::Invalid));
                    return;
                };
                let c = &mut self.channels[i];
                if let Some(worker) = &c.worker {
                    worker.video(frame.clone());
                }
                c.rate.decoded();
                c.decoded = Some(seq);
                self.view.frame = Some(frame);
                self.dirty = true;
                c.ack(&self.wire, self.pressure);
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
                let priority = self
                    .pressure
                    .max(c.peer_pressure)
                    .max(u8::from(self.mode != Mode::Home));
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
                if !c.stream.sending || !c.stream.live || (!audio && c.repeat(&data)) {
                    return;
                }
                let (max_age_ms, queue, in_flight) = match (audio, priority) {
                    (false, 0) => (150, 3, 2),
                    (false, 1) => (100, 1, 1),
                    (false, _) => (60, 1, 1),
                    (true, 0) => (80, 6, 6),
                    (true, 1) => (60, 3, 6),
                    (true, _) => (40, 1, 6),
                };
                if captured.elapsed() > Duration::from_millis(max_age_ms)
                    || self.wire.len() >= queue
                    || c.seq - c.acknowledged >= in_flight
                {
                    if audio {
                        c.audio_meter.skip();
                    } else {
                        c.rate.drop_frame();
                    }
                    return;
                }
                let t = if audio { "media.audio" } else { "media.frame" };
                let seq = c.seq + 1;
                let mut message = json!({"t":t,"id":c.wire_id,"seq":seq});
                if audio {
                    if self.view.audio_codec.encode(&data, &mut message).is_none() {
                        self.stop(i, true, Some(Notice::Device));
                        return;
                    }
                } else {
                    message["data"] = STANDARD.encode_to_string(&data).into();
                }
                if self.wire.try_send(message).is_ok() {
                    c.seq = seq;
                    let now = Instant::now();
                    c.sent = Some(now);
                    if audio {
                        c.audio_meter.record(self.view.audio_codec);
                    } else {
                        c.rate.sent(seq, data.len(), now);
                        if !c.stream.for_app {
                            c.previous_video = data;
                            c.last_frame = Some(now);
                        }
                    }
                } else if audio {
                    c.audio_meter.skip();
                } else {
                    c.rate.drop_frame();
                }
            }
        }
    }

    fn tick(&mut self) {
        self.flush_stops();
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
            let pressure = self.pressure.max(c.peer_pressure);
            if c.stream.live && c.stream.pressure != pressure {
                c.stream.pressure = pressure;
                self.dirty = true;
            }
            if c.stream.live && c.stream.kind.audio() {
                if let Some(stats) = c.audio_meter.update(Instant::now()) {
                    self.dirty |= c.stream.audio.replace(stats) != Some(stats);
                }
            } else {
                let priority = self.pressure.max(u8::from(self.mode != Mode::Home));
                self.dirty |= c.adjust_video(self.view.quality, priority, false);
            }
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
                c.ack(&self.wire, self.pressure);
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
        json!({"t":"media.hello","desktop":1,"audio":s.view.local_helper,"videoProfiles":1,"imaAdpcm":1,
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
            .wait_timeout(Duration::from_millis(
                if s.dirty || !s.pending_stops.is_empty() {
                    10
                } else {
                    200
                },
            ));
        if commands.is_disconnected() {
            break;
        }
        match next {
            Ok(Next::Command(Command::Wire(msg))) => s.wire(msg),
            Ok(Next::Command(Command::Act(action))) => s.act(action),
            Ok(Next::Command(Command::Mode(mode))) => s.mode = mode,
            Ok(Next::Command(Command::Pressure(level))) => s.set_pressure(level),
            Ok(Next::Command(Command::Presentation(on))) => s.presentation = on,
            Ok(Next::Sample(sample)) => s.sample(sample),
            Ok(Next::Done) => break,
            Err(_) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
