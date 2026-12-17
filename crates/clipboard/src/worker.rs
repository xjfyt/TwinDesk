use crate::{
    Command, Event, Settings, picture, platform,
    wire::{self, Incoming, Origin, Outgoing},
};
use flume::{Receiver, RecvTimeoutError, Sender};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    hash::{BuildHasher, RandomState},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use twindesk_core::clipboard::{Latest, Stamp};

pub type ClipResult<T> = Result<T, &'static str>;
pub const MAX_TEXT: usize = 256 * 1024;
pub const READ_FAILED: &str = "无法读取系统剪贴板";
pub const WRITE_FAILED: &str = "无法写入系统剪贴板";
pub const TOO_LARGE: &str = "剪贴板内容过大，已跳过";
const POLL: Duration = Duration::from_millis(125);
const ECHO_WINDOW: Duration = Duration::from_secs(3);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub enum Item {
    Text(String),
    Image(image::RgbaImage),
}

impl Item {
    fn fingerprint(&self, key: &RandomState) -> u64 {
        match self {
            Self::Text(text) => key.hash_one(text),
            Self::Image(image) => key.hash_one((image.dimensions(), image.as_raw())),
        }
    }
}

fn validate(text: &str) -> ClipResult<()> {
    if text.is_empty() || text.contains('\0') {
        return Err("无效的剪贴板文本");
    }
    if text.len() > MAX_TEXT {
        return Err(TOO_LARGE);
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Trigger {
    Change,
    Switch,
}

struct Local {
    sequence: Option<u64>,
    changed: Instant,
    stamp: Option<Stamp>,
    trigger: Option<Trigger>,
    awaiting_policy: Option<Trigger>,
    offered: bool,
}

impl Local {
    // Instant mode starts at the current OS sequence, without reading the
    // pre-existing content. An explicit switch can offer it once.
    fn baseline() -> Self {
        Self {
            sequence: platform::sequence(),
            changed: Instant::now(),
            stamp: None,
            trigger: None,
            awaiting_policy: None,
            offered: false,
        }
    }
}

struct Session {
    settings: Settings,
    commands: Receiver<Command>,
    events: Sender<Event>,
    tx: Sender<Value>,
    policy_due: bool,
    request_due: bool,
    peer_accepts: bool,
    peer_images: Option<bool>,
    local: Local,
    latest: Latest,
    recent: VecDeque<Origin>,
    key: RandomState,
    echo: Option<(u64, Instant)>,
    incoming: Option<Incoming>,
    outgoing: Option<Outgoing>,
}

impl Session {
    fn status(&self, text: &'static str) {
        let _ = self.events.try_send(Event::Status(text.into()));
    }

    fn sends(&self) -> bool {
        self.settings.enabled && self.settings.send && self.peer_accepts
    }

    fn receives(&self) -> bool {
        self.settings.enabled && self.settings.receive
    }

    fn restrict(&mut self) {
        if !self.receives() {
            self.request_due = false;
        }
        if !self.receives() || !self.settings.pictures {
            self.incoming = None;
        }
        if !self.sends() {
            self.local.trigger = None;
        }
        if !self.sends() || !self.settings.pictures {
            self.local.awaiting_policy = None;
        }
        if !self.sends()
            || ((!self.settings.pictures || self.peer_images != Some(true))
                && self.outgoing.as_ref().is_some_and(Outgoing::is_image))
        {
            self.outgoing = None;
            self.local.offered = false;
        }
    }

    fn configure(&mut self, settings: Settings) {
        let old = self.settings;
        self.settings = settings;
        if settings.enabled
            && (!old.enabled || (settings.send && !old.send) || (settings.instant && !old.instant))
        {
            self.local = Local::baseline();
        }
        if !settings.instant {
            self.local.trigger = self.local.trigger.filter(|t| *t == Trigger::Switch);
            self.local.awaiting_policy =
                self.local.awaiting_policy.filter(|t| *t == Trigger::Switch);
        }
        self.restrict();
        self.policy_due = true;
    }

    fn watch(&mut self) {
        if !self.settings.enabled || !(self.settings.send || self.settings.receive) {
            return;
        }
        let seq = platform::sequence();
        if seq == self.local.sequence {
            return;
        }
        // Track the time of the copy even in switch mode. No text or pixels
        // are read until an allowed send. A newer local copy wins over a
        // partially received image even from a legacy, unstamped peer.
        self.incoming = None;
        self.outgoing = None;
        self.request_due = false;
        let fresh = seq.is_some() && self.local.sequence.is_some();
        self.local = Local {
            sequence: seq,
            changed: Instant::now(),
            stamp: fresh.then(|| self.latest.copied(now_ms())),
            trigger: (fresh && self.sends() && self.settings.instant).then_some(Trigger::Change),
            awaiting_policy: None,
            offered: false,
        };
    }

    fn switch(&mut self) {
        if self.sends() && !self.local.offered {
            self.local.trigger = Some(Trigger::Switch);
        }
    }

    fn offer(&mut self) -> ClipResult<()> {
        // A newer header may arrive while an older local copy is settling.
        // Defer that send until the picture is committed or abandoned.
        if self.incoming.is_some() {
            return Ok(());
        }
        // Applications can declare privacy flags a little after the payload.
        if self.local.changed.elapsed() < POLL || self.local.sequence.is_none() {
            return Ok(());
        }
        let Some(trigger) = self.local.trigger.take() else {
            return Ok(());
        };
        if !self.sends() || self.local.offered {
            return Ok(());
        }
        let pictures = self.settings.pictures && self.peer_images == Some(true);
        let item = match platform::read(pictures, trigger == Trigger::Switch) {
            Ok(Some(item)) => item,
            Ok(None) => {
                // A switch can race the first policy exchange. Retry only
                // that same OS sequence once image support is confirmed.
                if self.settings.pictures && self.peer_images.is_none() {
                    self.local.awaiting_policy = Some(trigger);
                }
                return Ok(());
            }
            Err(READ_FAILED) if self.local.changed.elapsed() < Duration::from_secs(1) => {
                self.local.trigger = Some(trigger);
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let signature = item.fingerprint(&self.key);
        let stamp = self
            .local
            .stamp
            .clone()
            .unwrap_or_else(|| self.latest.copied(now_ms()));
        let offer = match item {
            Item::Text(text) => {
                validate(&text)?;
                Outgoing::text(text, stamp)
            }
            Item::Image(image) => Outgoing::image(picture::for_peer(image)?, stamp),
        };
        if platform::sequence() == self.local.sequence {
            self.local.offered = true;
            self.echo = Some((signature, Instant::now()));
            self.outgoing = Some(offer);
        }
        Ok(())
    }

    // Stage the logical clock. A bad PNG, missing part or failed OS write
    // must not advance it and thereby suppress a later legitimate copy.
    fn candidate(&self, origin: &Origin) -> Option<Latest> {
        if self.recent.iter().any(|old| origin.repeats(old)) {
            return None;
        }
        let mut next = self.latest.clone();
        let now = now_ms();
        if let Some(pending) = &self.incoming {
            if origin.repeats(&pending.origin) {
                return None;
            }
            // Late stamped text (or a second header) must not discard a
            // newer picture whose last chunk hasn't arrived yet.
            if origin.stamp.is_some() && pending.origin.stamp.is_some() {
                next.accept(now, pending.origin.stamp.clone(), None);
            }
        }
        next.accept(now, origin.stamp.clone(), origin.from.as_deref())
            .then_some(next)
    }

    fn write(&self, item: Item, remote: bool) -> ClipResult<()> {
        // Recheck after image conversion, immediately before replacing the
        // clipboard. On Windows this runs inside the OpenClipboard lock.
        platform::write(item, remote, || {
            if self.commands.is_disconnected() || self.tx.is_disconnected() {
                return Err("剪贴板会话已结束");
            }
            if remote
                && (self.local.sequence.is_none() || platform::sequence() != self.local.sequence)
            {
                return Err("本机剪贴板已更新，已跳过旧内容");
            }
            Ok(())
        })
    }

    fn apply(&mut self, item: Item, origin: Origin, next: Latest) -> ClipResult<()> {
        let signature = item.fingerprint(&self.key);
        if origin.stamp.is_none()
            && self
                .echo
                .is_some_and(|(hash, at)| hash == signature && at.elapsed() < ECHO_WINDOW)
        {
            return Ok(());
        }
        if self.commands.is_disconnected() {
            return Ok(());
        }
        let message = match &item {
            Item::Text(_) => "已接收剪贴板文本",
            Item::Image(_) => "已接收剪贴板图片",
        };
        self.write(item, true)?;
        self.latest = next;
        if origin.identifiable() {
            // Keep the original (unclamped) stamp too: re-clamping a future
            // timestamp on a second arrival can otherwise make it look newer.
            if self.recent.len() == 64 {
                self.recent.pop_front();
            }
            self.recent.push_back(origin);
        }
        self.echo = Some((signature, Instant::now()));
        self.local = Local::baseline();
        self.local.offered = true;
        self.incoming = None;
        self.outgoing = None;
        self.request_due = false;
        self.status(message);
        Ok(())
    }

    fn image(&mut self, image: Incoming) -> ClipResult<()> {
        if !image.complete() {
            self.incoming = Some(image);
        } else if let Some(next) = self.candidate(&image.origin) {
            let pixels = picture::decode(&image.png)?;
            self.apply(Item::Image(pixels), image.origin, next)?;
        }
        Ok(())
    }

    fn wire(&mut self, mut m: Value) -> ClipResult<()> {
        match m["t"].as_str() {
            Some("clip.policy") => {
                self.peer_accepts = m.get("accept").is_none_or(|v| v == true);
                self.peer_images = Some(m["images"] == true);
                if let Some(trigger) = self.local.awaiting_policy.take()
                    && self.peer_images == Some(true)
                {
                    self.local.trigger.get_or_insert(trigger);
                }
                self.restrict();
            }
            Some("clip.request") => self.switch(),
            _ if !self.receives() => {}
            Some("clip.latest") => {
                if (m["kind"] == "text" || (m["kind"] == "image" && self.settings.pictures))
                    && let Some(origin) = Origin::parse(&m)
                    && origin.stamp.is_some()
                    && self.candidate(&origin).is_some()
                {
                    self.request_due = true;
                }
            }
            Some("clip") => {
                let Some(origin) = Origin::parse(&m) else {
                    return Ok(());
                };
                let Some(next) = self.candidate(&origin) else {
                    return Ok(());
                };
                if let Value::String(text) = m["text"].take() {
                    validate(&text)?;
                    self.apply(Item::Text(text), origin, next)?;
                }
            }
            Some("clip.image") if self.settings.pictures => {
                let Some(origin) = Origin::parse(&m) else {
                    return Ok(());
                };
                if self.candidate(&origin).is_some() {
                    self.image(Incoming::header(&m, origin)?)?;
                }
            }
            Some("clip.image.part") if self.settings.pictures => {
                if let Some(mut image) = self.incoming.take() {
                    image.part(&m)?;
                    self.image(image)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn command(&mut self, command: Command) -> ClipResult<()> {
        match command {
            Command::Settings(settings) => self.configure(settings),
            Command::Wire(m) => self.wire(m)?,
            Command::Switch => self.switch(),
            Command::CopyText(text) => {
                validate(&text)?;
                self.write(Item::Text(text), false)?;
                self.status("已写入本机剪贴板");
                self.watch();
            }
        }
        Ok(())
    }

    fn pump(&mut self) {
        if self.policy_due {
            let accept = self.receives();
            let policy = json!({"t":"clip.policy", "accept":accept, "images":accept && self.settings.pictures, "queue":false});
            if self.tx.try_send(policy).is_err() {
                return;
            }
            self.policy_due = false;
        }
        if self.request_due && self.tx.try_send(json!({"t":"clip.request"})).is_ok() {
            self.request_due = false;
        }
        if self.incoming.is_none()
            && let Some(offer) = &mut self.outgoing
        {
            if offer.started.elapsed() > wire::TIMEOUT {
                self.outgoing = None;
                self.local.offered = false;
                self.status("剪贴板发送超时");
            } else if offer.pump(&self.tx) {
                let message = if offer.is_image() {
                    "已发送剪贴板图片"
                } else {
                    "已发送剪贴板文本"
                };
                self.outgoing = None;
                self.status(message);
            }
        }
    }

    fn process(&mut self) {
        while !self.commands.is_disconnected() && !self.tx.is_disconnected() {
            self.watch();
            if self
                .incoming
                .as_ref()
                .is_some_and(|i| i.started.elapsed() > wire::TIMEOUT)
            {
                self.incoming = None;
            }
            if self.echo.is_some_and(|(_, at)| at.elapsed() >= ECHO_WINDOW) {
                self.echo = None;
            }
            if let Err(e) = self.offer() {
                self.status(e);
            }
            if self.commands.is_disconnected() {
                break;
            }
            if self.commands.is_empty() {
                self.pump();
            }
            let wait = if (self.outgoing.is_some() && self.incoming.is_none())
                || self.policy_due
                || self.request_due
            {
                Duration::from_millis(10)
            } else {
                POLL
            };
            match self.commands.recv_timeout(wait) {
                Ok(command) => {
                    self.watch();
                    if let Err(e) = self.command(command) {
                        self.status(e);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }
}

pub fn run(
    id: String,
    settings: Settings,
    commands: Receiver<Command>,
    events: Sender<Event>,
    outgoing: Sender<Value>,
) -> anyhow::Result<()> {
    anyhow::ensure!(wire::valid_id(&id), "本机剪贴板设备标识无效");
    Session {
        settings,
        commands,
        events,
        tx: outgoing,
        policy_due: true,
        request_due: false,
        peer_accepts: true,
        peer_images: None,
        local: Local::baseline(),
        latest: Latest::new(id),
        recent: VecDeque::new(),
        key: RandomState::new(),
        echo: None,
        incoming: None,
        outgoing: None,
    }
    .process();
    Ok(())
}
