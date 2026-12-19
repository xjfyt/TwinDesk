use crate::{
    Command, Event, Peer, Settings, picture, platform,
    recent::{Action, History, ImageProgress, Record},
    wire::{self, Incoming, Origin, Outgoing},
};
use flume::{Receiver, RecvTimeoutError, Sender};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    hash::{BuildHasher, RandomState},
    path::PathBuf,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use twindesk_core::clipboard::{Latest, Stamp};

pub type ClipResult<T> = Result<T, &'static str>;
pub const MAX_TEXT: usize = crate::recent::MAX_TEXT_BYTES;
pub const READ_FAILED: &str = "无法读取系统剪贴板";
pub const WRITE_FAILED: &str = "无法写入系统剪贴板";
const SUPERSEDED: &str = "本机剪贴板已更新，已跳过旧内容";
pub const TOO_LARGE: &str = "剪贴板内容过大，已跳过";
// A session can end mid-presentation. Do not offer its last clipboard
// generation on the first switch of a new primary session.
static REQUIRE_FRESH_COPY: AtomicBool = AtomicBool::new(false);

const POLL: Duration = Duration::from_millis(125);
const IDLE_CHECK: Duration = Duration::from_secs(3);
const ECHO_WINDOW: Duration = Duration::from_secs(3);

// The OS private format is the first line of defence. Some clipboard
// managers republish a copy without it. Share only a short list of keyed
// fingerprints of private writes, never user data or ordinary local sends.
static KEY: LazyLock<RandomState> = LazyLock::new(RandomState::new);
static PRIVATE_WRITES: Mutex<VecDeque<(u64, Instant)>> = Mutex::new(VecDeque::new());

fn private_echo(signature: u64, changed: Instant) -> bool {
    // Measure at the copy, not at a potentially much later switch. Managers
    // may strip private formats on the same desktop as well as on a tablet.
    PRIVATE_WRITES.lock().unwrap().iter().any(|&(hash, at)| {
        hash == signature && changed.max(at).duration_since(changed.min(at)) < ECHO_WINDOW
    })
}

fn file_fingerprint(paths: &[PathBuf]) -> u64 {
    #[cfg(windows)]
    {
        use std::hash::{Hash, Hasher};

        // Canonical stage paths have a verbatim prefix that DROPFILES strips
        // for Explorer. Hash the actual form written to the OS, without
        // touching the filesystem or allocating another list of paths.
        let mut hash = KEY.build_hasher();
        for path in paths {
            platform::disk_path(path).hash(&mut hash);
        }
        hash.finish()
    }
    #[cfg(not(windows))]
    KEY.hash_one(paths)
}

