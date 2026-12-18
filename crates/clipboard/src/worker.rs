use crate::{
    Command, Event, Settings, picture, platform,
    recent::{Action, History, Record},
    wire::{self, Incoming, Origin, Outgoing},
};
use flume::{Receiver, RecvTimeoutError, Sender};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    hash::{BuildHasher, RandomState},
    path::PathBuf,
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
    Files(Vec<PathBuf>),
}

impl Item {
    fn fingerprint(&self, key: &RandomState) -> u64 {
        match self {
            Self::Text(text) => key.hash_one(text),
            Self::Image(image) => key.hash_one((image.dimensions(), image.as_raw())),
            Self::Files(paths) => key.hash_one(paths),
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
    instant_copy: bool,
    retry_since: Option<Instant>,
    offered: bool,
}

impl Local {
    // Instant mode starts at the current OS sequence, without reading the
    // pre-existing content. An explicit switch can offer it once.
    fn baseline() -> Self {
        Self::at(platform::sequence())
    }

    fn at(sequence: Option<u64>) -> Self {
        Self {
            sequence,
            changed: Instant::now(),
            stamp: None,
            trigger: None,
            instant_copy: false,
            retry_since: None,
            offered: false,
        }
    }
}

struct Pending {
    offer: Outgoing,
    record: Option<Record>,
    signature: u64,
    trigger: Trigger,
}

struct PendingFiles {
    paths: Vec<PathBuf>,
    expected: u64,
    live: std::sync::Weak<()>,
    started: Instant,
    next: Instant,
}

struct Session {
    settings: Settings,
    commands: Receiver<Command>,
    events: Sender<Event>,
    tx: Sender<Value>,
    policy_due: bool,
    request_due: bool,
    peer_accepts: Option<bool>,
    peer_images: bool,
    peer_files: bool,
    changed_due: bool,
    local: Local,
    latest: Latest,
    recent: VecDeque<Origin>,
    history: History,
    key: RandomState,
    echo: Option<(u64, Instant)>,
    incoming: Option<Incoming>,
    outgoing: Option<Pending>,
    files: Option<PendingFiles>,
}

impl Session {
    fn status(&self, text: &'static str) {
        let _ = self.events.try_send(Event::Status(text.into()));
    }

    fn can_schedule(&self) -> bool {
        self.settings.enabled && self.settings.send && self.peer_accepts != Some(false)
    }

    fn receives(&self) -> bool {
        self.settings.enabled && self.settings.receive
    }

    fn restrict(&mut self) {
        if !self.receives() || !self.settings.receive_files {
            self.files = None;
        }
        if !self.receives() {
            self.request_due = false;
        }
        if !self.receives() || !self.settings.pictures {
            self.incoming = None;
        }
        if !self.can_schedule() || !self.settings.instant {
            self.local.instant_copy = false;
        }
        if !self.can_schedule()
            || (!self.settings.instant && self.local.trigger == Some(Trigger::Change))
        {
            self.local.trigger = None;
            self.local.retry_since = None;
        }
        if self.outgoing.as_ref().is_some_and(|pending| {
            !self.can_schedule()
                || (!self.settings.instant && pending.trigger == Trigger::Change)
                || (pending.offer.is_image() && (!self.settings.pictures || !self.peer_images))
        }) {
            self.outgoing = None;
        }
    }

    fn configure(&mut self, settings: Settings) {
        let old = &self.settings;
        self.policy_due |= old.enabled != settings.enabled
            || old.receive != settings.receive
            || old.pictures != settings.pictures
            || old.receive_files != settings.receive_files;
        self.history.configure(&old.recent, &settings.recent);
        let policy_changed = old.recent.skip_apps != settings.recent.skip_apps
            || old.recent.max_kb != settings.recent.max_kb;
        // watch() already tracks the current sequence in switch mode. Keep
        // its stamp and any in-flight switch when instant mode is selected.
        if policy_changed || (settings.enabled && (!old.enabled || (!old.send && !old.receive))) {
            self.local = Local::baseline();
            // With exclusions we cannot attribute a pre-existing copy.
            self.local.offered = !settings.recent.skip_apps.is_empty();
            self.outgoing = None;
        }
        if !settings.recent.recording()
            && let Some(pending) = &mut self.outgoing
        {
            pending.record = None;
        }
        if old.pictures && !settings.pictures {
            self.request_due = false;
        }
        self.settings = settings;
        self.restrict();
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
        self.local = Local::at(seq);
        if fresh {
            self.local.stamp = Some(self.latest.copied(now_ms()));
            self.changed_due = true;
        }
        if !self.settings.recent.skip_apps.is_empty()
            && (!fresh || !self.settings.send || platform::excluded(&self.settings.recent))
        {
            self.local.offered = true;
            return;
        }
        if fresh && self.can_schedule() && self.settings.instant {
            self.local.instant_copy = true;
            self.local.trigger = Some(Trigger::Change);
        }
    }

    fn switch(&mut self) {
        if self.can_schedule() && !self.local.offered {
            if let Some(pending) = &mut self.outgoing {
                pending.trigger = Trigger::Switch;
            } else {
                self.local.trigger = Some(Trigger::Switch);
            }
        }
    }

    fn offer(&mut self) -> ClipResult<()> {
        // A newer header may arrive while an older local copy is settling.
        // Defer that send until the picture is committed or abandoned.
        // Both 3.3.5 desktops send policy on connection. Until then retain
        // only the trigger, never read the payload speculatively.
        if self.incoming.is_some() || self.peer_accepts != Some(true) {
            return Ok(());
        }
        // Applications can declare privacy flags a little after the payload.
        let Some(expected) = self.local.sequence else {
            return Ok(());
        };
        if self.local.changed.elapsed() < POLL {
            return Ok(());
        }
        let Some(trigger) = self.local.trigger.take() else {
            return Ok(());
        };
        if !self.can_schedule() || self.local.offered {
            return Ok(());
        }
        let pictures = self.settings.pictures && self.peer_images;
        let read = platform::read(
            pictures,
            self.settings.files && self.peer_files && self.local.stamp.is_some(),
            trigger == Trigger::Switch,
            expected,
            &self.settings.recent,
        );
        if matches!(read, Err(error) if error == READ_FAILED || error == picture::INVALID) {
            // A switch can occur hours after the copy. Measure contention
            // from the first failed read, not from the copy itself. A format
            // that is declared but not rendered yet (for example a bitmap
            // being produced by an IM client) gets the same short retry.
            let since = self.local.retry_since.get_or_insert_with(Instant::now);
            if since.elapsed() < Duration::from_secs(1) {
                self.local.trigger = Some(trigger);
                return Ok(());
            }
        }
        self.local.retry_since = None;
        let Some((item, sequence)) = read? else {
            return Ok(());
        };
        self.local.sequence = Some(sequence);
        // Clipboard managers can republish our write without its private
        // format. Compare before re-encoding, which can resize the image.
        let mut signature = item.fingerprint(&self.key);
        if self.is_echo(signature) {
            self.local.offered = true;
            return Ok(());
        }
        let mut next = self.latest.clone();
        let stamp = self
            .local
            .stamp
            .clone()
            .unwrap_or_else(|| next.copied(now_ms()));
        let record = self.settings.recent.recording();
        let (offer, record) = match item {
            Item::Text(text) => {
                validate(&text)?;
                if text.len() > self.settings.recent.max_kb.min(256) * 1024 {
                    return Err(TOO_LARGE);
                }
                let record = record.then(|| Record::text(&text, false, now_ms()));
                (Outgoing::text(text, stamp), record)
            }
            Item::Image(mut image) => {
                // The peer may echo the *resized* image, not the original pixels.
                let original = image.dimensions();
                let (bytes, w, h) = picture::for_peer(&mut image)?;
                // History and the outgoing stream retain the same encoded
                // buffer until the last part is queued or the job is cancelled.
                let png = std::sync::Arc::new(bytes);
                let record = record
                    .then(|| Record::image(&image, png.clone(), false, now_ms()).ok())
                    .flatten();
                if image.dimensions() != original {
                    signature = Item::Image(image).fingerprint(&self.key);
                }
                (Outgoing::image((png, w, h), stamp), record)
            }
            Item::Files(paths) => {
                // File lists travel through the files worker, never the
                // text/picture wire.
                if platform::sequence() == self.local.sequence {
                    self.local.offered = self.events.try_send(Event::Files(paths)).is_ok();
                    if !self.local.offered {
                        self.local.trigger = Some(trigger);
                    }
                }
                return Ok(());
            }
        };
        if platform::sequence() != self.local.sequence {
            return Ok(());
        }
        self.latest = next;
        self.outgoing = Some(Pending {
            offer,
            record,
            signature,
            trigger,
        });
        Ok(())
    }

    fn is_echo(&self, signature: u64) -> bool {
        self.echo
            .is_some_and(|(hash, at)| hash == signature && at.elapsed() < ECHO_WINDOW)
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

    fn write(&self, item: Item, private: bool, expected: Option<u64>) -> ClipResult<Option<u64>> {
        // Recheck after image conversion, immediately before replacing the
        // clipboard. On Windows this runs inside the OpenClipboard lock.
        platform::write(item, private, || {
            if self.commands.is_disconnected() || self.tx.is_disconnected() {
                return Err("剪贴板会话已结束");
            }
            if private && (expected.is_none() || platform::sequence() != expected) {
                return Err("本机剪贴板已更新，已跳过旧内容");
            }
            Ok(())
        })
    }

    fn apply(
        &mut self,
        item: Item,
        origin: Origin,
        next: Latest,
        png: Option<Vec<u8>>,
    ) -> ClipResult<()> {
        let signature = item.fingerprint(&self.key);
        if origin.stamp.is_none() && self.is_echo(signature) {
            return Ok(());
        }
        if self.commands.is_disconnected() {
            return Ok(());
        }
        let message = match &item {
            Item::Text(_) => "已接收剪贴板文本",
            Item::Image(_) => "已接收剪贴板图片",
            Item::Files(_) => "已接收对方的剪贴板文件",
        };
        let record = if self.settings.recent.recording() {
            match &item {
                Item::Text(text) => Some(Record::text(text, true, now_ms())),
                Item::Image(pixels) => {
                    png.and_then(|png| Record::image(pixels, png, true, now_ms()).ok())
                }
                Item::Files(_) => None,
            }
        } else {
            None
        };
        let sequence = self.write(item, true, self.local.sequence)?;
        self.latest = next;
        if origin.identifiable() {
            // Keep the original (unclamped) stamp too: re-clamping a future
            // timestamp on a second arrival can otherwise make it look newer.
            if self.recent.len() == 64 {
                self.recent.pop_front();
            }
            self.recent.push_back(origin);
        }
        self.private_write(signature, sequence);
        self.changed_due = true;
        if let Some(record) = record {
            self.history.add(record, &self.settings.recent);
        }
        self.status(message);
        Ok(())
    }

    fn private_write(&mut self, signature: u64, sequence: Option<u64>) {
        self.files = None;
        self.echo = Some((signature, Instant::now()));
        self.local = Local::at(sequence);
        self.local.offered = true;
        self.incoming = None;
        self.outgoing = None;
        self.request_due = false;
    }

    fn image(&mut self, image: Incoming) -> ClipResult<()> {
        if !image.complete() {
            self.incoming = Some(image);
        } else if let Some(next) = self.candidate(&image.origin) {
            let pixels = picture::decode(&image.png)?;
            self.apply(Item::Image(pixels), image.origin, next, Some(image.png))?;
        }
        Ok(())
    }

    fn wire(&mut self, mut m: Value) -> ClipResult<()> {
        match m["t"].as_str() {
            Some("clip.policy") => {
                self.peer_accepts = Some(m["accept"] == true);
                self.peer_images = m["images"] == true;
                self.peer_files = m["files"] == true;
                self.restrict();
            }
            // A peer request is not a local KVM transition. It can retry
            // a new instant copy, but cannot pull the initial clipboard,
            // bypass switch-only mode or fetch Universal Clipboard data.
            Some("clip.request") => {
                if self.can_schedule()
                    && self.settings.instant
                    && self.local.instant_copy
                    && !self.local.offered
                    && self.outgoing.is_none()
                {
                    self.local.trigger.get_or_insert(Trigger::Change);
                }
            }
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
                    self.apply(Item::Text(text), origin, next, None)?;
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

    fn edit_recent(&mut self, action: Action) -> ClipResult<()> {
        match action {
            Action::Copy(id) => {
                let expected = platform::sequence();
                let item = self.history.item(id)?;
                let signature = item.fingerprint(&self.key);
                // Reuse the private OS formats even across a restart. Do not
                // take CopyText's ordinary synchronization path for history.
                let sequence = self.write(item, true, expected)?;
                self.latest.copied(now_ms());
                self.private_write(signature, sequence);
                self.changed_due = true;
                self.history.notify("已复制到本机剪贴板");
            }
            Action::Pin(id, on) => self.history.pin(id, on, self.settings.recent.size)?,
            Action::Remove(id) => self.history.remove(id)?,
            Action::Clear => self.history.clear(),
        }
        Ok(())
    }

    #[cfg(windows)]
    fn recall(
        &mut self,
        id: u64,
        expected: u64,
        reply: &Sender<ClipResult<u64>>,
    ) -> ClipResult<u64> {
        let item = self.history.item(id)?;
        let signature = item.fingerprint(&self.key);
        let sequence = platform::write(item, true, || {
            if !self.settings.enabled
                || self.commands.is_disconnected()
                || self.tx.is_disconnected()
                || reply.is_disconnected()
                || platform::sequence() != Some(expected)
            {
                return Err("剪贴板或连接已改变，请重新选择记录");
            }
            Ok(())
        })?;
        self.latest.copied(now_ms());
        self.private_write(signature, sequence);
        self.changed_due = true;
        sequence.ok_or(WRITE_FAILED)
    }

    fn command(&mut self, command: Command) -> ClipResult<()> {
        match command {
            #[cfg(windows)]
            Command::Recall(id, expected, reply) => {
                let result = self.recall(id, expected, &reply);
                let _ = reply.try_send(result);
            }
            Command::Settings(settings) => self.configure(settings),
            Command::Wire(m) => self.wire(m)?,
            Command::Switch => self.switch(),
            Command::Recent(action) => {
                if let Err(e) = self.edit_recent(action) {
                    self.history.notify(e);
                }
            }
            Command::CopyText(text) => {
                validate(&text)?;
                self.write(Item::Text(text), false, None)?;
                self.status("已写入本机剪贴板");
                self.watch();
            }
            Command::SetFiles(paths, expected, live) => {
                if !self.receives()
                    || !self.settings.receive_files
                    || paths.is_empty()
                    || self.local.sequence != Some(expected)
                    || live.upgrade().is_none()
                {
                    return Ok(());
                }
                let now = Instant::now();
                self.files = Some(PendingFiles {
                    paths,
                    expected,
                    live,
                    started: now,
                    next: now,
                });
            }
        }
        Ok(())
    }

    // Some apps briefly keep the OS clipboard locked after a copy. Retry
    // publication only, never re-request the batch or issue extra pastes.
    fn publish_files(&mut self) {
        let Some(mut pending) = self.files.take_if(|f| f.next <= Instant::now()) else {
            return;
        };
        if self.local.sequence != Some(pending.expected) || pending.live.upgrade().is_none() {
            return;
        }
        let result = crate::publish_files(pending.paths.clone(), pending.expected, || {
            !self.commands.is_disconnected()
                && !self.tx.is_disconnected()
                && pending.live.upgrade().is_some()
        });
        let message = match result {
            Ok(sequence) => {
                self.latest.copied(now_ms());
                self.private_write(self.key.hash_one(&pending.paths), sequence);
                "已接收对方的剪贴板文件，可直接粘贴"
            }
            Err(WRITE_FAILED)
                if pending.started.elapsed() < Duration::from_secs(1)
                    && platform::sequence() == Some(pending.expected) =>
            {
                pending.next = Instant::now() + POLL;
                self.files = Some(pending);
                return;
            }
            Err(error) => error,
        };
        let _ = self.events.try_send(Event::FileStatus(message.into()));
    }

    fn pump(&mut self) {
        self.publish_files();
        if self.policy_due {
            let accept = self.receives();
            let policy = json!({"t":"clip.policy", "accept":accept, "images":accept && self.settings.pictures, "files":accept && self.settings.receive_files, "queue":false});
            if self.tx.try_send(policy).is_err() {
                return;
            }
            self.policy_due = false;
        }
        if self.request_due && self.tx.try_send(json!({"t":"clip.request"})).is_ok() {
            self.request_due = false;
        }
        if self.incoming.is_none()
            && let Some(pending) = &mut self.outgoing
        {
            let offer = &mut pending.offer;
            if offer.started.elapsed() > wire::TIMEOUT {
                self.outgoing = None;
                self.status("剪贴板发送超时");
            } else if offer.pump(&self.tx) {
                let message = if offer.is_image() {
                    "已发送剪贴板图片"
                } else {
                    "已发送剪贴板文本"
                };
                self.echo = Some((pending.signature, Instant::now()));
                self.local.offered = true;
                if let Some(record) = pending.record.take() {
                    self.history.add(record, &self.settings.recent);
                }
                self.outgoing = None;
                self.status(message);
            }
        }
    }

    fn process(&mut self) {
        #[cfg(target_os = "linux")]
        let events = platform::changes();
        #[cfg(windows)]
        let mut monitor = None;
        while !self.commands.is_disconnected() && !self.tx.is_disconnected() {
            #[cfg(target_os = "linux")]
            if platform::sequence().is_none() {
                // Release buffered image bytes and file references immediately.
                self.incoming = None;
                self.outgoing = None;
                self.files = None;
                self.status("系统剪贴板已断开，请重新连接设备");
                let _ = self.tx.try_send(
                    json!({"t":"clip.policy","accept":false,"files":false,"images":false}),
                );
                while self.commands.recv().is_ok() {}
                break;
            }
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
            if self.changed_due
                && self
                    .events
                    .try_send(Event::Local(self.local.sequence))
                    .is_ok()
            {
                self.changed_due = false;
            }
            if self.commands.is_empty()
                && !self.changed_due
                && let Err(e) = self.offer()
            {
                self.status(e);
            }
            if self.commands.is_disconnected() {
                break;
            }
            if self.commands.is_empty() {
                self.pump();
            }
            self.history.poll_save();
            if self.history.dirty
                && !self.events.is_full()
                && self
                    .events
                    .try_send(Event::Recent(self.history.view()))
                    .is_ok()
            {
                self.history.dirty = false;
            }
            // Check controls and the current local sequence between chunks,
            // even when a fast transport can immediately accept another part.
            let wait = if self.incoming.is_none()
                && !self.policy_due
                && !self.request_due
                && self
                    .outgoing
                    .as_ref()
                    .is_some_and(|p| p.offer.ready_for_part(&self.tx))
            {
                Duration::ZERO
            } else if (self.outgoing.is_some() && self.incoming.is_none())
                || self.policy_due
                || self.request_due
            {
                Duration::from_millis(10)
            } else {
                POLL
            };
            // A switch arriving just before the privacy settling deadline
            // should not restart the entire polling interval.
            let settle = POLL.saturating_sub(self.local.changed.elapsed());
            let wait = if self.local.trigger.is_some() && !settle.is_zero() {
                wait.min(settle)
            } else {
                wait
            };
            #[cfg(windows)]
            let changes = if self.settings.enabled && (self.settings.send || self.settings.receive)
            {
                Some(&monitor.get_or_insert_with(platform::Monitor::start).changes)
            } else {
                monitor = None;
                None
            };
            #[cfg(target_os = "linux")]
            let changes = Some(&events);
            #[cfg(any(target_os = "linux", windows))]
            let next = if let Some(changes) = changes.filter(|rx| !rx.is_disconnected())
                && wait == POLL
                && self.local.trigger.is_none()
                && self.incoming.is_none()
                && self.outgoing.is_none()
                && self.files.is_none()
                && !self.changed_due
                && !self.history.dirty
            {
                // Coalesce native notifications while busy. No 125 ms timer
                // is needed when neither endpoint has a pending clipboard job.
                flume::Selector::new()
                    .recv(&self.commands, |c| {
                        c.map_err(|_| RecvTimeoutError::Disconnected)
                    })
                    .recv(changes, |_| Err(RecvTimeoutError::Timeout))
                    .wait_timeout(Duration::from_secs(3))
                    .unwrap_or(Err(RecvTimeoutError::Timeout))
            } else {
                self.commands.recv_timeout(wait)
            };
            #[cfg(not(any(target_os = "linux", windows)))]
            let next = self.commands.recv_timeout(wait);
            match next {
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
    profile: std::path::PathBuf,
) -> anyhow::Result<()> {
    anyhow::ensure!(wire::valid_id(&id), "本机剪贴板设备标识无效");
    let mut local = Local::baseline();
    local.offered = !settings.recent.skip_apps.is_empty();
    Session {
        history: History::new(profile, id.clone(), &settings.recent),
        settings,
        commands,
        events,
        tx: outgoing,
        policy_due: true,
        request_due: false,
        peer_accepts: None,
        peer_images: false,
        peer_files: false,
        changed_due: false,
        local,
        latest: Latest::new(id),
        recent: VecDeque::new(),
        key: RandomState::new(),
        echo: None,
        incoming: None,
        outgoing: None,
        files: None,
    }
    .process();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_recopy_replaces_pending_offer_and_cannot_be_pulled() {
        let (_command, commands) = flume::bounded(1);
        let (events, _event) = flume::bounded(4);
        let (tx, network) = flume::bounded(4);
        let mut session = Session {
            settings: Settings {
                enabled: true,
                send: true,
                receive: true,
                pictures: true,
                instant: true,
                files: false,
                receive_files: false,
                recent: Default::default(),
            },
            commands,
            events,
            tx,
            policy_due: false,
            request_due: true,
            peer_accepts: Some(true),
            peer_images: true,
            peer_files: false,
            changed_due: false,
            local: Local::at(Some(1)),
            latest: Latest::new("here".into()),
            recent: VecDeque::new(),
            history: History::default(),
            files: None,
            key: RandomState::new(),
            echo: None,
            incoming: None,
            outgoing: Some(Pending {
                offer: Outgoing::text(
                    "old".into(),
                    Stamp {
                        ts: 1,
                        o: "here".into(),
                    },
                ),
                signature: 1,
                trigger: Trigger::Change,
                record: Some(Record::text("old", false, 1)),
            }),
        };
        session.history.add(
            Record::text("local-only", true, 2),
            &session.settings.recent,
        );
        session.local.instant_copy = true;
        session.private_write(42, Some(2));
        session.wire(json!({"t":"clip.request"})).unwrap();
        session
            .wire(json!({"t":"clip.recent","cmd":"clear"}))
            .unwrap();
        session.switch();
        session.pump();
        assert!(network.is_empty());
        assert!(session.local.trigger.is_none());
        assert_eq!(session.history.view().entries.len(), 1);
        assert!(session.is_echo(42));

        // File policy is independent of image support and custom hotkeys.
        let mut settings = session.settings.clone();
        settings.receive_files = true;
        session.configure(settings);
        session.pump();
        assert_eq!(network.try_recv().unwrap()["files"], true);
        session
            .wire(json!({"t":"clip.policy","accept":true}))
            .unwrap();
        assert!(!session.peer_files);
        session
            .wire(json!({"t":"clip.policy","accept":true,"files":true}))
            .unwrap();
        assert!(session.peer_files);
        // A stale transfer must be rejected before opening the real clipboard.
        let live = std::sync::Arc::new(());
        session
            .command(Command::SetFiles(
                vec!["unused".into()],
                1,
                std::sync::Arc::downgrade(&live),
            ))
            .unwrap();
        assert_eq!(session.local.sequence, Some(2));
    }
}