pub(super) fn now_ms() -> u64 {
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
    fn fingerprint(&self) -> u64 {
        let key = &*KEY;
        match self {
            Self::Text(text) => key.hash_one(text),
            Self::Image(image) => key.hash_one((image.dimensions(), image.as_raw())),
            Self::Files(paths) => file_fingerprint(paths),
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
    // File sharing is granted per local copy, including in switch mode.
    files_allowed: bool,
    read_after: Instant,
    retry_since: Option<Instant>,
    offered: bool,
}

impl Local {
    // Instant mode starts at the current OS sequence, without reading the
    // pre-existing content. An explicit switch can offer it once.
    fn baseline() -> Self {
        Self::at(platform::sequence())
    }

    fn reset(&mut self, sequence: Option<u64>, skip: bool) {
        // Removing the final exclusion must not release a previously blocked
        // copy on the next switch, even across a second settings change.
        let skip = skip || (self.sequence == sequence && self.offered);
        *self = Self::at(sequence);
        self.offered = skip;
    }

    fn at(sequence: Option<u64>) -> Self {
        let changed = Instant::now();
        Self {
            sequence,
            changed,
            read_after: changed + POLL,
            stamp: None,
            trigger: None,
            instant_copy: false,
            files_allowed: false,
            retry_since: None,
            offered: false,
        }
    }

    // Unrelated commands and duplicate native notifications must not turn a
    // transient failure into a tight loop of reads or image decodes.
    fn retry_read(&mut self, error: &'static str, now: Instant) -> bool {
        let Some(next) = retry_at(&mut self.retry_since, now, error == READ_FAILED) else {
            return false;
        };
        self.read_after = next;
        true
    }
}

// A busy clipboard often clears within a frame or two. Give the first
// lock retry a short delay, then space out attempts until a fixed deadline.
fn retry_at(since: &mut Option<Instant>, now: Instant, busy: bool) -> Option<Instant> {
    let first = since.is_none();
    let deadline = *since.get_or_insert(now) + Duration::from_secs(1);
    let delay = if first && busy {
        Duration::from_millis(25)
    } else {
        POLL
    };
    (now < deadline).then(|| (now + delay).min(deadline))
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
    retry_since: Option<Instant>,
    next: Instant,
}

impl PendingFiles {
    fn retry_write(&mut self, now: Instant) -> bool {
        let Some(next) = retry_at(&mut self.retry_since, now, true) else {
            return false;
        };
        self.next = next;
        true
    }
}

#[derive(Default)]
struct ImageControl {
    peer_flow: bool,
    advertised: bool,
    reply: Option<Value>,
    cancel: Option<Value>,
}

impl ImageControl {
    fn pending(&self) -> bool {
        self.reply.is_some() || self.cancel.is_some()
    }

    // The next acknowledgement subsumes the previous one. Never lose a
    // cancellation just because the shared queue was full for this turn.
    fn flush(&mut self, tx: &Sender<Value>) {
        for slot in [&mut self.cancel, &mut self.reply] {
            if let Some(m) = slot.take()
                && let Err(e) = tx.try_send(m)
            {
                *slot = Some(e.into_inner());
                break;
            }
        }
    }
}

struct Session {
    tablet: bool,
    flow: ImageControl,
    presenting: bool,
    settings: Settings,
    commands: Receiver<Command>,
    events: Sender<Event>,
    tx: Sender<Value>,
    policy_due: bool,
    queue_announced: bool,
    request_due: bool,
    announced: Option<Stamp>,
    peer_accepts: Option<bool>,
    peer_images: bool,
    peer_files: bool,
    peer_sends_files: Option<bool>,
    changed_due: bool,
    local: Local,
    latest: Latest,
    recent: VecDeque<Origin>,
    history: History,
    echo: Option<(u64, Instant)>,
    incoming: Option<Incoming>,
    outgoing: Option<Pending>,
    files: Option<PendingFiles>,
    pending_file_status: Option<&'static str>,
}

impl Session {
    fn status(&self, text: &'static str) {
        let _ = self.events.try_send(Event::Status(text.into()));
    }

    // A busy runtime must not leave a completed file copy looking in progress.
    // Only the latest receipt is useful, and it contains no clipboard data.
    fn file_status(&mut self, text: &'static str) {
        self.pending_file_status = self
            .events
            .try_send(Event::FileStatus(text.into()))
            .is_err()
            .then_some(text);
    }

    fn flush_file_status(&mut self) {
        if !self.events.is_full()
            && let Some(text) = self.pending_file_status.take()
        {
            self.file_status(text);
        }
    }

    fn cancel_output(&mut self) {
        if let Some(m) = self.outgoing.take().and_then(|p| p.offer.cancel()) {
            self.flow.cancel = Some(m);
        }
    }

    fn remember(&mut self, origin: Origin) {
        if self.recent.len() == 64 {
            self.recent.pop_front();
        }
        self.recent.push_back(origin);
    }

    fn retire_image(&mut self, mut origin: Origin) {
        // Don't resurrect a discarded image on a delayed header. A fresh
        // attempt with a different ID can still use the same timestamp.
        origin.stamp = None;
        self.remember(origin);
    }

    fn drop_input(&mut self) {
        if let Some(image) = self.incoming.take() {
            if let Some(m) = image.reply(true) {
                self.flow.reply = Some(m);
            }
            self.retire_image(image.origin);
        }
    }

    fn local_copy(&mut self) -> Stamp {
        let now = now_ms();
        // A local copy after a peer's header or announcement must win
        // even when the peer's clock runs ahead. Observe bounded stamps
        // only when issuing our own, never on a failed transfer alone.
        if let Some(stamp) = self.announced.take() {
            self.latest.accept(now, Some(stamp), None);
        }
        if let Some(stamp) = self.incoming.as_ref().and_then(|i| i.origin.stamp.clone()) {
            self.latest.accept(now, Some(stamp), None);
        }
        self.latest.copied(now)
    }

    fn reanchor(&mut self, sequence: Option<u64>, skip: bool) {
        // A local copy may arrive between watch() and the policy update.
        // Anchoring silently would let an older in-flight image replace it.
        if sequence != self.local.sequence {
            if sequence.is_some() && self.local.sequence.is_some() {
                self.local_copy();
                self.changed_due = true;
            }
            self.drop_input();
            self.request_due = false;
        }
        self.cancel_output();
        self.local.reset(sequence, skip);
    }

    fn presentation(&mut self, on: bool, sequence: Option<u64>) {
        if self.presenting != on {
            self.presenting = on;
            self.policy_due |= self.settings.enabled && self.auto_send() && self.settings.files;
            REQUIRE_FRESH_COPY.store(true, Ordering::Relaxed);
            self.reanchor(sequence, true);
        }
    }

    fn auto_send(&self) -> bool {
        self.settings.send
            && self
                .settings
                .targets
                .unwrap_or_default()
                .includes(self.tablet)
    }

    fn can_schedule(&self) -> bool {
        !self.presenting
            && self.settings.enabled
            && self.auto_send()
            && self.peer_accepts != Some(false)
    }

    fn can_share_files(&self) -> bool {
        // Retain a fresh copy while waiting for the very first policy.
        // offer() still requires both explicit peer grants before any read.
        self.can_schedule()
            && self.settings.files
            && (self.peer_accepts.is_none() || self.peer_files)
    }

    fn receives(&self) -> bool {
        self.settings.enabled && self.settings.receive
    }

    fn receives_queue(&self) -> bool {
        self.receives() && self.settings.recent.receive_queue && self.settings.recent.recording()
    }

    fn restrict(&mut self) {
        if (!self.receives() || !self.settings.receive_files) && self.files.take().is_some() {
            self.file_status("已取消写入系统文件剪贴板");
        }
        if !self.receives() {
            self.request_due = false;
            self.announced = None;
        }
        if !self.receives() || !self.settings.pictures {
            self.drop_input();
            self.flow.advertised = false;
        }
        // A policy change can revoke an existing generation. Re-enabling
        // either end must not let a later switch or clip.request pull it.
        self.local.files_allowed &= self.can_share_files();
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
            self.cancel_output();
        }
    }

    fn configure(&mut self, settings: Settings) {
        // A live direction change must not import desktop history or files.
        let settings = if self.tablet {
            crate::tablet_settings(settings)
        } else {
            settings
        };
        let old = &self.settings;
        let rerouted = old.targets != settings.targets;
        self.policy_due |= rerouted
            || old.enabled != settings.enabled
            || old.receive != settings.receive
            || old.recent.receive_queue != settings.recent.receive_queue
            || old.recent.recording() != settings.recent.recording()
            || old.pictures != settings.pictures
            || old.receive_files != settings.receive_files
            || old.send != settings.send
            || old.files != settings.files;
        self.history.configure(&old.recent, &settings.recent);
        let exclusions_changed = old.recent.skip_apps != settings.recent.skip_apps;
        let policy_changed = exclusions_changed || old.recent.max_kb != settings.recent.max_kb;
        // watch() already tracks the current sequence in switch mode. Keep
        // its stamp and any in-flight switch when instant mode is selected.
        let resumed = settings.enabled && settings.send && (!old.enabled || !old.send);
        if rerouted
            || policy_changed
            || resumed
            || (settings.enabled && (!old.enabled || (!old.send && !old.receive)))
        {
            self.reanchor(
                platform::sequence(),
                rerouted || exclusions_changed || resumed || !settings.recent.skip_apps.is_empty(),
            );
        }
        if !settings.recent.recording()
            && let Some(pending) = &mut self.outgoing
        {
            pending.record = None;
        }
        if self.settings.pictures && !settings.pictures {
            self.request_due = false;
        }
        self.settings = settings;
        self.queue_announced &= self.receives_queue();
        self.restrict();
    }

    fn watching(&self) -> bool {
        self.settings.enabled && (self.auto_send() || self.settings.receive)
    }

    fn watch(&mut self) {
        if self.watching() {
            self.observe(platform::sequence());
        }
    }

    fn observe(&mut self, seq: Option<u64>) {
        if seq == self.local.sequence {
            return;
        }
        // Track the time of the copy even in switch mode. No text or pixels
        // are read until an allowed send. A newer local copy wins over a
        // partially received image even from a legacy, unstamped peer.
        let fresh = seq.is_some() && self.local.sequence.is_some();
        let stamp = fresh.then(|| self.local_copy());
        self.drop_input();
        self.cancel_output();
        self.request_due = false;
        self.local = Local::at(seq);
        if fresh {
            self.local.stamp = stamp;
            self.changed_due = true;
        }
        if self.presenting || !self.auto_send() {
            self.local.offered = true;
            return;
        }
        if !fresh && REQUIRE_FRESH_COPY.load(Ordering::Relaxed) {
            self.local.offered = true;
            return;
        }
        if fresh && !self.tablet {
            REQUIRE_FRESH_COPY.store(false, Ordering::Relaxed);
        }
        if !self.settings.recent.skip_apps.is_empty()
            && (!fresh || platform::excluded(&self.settings.recent))
        {
            self.local.offered = true;
            return;
        }
        self.local.files_allowed = fresh && self.can_share_files();
        if fresh && self.can_schedule() && self.settings.instant {
            self.local.instant_copy = true;
            self.local.trigger = Some(Trigger::Change);
        }
    }

    fn switch(&mut self) {
        // A new tablet session or explicit routing choice requires a fresh
        // copy, even if the clipboard sequence was unavailable at startup.
        if (self.tablet || self.settings.targets.is_some()) && self.local.stamp.is_none() {
            return;
        }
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
        if Instant::now() < self.local.read_after {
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
            self.settings.files && self.peer_files && self.local.files_allowed,
            // Keep the legacy macOS Universal Clipboard text exception
            // only for ungrouped primary sessions.
            trigger == Trigger::Switch && !self.tablet && self.settings.targets.is_none(),
            expected,
            &self.settings.recent,
        );
        if let Err(error @ (READ_FAILED | picture::INVALID)) = read
            && self.local.retry_read(error, Instant::now())
        {
            // A switch can occur hours after the copy. Measure contention
            // from the first failed read, not from the copy itself. A format
            // that is declared but not rendered yet (for example a bitmap
            // being produced by an IM client) gets the same short retry.
            self.local.trigger = Some(trigger);
            return Ok(());
        }
        self.local.retry_since = None;
        let Some((item, sequence)) = read? else {
            return Ok(());
        };
        self.local.sequence = Some(sequence);
        // Clipboard managers can republish our write without its private
        // format. Compare before re-encoding, which can resize the image.
        let mut signature = item.fingerprint();
        if self.is_echo(signature) || private_echo(signature, self.local.changed) {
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
                let Some(bytes) = picture::for_peer(&mut image, || {
                    self.watch();
                    self.local.sequence == Some(sequence)
                        && !self.commands.is_disconnected()
                        && !self.tx.is_disconnected()
                })?
                else {
                    return Ok(());
                };
                let (w, h) = image.dimensions();
                // History and the outgoing stream retain the same encoded
                // buffer until the last part is queued or the job is cancelled.
                let png = std::sync::Arc::new(bytes);
                let record = record
                    .then(|| Record::image(&image, png.clone(), false, now_ms()).ok())
                    .flatten();
                if image.dimensions() != original {
                    signature = Item::Image(image).fingerprint();
                }
                (
                    Outgoing::image((png, w, h), stamp, self.flow.peer_flow),
                    record,
                )
            }
            Item::Files(paths) => {
                // File lists travel through the files worker, never the
                // text/picture wire.
                self.watch();
                if self.local.sequence == Some(sequence) {
                    self.local.offered = self.events.try_send(Event::Files(paths)).is_ok();
                    if !self.local.offered {
                        self.local.trigger = Some(trigger);
                        self.local.read_after = Instant::now() + POLL;
                    }
                }
                return Ok(());
            }
        };
        self.watch();
        if self.local.sequence != Some(sequence) {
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
                return Err(SUPERSEDED);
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
        let signature = item.fingerprint();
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
            self.remember(origin);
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
        {
            let mut writes = PRIVATE_WRITES.lock().unwrap();
            if writes.len() >= 16 {
                writes.pop_front();
            }
            writes.push_back((signature, Instant::now()));
        }
        if self.files.take().is_some() {
            self.file_status(SUPERSEDED);
        }
        self.echo = Some((signature, Instant::now()));
        self.local = Local::at(sequence);
        self.local.offered = true;
        self.drop_input();
        self.cancel_output();
        self.request_due = false;
    }

    fn stage_image(&mut self, image: Incoming) {
        if !image.complete()
            && !image.png.is_empty()
            && let Some(reply) = image.reply(false)
        {
            self.flow.reply = Some(reply);
        }
        self.incoming = Some(image);
    }

    fn finish_image(&mut self) -> ClipResult<()> {
        // A cancellation, a newer header or a settings change may already
        // follow the final part. Leave the bytes in the single incoming slot
        // so normal command processing can discard them before decoding.
        let Some(image) = self.incoming.as_ref().filter(|i| i.complete()) else {
            return Ok(());
        };
        if !self.commands.is_empty() {
            return Ok(());
        }
        let pixels = match picture::decode(&image.png) {
            Ok(pixels) => pixels,
            Err(error) => {
                self.drop_input();
                return Err(error);
            }
        };
        // A copy made during decode wins. Keep the header until watch()
        // has accounted for the peer's timestamp, even with clock skew.
        self.watch();
        let Some(image) = self.incoming.take() else {
            return Ok(());
        };
        // Return the final credit only after successful publication.
        let success = image.reply(false);
        if let Some(stop) = image.reply(true) {
            self.flow.reply = Some(stop);
        }
        if let Some(next) = self.candidate(&image.origin) {
            if let Err(error) = self.apply(
                Item::Image(pixels),
                image.origin.clone(),
                next,
                Some(image.png),
            ) {
                self.retire_image(image.origin);
                return Err(error);
            }
            if success.is_some() {
                self.flow.reply = success;
            }
        }
        Ok(())
    }

    fn wire(&mut self, mut m: Value) -> ClipResult<()> {
        match m["t"].as_str() {
            Some("clip.policy") => {
                // Directional status only. Receiving files still requires a local
                // grant, a verified manifest and an unchanged clipboard.
                let sends_files = m["sendFiles"].as_bool();
                self.history.dirty |= self.peer_accepts != Some(m["accept"] == true)
                    || self.peer_images != (m["images"] == true)
                    || self.peer_files != (m["files"] == true)
                    || self.peer_sends_files != sends_files;
                self.peer_sends_files = sends_files;
                self.peer_accepts = Some(m["accept"] == true);
                // Original clients can put the latest item on the clipboard.
                // A manual history-only send therefore needs a stronger opt-in.
                let peer_history_only =
                    m["accept"] == true && m["queue"] == true && m["queueHistoryOnly"] == true;
                if self.history.peer_history_only != peer_history_only {
                    self.history.peer_history_only = peer_history_only;
                    self.history.send_notice = None;
                    self.history.dirty = true;
                }
                self.peer_images = m["images"] == true;
                self.flow.peer_flow = self.peer_images && m["imageFlow"] == 1;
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
            Some("clip.image.ack") => {
                if let Some(p) = &mut self.outgoing
                    && p.offer.acknowledge(&m)
                {
                    self.outgoing = None;
                    self.local.instant_copy = false;
                    self.status("对方已停止接收这张图片");
                }
            }
            Some("clip.image.cancel") => {
                if self
                    .incoming
                    .as_ref()
                    .is_some_and(|image| image.matches(&m) && image.flow)
                {
                    self.drop_input();
                    self.flow.reply = None;
                }
            }
            _ if !self.receives() => {}
            Some("clip.queue") if self.queue_announced && self.receives_queue() => {
                let items = wire::queued_text(&m, now_ms())?;
                self.history.receive_queue(items, &self.settings.recent);
            }
            Some("clip.latest") => {
                if (m["kind"] == "text" || (m["kind"] == "image" && self.settings.pictures))
                    && let Some(origin) = Origin::parse(&m)
                    && self.candidate(&origin).is_some()
                    && let Some(stamp) = origin.stamp
                {
                    // Don't commit the announcement as clipboard content:
                    // its response must still be eligible before a new local copy.
                    if self.announced.as_ref().is_none_or(|old| stamp.ts >= old.ts) {
                        self.announced = Some(stamp);
                    }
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
                if m["flow"] == 1 && !self.flow.advertised {
                    return Ok(());
                }
                if self.candidate(&origin).is_some() {
                    let image = Incoming::header(&m, origin)?;
                    self.drop_input();
                    self.stage_image(image);
                } else if m["flow"] == 1
                    && self.flow.reply.is_none()
                    && !self.incoming.as_ref().is_some_and(|i| i.matches(&m))
                {
                    // Never displace an active cumulative ACK or terminal
                    // receipt to reject a stale header for another ID.
                    self.flow.reply =
                        Some(json!({"t":"clip.image.ack","id":m["id"],"stopped":true}));
                }
            }
            Some("clip.image.part") if self.settings.pictures => {
                if let Some(mut image) = self.incoming.take_if(|i| !i.complete() && i.matches(&m)) {
                    if let Err(error) = image.part(&m) {
                        self.incoming = Some(image);
                        self.drop_input();
                        return Err(error);
                    }
                    self.stage_image(image);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn send_to_history(&self, text: String) -> ClipResult<()> {
        if !self.settings.enabled
            || !self.settings.send
            || !self.history.peer_history_only
            || self.commands.is_disconnected()
            || self.tx.is_disconnected()
        {
            return Err("对方未允许仅接收至最近记录");
        }
        validate(&text)?;
        if text.len() > self.settings.recent.max_kb.min(256) * 1024 {
            return Err(TOO_LARGE);
        }
        let mut message = json!({"t":"clip.queue","items":[{"at":now_ms()}]});
        message["items"][0]["text"] = Value::String(text);
        self.tx
            .try_send(message)
            .map_err(|_| "发送队列繁忙，请稍后重试")
    }

    fn edit_recent(&mut self, action: Action) -> ClipResult<()> {
        self.history.expire();
        let (expected, item) = match action {
            Action::SendText(text) => {
                self.history.send_notice = Some(match self.send_to_history(text) {
                    Ok(()) => "文字已加入发送队列，对方可在最近记录中查看",
                    Err(error) => error,
                });
                self.history.dirty = true;
                return Ok(());
            }
            Action::Pin(id, on) => return self.history.pin(id, on, self.settings.recent.size),
            Action::Remove(id) => return self.history.remove(id),
            Action::Clear => {
                self.history.clear();
                return Ok(());
            }
            Action::SendSelection(ids) => {
                let text = self.history.selection(&ids, true)?;
                self.send_to_history(text)?;
                self.history
                    .notify("所选文字已加入发送队列，双方剪贴板保持不变");
                return Ok(());
            }
            Action::Copy(id) => (platform::sequence(), self.history.item(id)?),
            Action::Merge(ids) => (platform::sequence(), self.history.merge(&ids)?),
        };
        self.copy_locally(item, expected)?;
        self.history.notify("已复制到本机剪贴板");
        Ok(())
    }

    // Drop messages and history copies share private OS formats. Neither
    // should take the ordinary CopyText path, even during instant sharing.
    fn copy_locally(&mut self, item: Item, expected: Option<u64>) -> ClipResult<()> {
        let signature = item.fingerprint();
        let sequence = self.write(item, true, expected)?;
        self.local_publication(signature, sequence);
        Ok(())
    }

    fn local_publication(&mut self, signature: u64, sequence: Option<u64>) {
        self.local_copy();
        self.private_write(signature, sequence);
        self.changed_due = true;
    }

    #[cfg(windows)]
    fn recall(
        &mut self,
        id: u64,
        expected: u64,
        reply: &Sender<ClipResult<u64>>,
    ) -> ClipResult<u64> {
        self.history.expire();
        let item = self.history.item(id)?;
        let signature = item.fingerprint();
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
        self.local_publication(signature, sequence);
        sequence.ok_or(WRITE_FAILED)
    }

    fn command(&mut self, command: Command) -> ClipResult<()> {
        // Settings come from the local supervisor. configure() applies the
        // tablet-only caps again before accepting a live restriction.
        if self.tablet
            && !matches!(
                command,
                Command::Switch | Command::Wire(_) | Command::Settings(_)
            )
        {
            return Ok(());
        }
        match command {
            #[cfg(windows)]
            Command::Recall(id, expected, reply) => {
                let result = self.recall(id, expected, &reply);
                let _ = reply.try_send(result);
            }
            Command::Presentation(on) => self.presentation(on, platform::sequence()),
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
            Command::CopyLocalText(text) => {
                validate(&text)?;
                self.copy_locally(Item::Text(text), platform::sequence())?;
                self.status("已复制到本机剪贴板");
            }
            Command::SetFiles(paths, expected, live) => {
                if !self.receives() || !self.settings.receive_files || paths.is_empty() {
                    self.file_status("已取消写入系统文件剪贴板");
                    return Ok(());
                }
                if !self.file_copy_current(expected, &live) {
                    return Ok(());
                }
                let now = Instant::now();
                self.files = Some(PendingFiles {
                    paths,
                    expected,
                    live,
                    retry_since: None,
                    next: now,
                });
            }
        }
        Ok(())
    }

    fn file_copy_current(&mut self, expected: u64, live: &std::sync::Weak<()>) -> bool {
        if self.local.sequence != Some(expected) {
            self.file_status(SUPERSEDED);
            return false;
        }
        if live.upgrade().is_none() {
            self.file_status("已取消写入系统文件剪贴板");
            return false;
        }
        true
    }

    // Some apps briefly keep the OS clipboard locked after a copy. Retry
    // publication only, never re-request the batch or issue extra pastes.
    fn publish_files(&mut self) {
        // A delayed Event::Local must describe the pre-publication sequence.
        // Letting a full event queue carry it across the write would revoke
        // the very staging files that Finder or Explorer is about to paste.
        if self.changed_due {
            return;
        }
        let Some(mut pending) = self.files.take_if(|f| f.next <= Instant::now()) else {
            return;
        };
        if !self.file_copy_current(pending.expected, &pending.live) {
            return;
        }
        let result = crate::publish_files(pending.paths.clone(), pending.expected, || {
            !self.commands.is_disconnected()
                && !self.tx.is_disconnected()
                && pending.live.upgrade().is_some()
        });
        let message = match result {
            Ok(sequence) => {
                self.local_copy();
                self.private_write(file_fingerprint(&pending.paths), sequence);
                "已接收对方的剪贴板文件，可直接粘贴"
            }
            Err(WRITE_FAILED)
                if platform::sequence() == Some(pending.expected)
                    && pending.live.strong_count() != 0
                    && pending.retry_write(Instant::now()) =>
            {
                self.files = Some(pending);
                return;
            }
            Err(error) => error,
        };
        self.file_status(message);
    }

    fn pump(&mut self) {
        // A backlog can delay new payloads, but must not stall the peer's
        // image window or hold a pending cancellation behind unrelated work.
        self.flow.flush(&self.tx);
        if !self.commands.is_empty() {
            return;
        }
        self.publish_files();
        if self.flow.pending() {
            return;
        }
        if self.policy_due {
            let accept = self.receives();
            let queue = self.receives_queue();
            let policy = json!({
                "t": "clip.policy", "accept": accept, "images": accept && self.settings.pictures,
                "files": accept && self.settings.receive_files,
                "sendFiles": !self.presenting && self.settings.enabled && self.auto_send() && self.settings.files,
                "queue": queue, "queueHistoryOnly": queue, "imageFlow": u8::from(!self.tablet)
            });
            if self.tx.try_send(policy).is_err() {
                return;
            }
            self.policy_due = false;
            self.queue_announced = queue;
            self.flow.advertised = accept && self.settings.pictures && !self.tablet;
        }
        if self.request_due && self.tx.try_send(json!({"t":"clip.request"})).is_ok() {
            self.request_due = false;
        }
        if self.incoming.is_none()
            && let Some(pending) = &mut self.outgoing
        {
            let offer = &mut pending.offer;
            if offer.expired() {
                self.cancel_output();
                self.local.instant_copy = false;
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

    fn image_progress(&self) -> Option<ImageProgress> {
        if let Some(image) = &self.incoming {
            return image.percent().map(ImageProgress::Receiving);
        }
        self.outgoing
            .as_ref()?
            .offer
            .percent()
            .map(ImageProgress::Sending)
    }

    fn wait_duration(&self, wait: Duration, notified: bool, now: Instant) -> Duration {
        let wait = match &self.files {
            Some(files) if !self.changed_due => wait.min(files.next.saturating_duration_since(now)),
            _ => wait,
        };
        if self.local.trigger.is_some()
            && self.local.sequence.is_some()
            && self.peer_accepts == Some(true)
            && self.incoming.is_none()
            && !self.changed_due
        {
            // The deadline can pass between offer() and this wait.
            wait.min(self.local.read_after.saturating_duration_since(now))
        } else if wait == POLL
            && (notified || !self.watching())
            && self.incoming.is_none()
            && self.outgoing.is_none()
            && self.files.is_none()
            && !self.changed_due
            && self.pending_file_status.is_none()
            && !self.history.dirty
        {
            IDLE_CHECK
        } else {
            wait
        }
    }

    fn wait_for_work(
        &self,
        changes: Option<&Receiver<()>>,
        wait: Duration,
    ) -> Result<Command, RecvTimeoutError> {
        // Keep the fast path for an image stream with available credit.
        if wait.is_zero() {
            return self.commands.recv_timeout(wait);
        }
        let changes = changes.filter(|rx| self.watching() && !rx.is_disconnected());
        let wait = self.wait_duration(wait, changes.is_some(), Instant::now());
        let Some(changes) = changes else {
            return self.commands.recv_timeout(wait);
        };
        // A second copy during settling or an ACK wait starts its own privacy
        // interval immediately. The notification carries no clipboard data.
        flume::Selector::new()
            .recv(&self.commands, |c| {
                c.map_err(|_| RecvTimeoutError::Disconnected)
            })
            .recv(changes, |_| Err(RecvTimeoutError::Timeout))
            .wait_timeout(wait)
            .unwrap_or(Err(RecvTimeoutError::Timeout))
    }

    fn process(&mut self) {
        let mut displayed = None;
        let mut refreshed = Instant::now();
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
                    json!({"t":"clip.policy","accept":false,"files":false,"images":false,"sendFiles":false}),
                );
                while self.commands.recv().is_ok() {}
                break;
            }
            // Every command is preceded by a fresh sample. Avoid querying
            // the OS twice per queued command in a burst of image parts.
            if self.commands.is_empty() || self.changed_due {
                self.watch();
            }
            if self.incoming.as_ref().is_some_and(Incoming::expired) {
                self.drop_input();
                self.status("图片接收中断，请重新复制");
            }
            if let Err(error) = self.finish_image() {
                self.status(error);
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
            if self.commands.is_empty() && !self.changed_due {
                if let Err(e) = self.offer() {
                    self.status(e);
                }
                if self.changed_due {
                    // A copy overtook conversion. Invalidate any previous
                    // file batch without waiting for the next poll.
                    continue;
                }
            }
            if self.commands.is_disconnected() {
                break;
            }
            self.pump();
            self.history.poll_save();
            let progress = self.image_progress();
            if displayed != progress
                && (progress.is_none() || refreshed.elapsed() >= Duration::from_millis(150))
            {
                self.history.dirty = true;
            }
            self.flush_file_status();
            if self.history.dirty && !self.events.is_full() {
                let mut view = self.history.view();
                view.peer_accepts = self.peer_accepts;
                view.peer_images = self.peer_images;
                view.peer_files = self.peer_files;
                view.peer_sends_files = self.peer_sends_files;
                view.image_progress = progress;
                self.history.dirty = self.events.try_send(Event::Recent(view)).is_err();
                if !self.history.dirty {
                    displayed = progress;
                    refreshed = Instant::now();
                }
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
            } else if (self.outgoing.as_ref().is_some_and(|p| !p.offer.waiting())
                && self.incoming.is_none())
                || self.flow.pending()
                || self.policy_due
                || self.request_due
            {
                Duration::from_millis(10)
            } else {
                POLL
            };
            #[cfg(windows)]
            let changes = if self.watching() {
                Some(&monitor.get_or_insert_with(platform::Monitor::start).changes)
            } else {
                monitor = None;
                None
            };
            #[cfg(target_os = "linux")]
            let changes = Some(&events);
            #[cfg(not(any(target_os = "linux", windows)))]
            let changes = None;
            let next = self.wait_for_work(changes, wait);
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

pub(super) fn run(
    id: String,
    settings: Settings,
    commands: Receiver<Command>,
    events: Sender<Event>,
    outgoing: Sender<Value>,
    peer: Peer,
) -> anyhow::Result<()> {
    anyhow::ensure!(wire::valid_id(&id), "本机剪贴板设备标识无效");
    let (tablet, profile) = match peer {
        Peer::Primary(profile) => (false, profile),
        Peer::Tablet => (true, PathBuf::new()),
    };
    let mut local = Local::baseline();
    local.offered = settings.targets.is_some()
        || !settings.recent.skip_apps.is_empty()
        || REQUIRE_FRESH_COPY.load(Ordering::Relaxed);
    Session {
        tablet,
        flow: ImageControl::default(),
        presenting: false,
        history: History::new(profile, id.clone(), &settings.recent),
        settings,
        commands,
        events,
        tx: outgoing,
        policy_due: true,
        queue_announced: false,
        request_due: false,
        announced: None,
        peer_accepts: None,
        peer_images: false,
        peer_files: false,
        peer_sends_files: None,
        changed_due: false,
        local,
        latest: Latest::new(id),
        recent: VecDeque::new(),
        echo: None,
        incoming: None,
        outgoing: None,
        files: None,
        pending_file_status: None,
    }
    .process();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_exclusions_keeps_the_current_copy_private() {
        let mut local = Local::at(Some(10));
        local.trigger = Some(Trigger::Switch);
        local.reset(Some(11), true);
        assert!(local.offered && local.trigger.is_none());
        local.reset(Some(11), false);
        assert!(local.offered);
        local.reset(Some(12), false);
        assert!(!local.offered);
    }

    #[test]
    fn last_file_receipt_survives_a_busy_clipboard_queue() {
        let (mut session, _commands, _network) = session_with_pending_offer();
        let (events, rx) = flume::bounded(1);
        session.events = events;
        session.status("busy");
        session.file_status("old");
        session.file_status(SUPERSEDED);
        session.flush_file_status();
        assert!(matches!(rx.try_recv(), Ok(Event::Status(_))));
        session.flush_file_status();
        assert!(matches!(rx.try_recv(), Ok(Event::FileStatus(s)) if s == SUPERSEDED));
        session.flush_file_status();
        assert!(rx.is_empty());
    }

    fn session_with_pending_offer() -> (Session, Sender<Command>, Receiver<Value>) {
        let (command, commands) = flume::bounded(1);
        let (events, _event) = flume::bounded(4);
        let (tx, network) = flume::bounded(4);
        let session = Session {
            tablet: false,
            flow: ImageControl::default(),
            presenting: false,
            settings: Settings {
                targets: None,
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
            queue_announced: false,
            request_due: true,
            announced: None,
            peer_accepts: Some(true),
            peer_images: true,
            peer_files: false,
            peer_sends_files: None,
            changed_due: false,
            local: Local::at(Some(1)),
            latest: Latest::new("here".into()),
            recent: VecDeque::new(),
            history: History::default(),
            files: None,
            pending_file_status: None,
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
        (session, command, network)
    }

    #[test]
    fn idle_polling_requires_an_active_session_without_a_change_listener() {
        let (mut session, _cmd, _network) = session_with_pending_offer();
        session.outgoing = None;
        session.request_due = false;
        let now = Instant::now();
        assert_eq!(session.wait_duration(POLL, false, now), POLL);
        assert_eq!(session.wait_duration(POLL, true, now), IDLE_CHECK);
        session.settings.enabled = false;
        assert_eq!(session.wait_duration(POLL, false, now), IDLE_CHECK);
        session.settings.enabled = true;
        session.observe(Some(2));
        let due = session.local.read_after;
        assert_eq!(session.wait_duration(POLL, true, due), POLL);
        session.changed_due = false;
        assert_eq!(session.wait_duration(POLL, true, due), Duration::ZERO);
        session.peer_accepts = None;
        assert_eq!(session.wait_duration(POLL, true, due), IDLE_CHECK);
    }

    #[test]
    fn second_copy_wakes_settling_worker_and_starts_a_full_privacy_interval() {
        let (mut session, _cmd, _network) = session_with_pending_offer();
        session.observe(Some(2));
        let (notify, changes) = flume::bounded(1);
        notify.try_send(()).unwrap();
        assert!(matches!(
            session.wait_for_work(Some(&changes), POLL),
            Err(RecvTimeoutError::Timeout)
        ));
        assert!(changes.is_empty(), "notification was deferred until idle");
        session.observe(Some(3));
        assert_eq!(session.local.sequence, Some(3));
        assert_eq!(session.local.read_after, session.local.changed + POLL);
        assert!(session.local.trigger == Some(Trigger::Change));
        assert!(session.outgoing.is_none());
    }

    #[test]
    fn read_retry_deadline_survives_switch_and_request_but_not_a_fresh_copy() {
        let (mut session, _cmd, _network) = session_with_pending_offer();
        session.observe(Some(2));
        let first = session.local.read_after + Duration::from_secs(60);
        assert!(session.local.retry_read(READ_FAILED, first));
        let next = session.local.read_after;
        assert_eq!(next, first + Duration::from_millis(25));
        session.switch();
        session.wire(json!({"t":"clip.request"})).unwrap();
        session.offer().unwrap();
        assert_eq!(session.local.read_after, next);
        assert!(session.local.trigger == Some(Trigger::Switch));
        assert!(session.local.retry_read(picture::INVALID, next));
        assert_eq!(session.local.read_after, next + POLL);
        let deadline = first + Duration::from_secs(1);
        assert!(
            session
                .local
                .retry_read(READ_FAILED, deadline - Duration::from_millis(1))
        );
        assert_eq!(session.local.read_after, deadline);
        assert!(!session.local.retry_read(READ_FAILED, deadline));
        session.observe(Some(3));
        assert!(session.local.retry_since.is_none());
        assert_eq!(session.local.read_after, session.local.changed + POLL);
    }

    #[test]
    fn tablet_switch_waits_for_a_new_local_copy_and_keeps_direction_settings() {
        let (mut session, _cmd, network) = session_with_pending_offer();
        session.tablet = true;
        session.outgoing = None;
        session.request_due = false;
        let mut settings = session.settings.clone();
        settings.instant = false;
        settings.receive = false;
        settings.files = true;
        settings.receive_files = true;
        settings.recent.receive_queue = true;
        settings.recent.save = true;
        settings.recent.max_kb = 64;
        session.configure(settings);
        assert!(!session.settings.recent.recording() && !session.settings.recent.save);
        assert!(!session.settings.recent.receive_queue && !session.settings.receive_files);
        assert_eq!(session.settings.recent.max_kb, 64);
        assert!(session.settings.pictures);
        session.policy_due = true;
        session.pump();
        let policy = network.try_recv().unwrap();
        for key in ["accept", "images", "queue", "files", "sendFiles"] {
            assert_eq!(policy[key], false);
        }
        session.switch();
        assert!(session.local.trigger.is_none());
        session.observe(None);
        session.observe(Some(2));
        session.switch();
        assert!(session.local.trigger.is_none());
        session.observe(Some(3));
        assert!(session.local.trigger.is_none());
        session.switch();
        assert!(session.local.trigger == Some(Trigger::Switch));
    }

    #[test]
    fn live_targets_cancel_pending_payloads_and_never_replay_the_baseline() {
        use crate::Targets;
        for tablet in [false, true] {
            for targets in [
                Targets::Both,
                Targets::Primary,
                Targets::Tablet,
                Targets::Paused,
            ] {
                let (mut session, _cmd, network) = session_with_pending_offer();
                session.tablet = tablet;
                session.request_due = false;
                let mut settings = session.settings.clone();
                settings.files = true;
                settings.receive_files = true;
                settings.targets = Some(targets);
                session.command(Command::Settings(settings)).unwrap();
                assert!(session.outgoing.is_none() && session.receives());
                session.switch();
                assert!(session.local.trigger.is_none());
                session.pump();
                let policy = network.try_recv().unwrap();
                let selected = targets.includes(tablet);
                assert_eq!(policy["sendFiles"], !tablet && selected);
                assert_eq!(policy["files"], !tablet);
                assert_eq!(policy["accept"], true);
                session.observe(None);
                session.observe(Some(3));
                session.switch();
                assert!(session.local.trigger.is_none());
                session.observe(Some(4));
                assert_eq!(session.local.trigger == Some(Trigger::Change), selected);
                session.switch();
                session.wire(json!({"t":"clip.request"})).unwrap();
                assert_eq!(session.local.trigger.is_some(), selected);
                assert!(network.is_empty());
            }
        }
    }

    #[test]
    fn tablet_revocation_reaches_the_worker_through_the_command_queue() {
        let (mut session, cmd, network) = session_with_pending_offer();
        session.tablet = true;
        let mut settings = session.settings.clone();
        settings.send = false;
        settings.receive = false;
        settings.recent.receive_queue = true;
        settings.files = true;
        cmd.try_send(Command::Settings(settings)).unwrap();
        session.pump();
        assert!(network.is_empty());
        session
            .command(session.commands.try_recv().unwrap())
            .unwrap();
        assert!(!session.watching());
        assert!(session.outgoing.is_none());
        assert!(!session.settings.files && !session.settings.recent.receive_queue);
        session.pump();
        assert_eq!(network.try_recv().unwrap()["accept"], false);
        assert!(network.is_empty());
    }

    #[test]
    fn file_permission_is_bound_to_new_local_copies() {
        let (mut session, _cmd, _network) = session_with_pending_offer();
        let policy = |files| json!({"t":"clip.policy","accept":true,"files":files});
        session.wire(policy(true)).unwrap();
        session.observe(Some(2));
        let mut settings = session.settings.clone();
        settings.files = true;
        session.configure(settings.clone());
        session.switch();
        assert!(!session.local.files_allowed);
        assert!(session.local.trigger == Some(Trigger::Switch));

        session.observe(Some(3));
        assert!(session.local.files_allowed);
        session.wire(policy(false)).unwrap();
        session.wire(policy(true)).unwrap();
        session.wire(json!({"t":"clip.request"})).unwrap();
        assert!(!session.local.files_allowed);

        session.observe(Some(4));
        assert!(session.local.files_allowed);
        settings.files = false;
        session.configure(settings.clone());
        settings.files = true;
        session.configure(settings);
        assert!(!session.local.files_allowed);
        session.observe(Some(5));
        assert!(session.local.files_allowed);

        // A copy before the initial handshake is still eligible once the
        // very first affirmative policy arrives, unlike an explicit denial.
        session.peer_accepts = None;
        session.peer_files = false;
        session.observe(Some(6));
        session.wire(policy(true)).unwrap();
        assert!(session.local.files_allowed);
        session.wire(policy(false)).unwrap();
        session.observe(Some(7));
        session.wire(policy(true)).unwrap();
        assert!(!session.local.files_allowed);
    }

    #[test]
    fn delayed_local_event_cannot_revoke_just_published_files() {
        let (mut session, _cmd, _network) = session_with_pending_offer();
        let (tx, events) = flume::bounded(1);
        session.events = tx;
        session.settings.receive_files = true;
        session.observe(Some(2));
        let live = std::sync::Arc::new(());
        session
            .command(Command::SetFiles(
                vec!["unused".into()],
                2,
                std::sync::Arc::downgrade(&live),
            ))
            .unwrap();
        drop(live); // Never touch a native clipboard, even if the gate regresses.
        session.publish_files();
        assert!(session.files.is_some());
        assert!(events.is_empty());
        assert_eq!(session.wait_duration(POLL, true, Instant::now()), POLL);

        session.observe(Some(3));
        session.changed_due = false;
        session.publish_files();
        assert!(session.files.is_none());
        assert!(matches!(events.try_recv(), Ok(Event::FileStatus(s)) if s == SUPERSEDED));
    }

    #[test]
    fn busy_file_write_shortens_first_wait_then_obeys_fixed_deadline() {
        let (mut session, _cmd, _network) = session_with_pending_offer();
        session.settings.receive_files = true;
        let live = std::sync::Arc::new(());
        session
            .command(Command::SetFiles(
                vec!["unused".into()],
                1,
                std::sync::Arc::downgrade(&live),
            ))
            .unwrap();
        let started = Instant::now();
        assert!(session.files.as_mut().unwrap().retry_write(started));
        let delay = Duration::from_millis(25);
        assert_eq!(session.wait_duration(POLL, true, started), delay);
        let next = started + delay;
        assert_eq!(session.wait_duration(POLL, false, next), Duration::ZERO);
        let pending = session.files.as_mut().unwrap();
        assert!(pending.retry_write(next));
        assert_eq!(pending.next, next + POLL);
        let deadline = started + Duration::from_secs(1);
        assert!(pending.retry_write(deadline - Duration::from_millis(2)));
        assert_eq!(pending.next, deadline);
        assert!(!pending.retry_write(deadline));
    }

    #[test]
    fn manager_republished_files_remain_private_on_late_switch() {
        let (mut session, _cmd, _network) = session_with_pending_offer();
        #[cfg(windows)]
        let (stage, republished) = (r"\\?\C:\stage\copy.txt", r"C:\stage\copy.txt");
        #[cfg(not(windows))]
        let (stage, republished) = ("/stage/copy.txt", "/stage/copy.txt");
        let hash = file_fingerprint(&[PathBuf::from(stage)]);
        session.private_write(hash, Some(2));
        session.observe(Some(3));
        session.echo = None; // the switch happened after the live echo guard expired
        let reread = Item::Files(vec![PathBuf::from(republished)]).fingerprint();
        assert_eq!(hash, reread);
        assert!(private_echo(reread, session.local.changed));
        assert!(!private_echo(reread, session.local.changed + ECHO_WINDOW));
    }

    #[test]
    fn private_os_writes_are_not_relayed_to_another_peer() {
        let (mut session, _cmd, _network) = session_with_pending_offer();
        let hash = Item::Text("remote".into()).fingerprint();
        session.private_write(hash, Some(2));
        let changed = Instant::now();
        assert!(private_echo(hash, changed));
        assert!(!private_echo(hash, changed + ECHO_WINDOW));
        let another = Item::Text("tablet".into()).fingerprint();
        session.tablet = true;
        session.private_write(another, Some(3));
        assert!(private_echo(another, Instant::now()));
    }

    #[test]
    fn race_delayed_response_to_latest_cannot_replace_a_new_local_copy() {
        let (mut receiver, _cmd, _wire) = session_with_pending_offer();
        let timestamp = now_ms() + 5000;
        receiver
            .wire(json!({"t":"clip.latest","kind":"text","ts":timestamp,"o":"ahead"}))
            .unwrap();
        let response = Origin::parse(&json!({"t":"clip","ts":timestamp,"o":"ahead"})).unwrap();
        assert!(receiver.candidate(&response).is_some());
        receiver.observe(Some(2));
        assert!(receiver.candidate(&response).is_none());
    }

    #[test]
    fn race_local_copy_follows_an_in_flight_image_even_with_clock_skew() {
        let (mut receiver, _cmd, _wire) = session_with_pending_offer();
        let mut sender = Latest::new("ahead".into());
        let earlier = sender.copied(now_ms() + 5000);
        receiver
            .wire(json!({"t":"clip.image","id":"screenshot","ts":earlier.ts,
            "o":earlier.o,"bytes":300_000,"parts":2}))
            .unwrap();
        receiver.observe(Some(2));
        let text = receiver.local.stamp.clone();
        assert!(receiver.incoming.is_none() && receiver.local.instant_copy);
        assert!(
            sender.accept(now_ms(), text, None),
            "sender rejected the later text"
        );
    }

    #[test]
    fn queued_cancel_preempts_decode_of_the_final_chunk() {
        let (mut session, command, _network) = session_with_pending_offer();
        session.flow.advertised = true;
        let header = json!({"t":"clip.image","id":"old","flow":1,"bytes":9,"parts":1});
        session.wire(header.clone()).unwrap();
        command
            .try_send(Command::Wire(json!({"t":"clip.image.cancel","id":"old"})))
            .unwrap();
        // Deliberately not a PNG. A premature decode would surface an error,
        // and this test can never publish to the system clipboard.
        session
            .wire(json!({"t":"clip.image.part","id":"old","i":0,"data":"AAAAAAAAAAAA"}))
            .unwrap();
        session.finish_image().unwrap();
        assert!(session.incoming.as_ref().is_some_and(Incoming::complete));
        assert!(!session.flow.pending());
        session
            .command(session.commands.try_recv().unwrap())
            .unwrap();
        assert!(session.incoming.is_none());
        assert!(!session.flow.pending());
        session.wire(header).unwrap();
        assert!(session.incoming.is_none());
        assert_eq!(session.local.sequence, Some(1));
        assert!(session.history.view().entries.is_empty());
    }

    #[test]
    fn queued_permission_change_discards_both_legacy_and_flow_images() {
        for flow in [true, false] {
            let (mut session, command, _network) = session_with_pending_offer();
            session.flow.advertised = flow;
            let mut settings = session.settings.clone();
            settings.pictures = false;
            command.try_send(Command::Settings(settings)).unwrap();
            if flow {
                session
                    .wire(json!({"t":"clip.image","id":"queued","flow":1,"bytes":9,"parts":1}))
                    .unwrap();
                session
                    .wire(json!({"t":"clip.image.part","id":"queued","i":0,"data":"AAAAAAAAAAAA"}))
                    .unwrap();
            } else {
                session
                    .wire(json!({"t":"clip.image","id":"queued","png":"AAAAAAAAAAAA"}))
                    .unwrap();
            }
            session.finish_image().unwrap();
            assert!(session.incoming.as_ref().is_some_and(Incoming::complete));
            session
                .command(session.commands.try_recv().unwrap())
                .unwrap();
            session.finish_image().unwrap();
            assert!(session.incoming.is_none());
            assert_eq!(session.flow.reply.is_some(), flow);
            if let Some(reply) = session.flow.reply {
                assert_eq!(reply["stopped"], true);
            }
            assert_eq!(session.local.sequence, Some(1));
            assert!(session.history.view().entries.is_empty());
        }
    }

    #[test]
    fn control_frames_survive_a_full_wire_and_leave_before_the_command_backlog_drains() {
        let (mut session, command, network) = session_with_pending_offer();
        session.flow.advertised = true;
        session
            .wire(json!({"t":"clip.image","id":"active","flow":1,"bytes":65537,"parts":3}))
            .unwrap();
        command.try_send(Command::Switch).unwrap();
        for _ in 0..4 {
            session.tx.try_send(json!({"t":"file.chunk"})).unwrap();
        }
        for i in 0..2 {
            session
                .wire(json!({"t":"clip.image.part","id":"active","i":i,
                "data":base64_simd::STANDARD.encode_to_string(wire::test_prefix(32768))}))
                .unwrap();
            session.pump();
            assert!(session.flow.pending());
        }
        network.drain().for_each(drop);
        session.pump();
        let ack = network.try_recv().unwrap();
        assert_eq!(ack["id"], "active");
        assert_eq!(ack["count"], 2);
        assert_eq!(ack["stopped"], false);
        assert!(network.is_empty() && session.request_due);
        session.observe(Some(2));
        session.pump();
        assert_eq!(network.try_recv().unwrap()["stopped"], true);
        assert!(!session.commands.is_empty());
        assert!(network.is_empty());
    }

    #[test]
    fn race_failed_last_part_cannot_resurrect_a_bad_image_or_advance_the_clock() {
        let (mut receiver, _cmd, _wire) = session_with_pending_offer();
        receiver.flow.advertised = true;
        let header = json!({"t":"clip.image","id":"failed","ts":5000,"o":"other",
            "flow":1,"bytes":9,"parts":1});
        receiver.wire(header.clone()).unwrap();
        receiver
            .wire(json!({"t":"clip.image.part","id":"failed",
            "i":0,"data":"AAAAAAAAAAAA"}))
            .unwrap();
        assert!(receiver.finish_image().is_err());
        assert_eq!(receiver.flow.reply.as_ref().unwrap()["stopped"], true);
        receiver.wire(header).unwrap();
        assert!(receiver.incoming.is_none());
        let text = Origin::parse(&json!({"t":"clip","ts":4000,"o":"other"})).unwrap();
        assert!(receiver.candidate(&text).is_some());
    }

    #[test]
    fn race_late_header_cannot_replace_a_pending_ack() {
        let (mut receiver, _cmd, _wire) = session_with_pending_offer();
        receiver.flow.advertised = true;
        let header = |id, ts| {
            json!({"t":"clip.image","id":id,"ts":ts,"o":"other",
            "flow":1,"bytes":131072,"parts":4})
        };
        receiver.wire(header("active", 200)).unwrap();
        receiver
            .wire(json!({"t":"clip.image.part","id":"active","i":0,
            "data":base64_simd::STANDARD.encode_to_string(wire::test_prefix(32768))}))
            .unwrap();
        receiver.wire(header("stale", 100)).unwrap();
        let reply = receiver.flow.reply.unwrap();
        assert_eq!(reply["id"], "active");
        assert_eq!(reply["count"], 1);
    }

    #[test]
    fn race_presentation_anchor_cannot_hide_a_newer_local_copy() {
        let (mut receiver, _cmd, _wire) = session_with_pending_offer();
        receiver
            .wire(json!({"t":"clip.image","id":"old","bytes":300_000,"parts":2}))
            .unwrap();
        receiver.presentation(true, Some(2));
        assert!(receiver.incoming.is_none());
        assert!(receiver.local.offered && receiver.local.trigger.is_none());
        receiver.presentation(false, Some(2));
        receiver.observe(Some(3));
    }

    #[test]
    fn cancelled_copy_drops_partial_bytes_and_retries_control_under_load() {
        let (mut sender, _a, wire) = session_with_pending_offer();
        let (mut receiver, _b, replies) = session_with_pending_offer();
        sender.request_due = false;
        receiver.request_due = false;
        receiver.outgoing = None;
        receiver.policy_due = true;
        receiver.pump();
        sender.wire(replies.try_recv().unwrap()).unwrap();
        sender.outgoing.as_mut().unwrap().offer = Outgoing::image(
            (std::sync::Arc::new(wire::test_prefix(160 * 1024)), 10, 10),
            Stamp {
                ts: 1,
                o: "other".into(),
            },
            sender.flow.peer_flow,
        );
        sender.pump();
        let header = wire.try_recv().unwrap();
        assert_eq!(header["flow"], 1);
        receiver.wire(header).unwrap();
        sender.pump();
        receiver.wire(wire.try_recv().unwrap()).unwrap();
        assert_eq!(receiver.incoming.as_ref().unwrap().png.len(), 32 * 1024);
        receiver
            .wire(json!({"t":"clip.image.cancel","id":"another"}))
            .unwrap();
        assert!(receiver.incoming.is_some());
        for _ in 0..4 {
            sender.tx.try_send(json!({"t":"file.chunk"})).unwrap();
        }
        sender.observe(Some(2));
        sender.pump();
        assert!(sender.outgoing.is_none() && sender.flow.pending());
        wire.drain().for_each(drop);
        sender.pump();
        let cancel = wire.try_recv().unwrap();
        assert_eq!(cancel["t"], "clip.image.cancel");
        receiver.wire(cancel).unwrap();
        assert!(receiver.incoming.is_none() && !receiver.flow.pending());
        assert_eq!(receiver.local.sequence, Some(1));
        assert!(receiver.history.view().entries.is_empty());
    }

    #[test]
    fn local_copy_stops_remote_image_without_acking_more_chunks() {
        let (mut session, _cmd, wire) = session_with_pending_offer();
        session.flow.advertised = true;
        session
            .wire(json!({"t":"clip.image","flow":1,"id":"current","bytes":32769,"parts":2}))
            .unwrap();
        assert!(session.incoming.is_some());
        session.observe(Some(2));
        session.pump();
        let ack = wire.try_recv().unwrap();
        assert_eq!(ack["stopped"], true);
        assert_eq!(ack["id"], "current");
        session
            .wire(json!({"t":"clip.image","flow":1,"id":"current","bytes":32769,"parts":2}))
            .unwrap();
        assert!(session.incoming.is_none());
        session
            .wire(json!({"t":"clip.image.part","id":"current","i":0,"data":"ignored"}))
            .unwrap();
        assert!(session.incoming.is_none());
        assert_eq!(session.local.sequence, Some(2));
    }

    #[test]
    fn presentation_hides_intermediate_copies_and_does_not_replay_after_resume() {
        let (mut session, _cmd, wire) = session_with_pending_offer();
        session.history.peer_history_only = true;
        session.request_due = false;
        session.presentation(true, Some(1));
        session.observe(Some(2));
        session.switch();
        assert!(session.local.trigger.is_none() && session.outgoing.is_none());
        session.send_to_history("explicit".into()).unwrap();
        assert_eq!(wire.try_recv().unwrap()["t"], "clip.queue");
        session.presentation(false, Some(2));
        session.wire(json!({"t":"clip.request"})).unwrap();
        session.switch();
        assert!(session.local.trigger.is_none() && session.local.offered);
        session.observe(Some(3));
        assert!(session.local.instant_copy && session.local.trigger.is_some());
    }

    #[test]
    fn direct_history_send_requires_consent_and_a_live_item() {
        let (mut session, _cmd, network) = session_with_pending_offer();
        session
            .history
            .add(Record::text("favorite", false, 1), &session.settings.recent);
        let id = session.history.view().entries[0].id;
        session.edit_recent(Action::Pin(id, true)).unwrap();
        let send = Action::SendSelection(vec![id]);
        let mut policy = json!({"t":"clip.policy","queue":true,"accept":true});
        session.wire(policy.clone()).unwrap();
        assert!(session.edit_recent(send.clone()).is_err());
        policy["queueHistoryOnly"] = true.into();
        session.wire(policy.clone()).unwrap();
        session.edit_recent(send.clone()).unwrap();
        let delivered = network.try_recv().unwrap();
        assert_eq!(delivered["t"], "clip.queue");
        assert_eq!(delivered["items"][0]["text"], "favorite");
        policy["queue"] = false.into();
        session.wire(policy.clone()).unwrap();
        assert!(session.edit_recent(send.clone()).is_err());
        policy["queue"] = true.into();
        session.wire(policy).unwrap();
        session.edit_recent(Action::Pin(id, false)).unwrap();
        session.edit_recent(Action::Clear).unwrap();
        assert!(session.edit_recent(send).is_err());
        assert!(network.is_empty());
        assert_eq!(session.local.sequence, Some(1));
    }

    #[test]
    fn selection_is_sent_in_click_order_only_to_a_history_only_recipient() {
        let (mut session, _cmd, network) = session_with_pending_offer();
        session
            .history
            .add(Record::text("first", false, 1), &session.settings.recent);
        session
            .history
            .add(Record::text("second", false, 2), &session.settings.recent);
        let entries = session.history.view().entries;
        let ids = vec![entries[1].id, entries[0].id];
        assert!(
            session
                .edit_recent(Action::SendSelection(ids.clone()))
                .is_err()
        );
        session.history.peer_history_only = true;
        session
            .edit_recent(Action::SendSelection(ids.clone()))
            .unwrap();
        let message = network.try_recv().unwrap();
        assert_eq!(message["t"], "clip.queue");
        assert_eq!(
            message["items"][0]["text"],
            ["first", "second"].join(crate::recent::SEPARATOR)
        );
        session.history.remove(ids[0]).unwrap();
        assert!(session.edit_recent(Action::SendSelection(ids)).is_err());
        assert!(network.is_empty());
        assert_eq!(session.local.sequence, Some(1));
    }

    #[test]
    fn file_policy_refreshes_both_directions_without_granting_access() {
        let (mut session, _cmd, network) = session_with_pending_offer();
        session.request_due = false;
        session.outgoing = None;
        let mut cfg = session.settings.clone();
        cfg.files = true;
        session.configure(cfg.clone());
        session.pump();
        let policy = network.try_recv().unwrap();
        assert_eq!(policy["sendFiles"], true);
        assert_eq!(policy["files"], false);
        session.wire(policy.clone()).unwrap();
        assert_eq!(session.peer_sends_files, Some(true));
        assert!(!session.settings.receive_files);
        session.history.dirty = false;
        cfg.files = false;
        session.configure(cfg);
        session.pump();
        session.wire(network.try_recv().unwrap()).unwrap();
        assert!(session.history.dirty);
        assert_eq!(session.peer_sends_files, Some(false));
        session.history.dirty = false;
        session.wire(json!({"t":"clip.policy","accept":true,"images":true,"sendFiles":false,"files":true})).unwrap();
        assert!(session.history.dirty && session.peer_files);
        session
            .wire(json!({"t":"clip.policy","accept":true,"files":true}))
            .unwrap();
        assert_eq!(session.peer_sends_files, None);
    }

    #[test]
    fn offline_text_requires_consent_and_never_replaces_a_live_copy() {
        let (mut session, _cmd, network) = session_with_pending_offer();
        let message =
            json!({"t":"clip.queue","items":[{"text":"one","at":3},{"text":"two","at":4}]});
        session.wire(message.clone()).unwrap();
        assert!(session.history.view().entries.is_empty());
        let mut cfg = session.settings.clone();
        cfg.recent.receive_queue = true;
        session.configure(cfg.clone());
        session.wire(message.clone()).unwrap();
        assert!(session.history.view().entries.is_empty());
        session.pump();
        let policy = network.try_recv().unwrap();
        assert_eq!(policy["queue"], true);
        assert_eq!(policy["queueHistoryOnly"], true);
        assert_eq!(network.try_recv().unwrap()["t"], "clip.request");
        assert_eq!(network.try_recv().unwrap()["text"], "old");
        session.wire(message.clone()).unwrap();
        let view = session.history.view();
        assert_eq!(view.entries.len(), 3);
        assert!(view.entries[0].temporary && view.entries[0].matches("two"));
        assert!(session.history.pin(view.entries[0].id, true, 20).is_err());
        assert_eq!(session.local.sequence, Some(1));
        assert!(network.is_empty());
        session
            .wire(json!({"t":"clip.policy","queue":true,"accept":true}))
            .unwrap();
        assert!(session.send_to_history("test".into()).is_err());
        session.wire(policy).unwrap();
        session.send_to_history("test".into()).unwrap();
        let sent = network.try_recv().unwrap();
        assert_eq!(sent["t"], "clip.queue");
        assert_eq!(sent["items"][0]["text"], "test");
        cfg.recent.paused = true;
        session.configure(cfg.clone());
        session
            .wire(json!({"t":"clip.queue","items":[{"text":"new"}]}))
            .unwrap();
        assert_eq!(session.history.view().entries.len(), 3);
        cfg.recent.receive_queue = false;
        session.configure(cfg);
        assert_eq!(session.history.view().entries.len(), 1);
    }

    #[test]
    fn drop_copy_validates_before_publication_and_never_reoffers_or_records_it() {
        let (mut session, _cmd, network) = session_with_pending_offer();
        for text in [String::new(), "no\0nul".into(), "a".repeat(MAX_TEXT + 1)] {
            assert!(session.command(Command::CopyLocalText(text)).is_err());
        }
        assert!(session.outgoing.is_some() && !session.changed_due);
        assert_eq!(session.local.sequence, Some(1));

        // Simulate the receipt of a successful private OS write.
        let signature = Item::Text("drop-local-only".into()).fingerprint();
        session.local_publication(signature, Some(2));
        session.observe(Some(2));
        session.wire(json!({"t":"clip.request"})).unwrap();
        session.switch();
        session.pump();
        assert!(session.changed_due && session.local.offered);
        assert!(session.outgoing.is_none() && session.local.trigger.is_none());
        assert!(private_echo(signature, session.local.changed));
        assert!(network.is_empty() && session.history.view().entries.is_empty());
    }

    #[test]
    fn private_recopy_replaces_pending_offer_and_cannot_be_pulled() {
        let (mut session, _command, network) = session_with_pending_offer();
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
        let (events, status) = flume::bounded(1);
        session.events = events;
        session
            .command(Command::SetFiles(
                vec!["unused".into()],
                1,
                std::sync::Arc::downgrade(&live),
            ))
            .unwrap();
        assert_eq!(session.local.sequence, Some(2));
        assert!(session.files.is_none());
        assert!(
            matches!(status.try_recv(), Ok(Event::FileStatus(message)) if message == SUPERSEDED)
        );
    }
}
