//! One authenticated v1 peer. File picker and external window drops both use
//! `Send`; an explicit file copy needs a matching paste before streaming.
pub mod folders;
mod paste;
mod paths;
mod receive;
mod resume;
mod send;
pub use send::SavedFile;
#[cfg(test)]
mod tests;

use anyhow::{Result, bail};
use flume::{Receiver, Sender, TrySendError};
pub use resume::{ResumeEpoch, ResumeStore};
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::VecDeque,
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub receive: bool,
    pub send: bool,
    pub copy: bool,
    pub paste: bool,
    pub auto_copy: bool,
    /// Automatically accept a clipboard file offer from the peer and put the
    /// received files on this computer's clipboard.
    pub auto_paste: bool,
    pub directory: PathBuf,
}

impl Settings {
    fn effective(mut self) -> Self {
        self.copy &= self.send;
        self.paste &= self.receive;
        self.auto_copy &= self.copy;
        self.auto_paste &= self.paste;
        self
    }
}

#[derive(Debug)]
pub enum Command {
    Settings(Settings),
    Wire(Value),
    Send(Vec<PathBuf>),
    Forward(SavedFile),
    /// An explicit local copy (shortcut or UI) of selected files.
    Copy(Vec<PathBuf>),
    /// Files copied with the system clipboard (Ctrl+C in Explorer).
    AutoCopy(Vec<PathBuf>),
    /// The local clipboard changed; an older incoming clipboard transfer no
    /// longer applies.
    ClipboardChanged(Option<u64>),
    /// Sequence sampled locally on arrival, never taken from the peer.
    AutoOffer(Value, u64),
    Paste(String),
    /// One local, existing folder scoped to this exact clipboard grant.
    PasteTo(String, PathBuf),
    /// One receipt for the whole local grant, independent of UI refreshes.
    PasteIntoApp(String, PathBuf, Sender<Vec<PathBuf>>),
    /// Pause/resume ordinary sends on this connection, including queued sends.
    Pause(bool),
    Cancel,
    /// Sent in FIFO order after the worker has applied a revocation.
    Rearm(ResumeEpoch),
}

#[derive(Debug)]
pub enum Event {
    Status(String),
    /// File clipboard events have their own slot so bulk progress cannot erase them.
    PasteStatus(String),
    Paste(Option<(String, usize)>),
    SendState {
        active: bool,
        paused: bool,
    },
    /// Includes paste transfers, which cannot be paused with the send queue.
    TransferState {
        sending: bool,
        receiving: bool,
    },
    Progress {
        name: String,
        received: bool,
        bytes: u64,
        total: u64,
    },
    /// Confirmed by the receiver. The name is for display only.
    Completed {
        name: String,
        received: bool,
        bytes: u64,
    },
    /// A verified local receive path, never a path supplied by the peer.
    /// Optional batch is correlation metadata only, never a local path.
    Done(PathBuf, Option<String>, Option<SavedFile>),
    /// Verified paths of files received for the system clipboard.
    ClipboardFiles(Vec<PathBuf>, u64, std::sync::Weak<()>),
}

const MAX_FILES: usize = 10_000;
const MAX_SIZE: u64 = 16 * 1024_u64.pow(4);
const IDLE: Duration = Duration::from_secs(120);
const NOTICE: Duration = Duration::from_secs(10);
// Restoring a large prefix rehashes it on both machines before any new data.
const VERIFY_IDLE: Duration = Duration::from_secs(300);

// Called on core-generated or core-verified standard base64 chunks only.
fn decoded_len(data: &str) -> u64 {
    (data.trim_end_matches('=').len() * 3 / 4) as u64
}

fn identifier(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| {
        !s.is_empty()
            && s.len() <= 512
            && s.encode_utf16().count() <= 128
            && !s.chars().any(char::is_control)
    })
}

// A bounded, per-session replay window. Each entry is a validated batch
// identifier only. New copies and continuations get fresh wire IDs.
#[derive(Default)]
struct RecentBatches(VecDeque<String>);

impl RecentBatches {
    fn contains(&self, id: &str) -> bool {
        self.0.iter().any(|key| key == id)
    }

    fn remember(&mut self, id: &str) {
        if self.0.len() == 64 {
            self.0.pop_front();
        }
        self.0.push_back(id.to_owned());
    }
}

struct Output {
    events: Sender<Event>,
    pending_status: RefCell<Option<Event>>,
    pending_paste_status: RefCell<Option<Event>>,
    sent_state: (bool, bool),
    transferring: (bool, bool),
    paste: Option<Event>,
    clipboard: Option<Event>,
    completed: VecDeque<Event>,
    wire: VecDeque<Value>,
    stalled: Option<Instant>,
}

impl Output {
    fn new(events: Sender<Event>) -> Self {
        Self {
            events,
            pending_status: RefCell::new(None),
            pending_paste_status: RefCell::new(None),
            sent_state: (false, false),
            transferring: (false, false),
            paste: None,
            clipboard: None,
            completed: VecDeque::new(),
            wire: VecDeque::new(),
            stalled: None,
        }
    }

    fn status(&self, text: impl Into<String>) {
        // A burst of small files can fill the UI channel just before the
        // failure summary. Keep only the latest status, never block the link.
        *self.pending_status.borrow_mut() = match self.events.try_send(Event::Status(text.into())) {
            Err(TrySendError::Full(event)) => Some(event),
            _ => None,
        };
    }

    fn paste_status(&self, text: impl Into<String>) {
        *self.pending_paste_status.borrow_mut() =
            match self.events.try_send(Event::PasteStatus(text.into())) {
                Err(TrySendError::Full(event)) => Some(event),
                _ => None,
            };
    }

    fn progress(&self, name: &str, received: bool, bytes: u64, total: u64) {
        if self
            .events
            .try_send(Event::Progress {
                name: name.to_owned(),
                received,
                bytes,
                total,
            })
            .is_ok()
        {
            self.pending_status.take();
        }
    }

    fn complete(&mut self, name: String, received: bool, bytes: u64) {
        self.completed.push_back(Event::Completed {
            name,
            received,
            bytes,
        });
    }

    fn push(&mut self, message: Value) {
        self.wire.push_back(message);
    }

    // A paused retry may not have a live wire ID yet. Revoke just its
    // checkpoint; legacy peers ignore cancellation of an unknown ID.
    fn cancel_prefix(&mut self, first: &str, token: uuid::Uuid) {
        self.push(serde_json::json!({
            "t":"file.cancel", "id":token.to_string(), "cont":first, "checkpoint":true
        }));
    }

    fn flush_completed(&mut self) {
        // A busy UI may miss intermediate progress. Preserve the actual
        // saved paths without ever blocking the session router on itself.
        while let Some(event) = self.completed.pop_front() {
            if let Err(TrySendError::Full(event)) = self.events.try_send(event) {
                self.completed.push_front(event);
                break;
            }
        }
    }

    // At most one unsent data frame here. Keep servicing peer traffic and
    // cancellations even if the session writer or UI has stopped draining.
    fn flush(
        &mut self,
        outgoing: &Sender<Value>,
        state: (bool, bool),
        transfers: (bool, bool),
    ) -> Result<()> {
        // Buttons need the latest state even if the bounded event queue was
        // full at the transition. Coalesce changes instead of blocking here.
        let (active, paused) = state;
        if self.sent_state != state
            && self
                .events
                .try_send(Event::SendState { active, paused })
                .is_ok()
        {
            self.sent_state = state;
        }
        let (sending, receiving) = transfers;
        if self.transferring != transfers
            && self
                .events
                .try_send(Event::TransferState { sending, receiving })
                .is_ok()
        {
            self.transferring = transfers;
        }
        if let Some(event) = self.paste.take()
            && let Err(TrySendError::Full(event)) = self.events.try_send(event)
        {
            self.paste = Some(event);
        }
        // Coalesce only paste notifications. A delayed "receiving" must
        // arrive before its write request, never after publication.
        if let Some(event) = self.pending_paste_status.take()
            && let Err(TrySendError::Full(event)) = self.events.try_send(event)
        {
            *self.pending_paste_status.get_mut() = Some(event);
        }
        if self.pending_paste_status.get_mut().is_none()
            && let Some(event) = self.clipboard.take()
            && let Err(TrySendError::Full(event)) = self.events.try_send(event)
        {
            self.clipboard = Some(event);
        }
        self.flush_completed();
        if let Some(event) = self.pending_status.take()
            && let Err(TrySendError::Full(event)) = self.events.try_send(event)
        {
            *self.pending_status.get_mut() = Some(event);
        }
        if self.wire.len() > 3 * MAX_FILES {
            bail!("文件传输响应队列已满");
        }
        while !self.wire.is_empty() && outgoing.len() < 12 {
            let message = self.wire.pop_front().unwrap();
            match outgoing.try_send(message) {
                Ok(()) => self.stalled = None,
                Err(TrySendError::Full(m)) => {
                    self.wire.push_front(m);
                    break;
                }
                Err(TrySendError::Disconnected(m)) => {
                    // Keep proof that this frame never entered the session.
                    self.wire.push_front(m);
                    bail!("文件传输连接已断开")
                }
            }
        }
        if self.wire.is_empty() {
            self.stalled = None;
        } else if self.stalled.get_or_insert_with(Instant::now).elapsed() > IDLE {
            bail!("文件传输通道超时");
        }
        Ok(())
    }
}

enum Input {
    Prepared(Result<paste::Prepared, flume::RecvError>),
    Restored(Result<receive::Restored, flume::RecvError>),
    Command(Result<Command, flume::RecvError>),
    Source(Result<send::Update, flume::RecvError>),
    Queued(Result<send::Prepared, flume::RecvError>),
    Auto(Result<Vec<PathBuf>, flume::RecvError>),
}

// A newer local copy, a peer withdrawal or a new offer ends an in-flight
// clipboard file receive and removes its private staging directory.
fn stop_auto(
    clipboard: &mut paste::Clipboard,
    receiving: &mut receive::Queue,
    output: &mut Output,
) {
    // After handoff the same grant keeps the published files alive.
    // A later local copy must not turn a successful receipt into a failure.
    let pending = clipboard.auto_receiver().is_some() || output.clipboard.is_some();
    if let Some(state) = clipboard.take_auto() {
        if pending {
            output.paste_status("剪贴板文件接收中断，请重新复制");
        }
        receiving.revoke_paste(Some(&state.id), output);
        clipboard.drop_grant(&state.id, output);
        output.clipboard = None;
    }
}

fn revokes_retry(command: &Command) -> bool {
    match command {
        Command::Cancel | Command::Settings(_) => true,
        Command::Wire(m) => {
            matches!(m["t"].as_str(), Some("file.cancel" | "file.refuse"))
                || matches!(m["t"].as_str(), Some("file.done" | "files.done")) && m["ok"] == false
        }
        _ => false,
    }
}

// A link can close between selecting a command and applying it. Only
// reconcile already-confirmed work or make the snapshot more restrictive.
// Never process an offer, local selection, file.end, accept or unpause here.
fn settle_disconnect(
    commands: impl Iterator<Item = Command>,
    sending: &mut send::Queue,
    output: &mut Output,
) -> bool {
    for cmd in commands {
        if revokes_retry(&cmd) {
            // Clipboard batches never resume. Their replies cannot revoke
            // the ordinary file held behind that grant. Keep the paste
            // identity until teardown so a following batch reply also matches.
            if let Command::Wire(m) = &cmd
                && sending.paste_reply(m)
            {
                continue;
            }
            return false;
        }
        match cmd {
            Command::Pause(true) => sending.suspend_recovery(),
            Command::Wire(m)
                if m["ok"] == true
                    && matches!(m["t"].as_str(), Some("file.done" | "files.done")) =>
            {
                sending.answer(&m, output);
            }
            _ => {}
        }
    }
    output.flush_completed();
    true
}

/// Blocking session worker. Dropping the last command sender invalidates
/// queued commands too. The source reader owns no session handles; dropping
/// its bounded receiver cancels it even when blocked on a full queue.
pub fn run(
    settings: Settings,
    commands: Receiver<Command>,
    events: Sender<Event>,
    outgoing: Sender<Value>,
) -> Result<()> {
    run_with_resume(
        settings,
        commands,
        events,
        outgoing,
        ResumeStore::default(),
        String::new(),
    )
}

/// `peer_id` must come from the authenticated session identity, never from
/// the peer's display name or a file message. An empty ID disables retries.
pub fn run_with_resume(
    settings: Settings,
    commands: Receiver<Command>,
    events: Sender<Event>,
    outgoing: Sender<Value>,
    resume: ResumeStore,
    peer_id: String,
) -> Result<()> {
    let mut settings = settings.effective();
    let mut output = Output::new(events);
    let mut sending = send::Queue::default();
    let mut receiving = receive::Queue::default();
    let (mut generation, retry, partial) = resume.take(&peer_id);
    let mut journal = resume::Journal::new(&resume);
    let mut warned = false;
    if settings.send
        && let Some(retry) = retry
    {
        sending.retry(retry, &output);
    }
    if settings.receive {
        receiving.parked = partial;
    }
    let mut clipboard = paste::Clipboard::default();
    let mut tick = Instant::now();
    let mut result = Ok(());
    let mut selected = None;
    while !commands.is_disconnected() && !outgoing.is_disconnected() {
        if tick.elapsed() >= Duration::from_secs(1) {
            sending.expire(&mut output);
            receiving.expire(&mut output);
            clipboard.expire(&mut output);
            tick = Instant::now();
        }
        sending.schedule_paste(&mut output);
        let state = sending.state();
        let transfers = (sending.active(), receiving.active());
        if journal
            .update(&generation, &peer_id, &sending, &receiving)
            .is_err()
            && !warned
        {
            warned = true;
            output.status("无法保存异常退出断点，当前传输继续");
        }
        if let Err(error) = output.flush(&outgoing, state, transfers) {
            if output.stalled.is_some_and(|at| at.elapsed() >= IDLE) {
                sending.suspend_recovery();
            }
            result = Err(error);
            break;
        }
        let preparing = sending.preparing();
        let mut select = flume::Selector::new().recv(&commands, Input::Command);
        if let Some(rx) = &preparing {
            select = select.recv(rx, Input::Queued);
        }
        if let Some(restoring) = receiving.restoring() {
            select = select.recv(restoring, Input::Restored);
        }
        if let Some(preparing) = &clipboard.preparing {
            select = select.recv(preparing, Input::Prepared);
        }
        if let Some(auto) = clipboard.auto_receiver() {
            select = select.recv(auto, Input::Auto);
        }
        let wait = if output.wire.is_empty() {
            if output.completed.len() < MAX_FILES
                && let Some(source) = sending.source(&mut output)
            {
                select = select.recv(source, Input::Source);
            }
            if output.completed.is_empty()
                && output.pending_status.get_mut().is_none()
                && output.pending_paste_status.get_mut().is_none()
                && output.paste.is_none()
                && output.clipboard.is_none()
                && output.sent_state == state
                && output.transferring == transfers
            {
                Duration::from_secs(1)
            } else {
                Duration::from_millis(20)
            }
        } else {
            Duration::from_millis(2)
        };
        let Ok(input) = select.wait_timeout(wait) else {
            continue;
        };
        if commands.is_disconnected() || outgoing.is_disconnected() {
            match input {
                Input::Command(Ok(cmd)) => selected = Some(cmd),
                Input::Queued(result) => sending.prepared(result, &output),
                Input::Restored(Ok(result)) => receiving.park_restored(result),
                _ => {}
            }
            break;
        }
        let command = match input {
            Input::Restored(result) => {
                receiving.restored(result, &mut output);
                continue;
            }
            Input::Prepared(result) => {
                clipboard.prepared(result, &mut output);
                continue;
            }
            Input::Auto(result) => {
                clipboard.auto_done(result, &mut output);
                continue;
            }
            Input::Queued(result) => {
                sending.prepared(result, &output);
                continue;
            }
            Input::Source(update) => {
                sending.update(update, &mut output);
                continue;
            }
            Input::Command(Err(_)) => break,
            Input::Command(Ok(command)) => command,
        };
        match command {
            Command::Rearm(epoch) => generation = epoch,
            Command::Settings(next) => {
                let next = next.effective();
                if !next.send {
                    sending.cancel(&mut output);
                } else if !next.copy {
                    sending.revoke_paste(&mut output);
                }
                let changed = next.directory != settings.directory;
                if !next.auto_copy {
                    clipboard.withdraw_copy(&mut sending, &mut output);
                }
                clipboard.restrict(&next, changed, &mut output);
                if !next.receive || changed {
                    receiving.cancel(&mut output);
                } else if !next.paste {
                    receiving.revoke_paste(None, &mut output);
                }
                if !next.auto_paste || changed {
                    stop_auto(&mut clipboard, &mut receiving, &mut output);
                }
                settings = next;
            }
            Command::Pause(on) => sending.pause(on, &mut output),
            Command::Cancel => {
                stop_auto(&mut clipboard, &mut receiving, &mut output);
                clipboard.cancel(&mut output);
                sending.cancel(&mut output);
                receiving.cancel(&mut output);
                output.status("已取消文件传输");
            }
            Command::Send(paths) if settings.send => sending.enqueue(paths, &output),
            Command::Forward(receipt) if settings.send => sending.forward(receipt, &output),
            Command::Send(_) | Command::Forward(_) => output.status("文件发送已关闭"),
            Command::Copy(paths) if settings.copy => clipboard.copy(paths, false, &mut output),
            Command::AutoCopy(paths) if settings.auto_copy => {
                clipboard.copy(paths, true, &mut output)
            }
            Command::AutoCopy(_) => {}
            Command::ClipboardChanged(sequence) => {
                clipboard.withdraw_copy(&mut sending, &mut output);
                if clipboard.superseded(sequence) {
                    stop_auto(&mut clipboard, &mut receiving, &mut output);
                }
            }
            Command::AutoOffer(m, sequence) if settings.auto_paste => {
                // A redelivered one-shot offer cannot revoke a newer copy
                // or reopen an earlier grant after a local clipboard change.
                if identifier(&m["id"]).is_some_and(|id| clipboard.seen_auto(id)) {
                    continue;
                }
                let Some(manifest) = paste::Manifest::automatic(&m) else {
                    output.paste_status("对方的剪贴板文件清单无效，请重新复制");
                    continue;
                };
                stop_auto(&mut clipboard, &mut receiving, &mut output);
                clipboard.auto_offer(manifest, sequence, &settings, &mut output);
            }
            Command::AutoOffer(..) => {}
            Command::Paste(token) if settings.paste && settings.directory.is_absolute() => {
                clipboard.paste(token, None, None, &mut output)
            }
            Command::PasteTo(token, dir) if settings.paste => {
                clipboard.paste(token, Some(dir), None, &mut output)
            }
            Command::PasteIntoApp(token, dir, receipt) if settings.paste => {
                clipboard.paste(token, Some(dir), Some(receipt), &mut output)
            }
            Command::Copy(_)
            | Command::Paste(_)
            | Command::PasteTo(..)
            | Command::PasteIntoApp(..) => {
                output.paste_status("请先开启对应的文件与剪贴板权限并选择接收目录")
            }
            Command::Wire(m) => match m["t"].as_str() {
                Some("fclip.offer" | "fclip.paste" | "fclip.gone") => {
                    if m["auto"] == true && m["t"] == "fclip.offer" {
                        continue;
                    }
                    // Consume a peer withdrawal before stop_auto so a grant
                    // still waiting for the first offer gets no cancellation echo.
                    clipboard.wire(&m, &settings, &mut sending, &mut output);
                    if m["t"] == "fclip.gone" && clipboard.auto_id() == m["id"].as_str() {
                        stop_auto(&mut clipboard, &mut receiving, &mut output);
                    }
                    if m["t"] == "fclip.gone"
                        && let Some(id) = identifier(&m["id"])
                    {
                        receiving.revoke_paste(Some(id), &mut output);
                    }
                }
                Some("file.offer") => {
                    if !sending.owns(&m) {
                        receiving.offer(&m, &settings, &mut clipboard, &mut output);
                    }
                }
                Some("file.hold") => receiving.hold(&m, &output),
                Some("file.chunk" | "file.end") => receiving.data(m, &mut output),
                Some("file.cancel") if m["checkpoint"] == true => {
                    sending.cancel_prefix(&m, &mut output);
                    receiving.cancel_prefix(&m);
                }
                Some("file.cancel") if !sending.owns(&m) => receiving.abort(&m, &mut output),
                Some(
                    "file.accept" | "file.refuse" | "file.cancel" | "file.done" | "files.done",
                ) => {
                    sending.answer(&m, &mut output);
                }
                _ => {}
            },
        }
    }
    journal.retire();
    // A queued cancellation or permission change wins a race with teardown.
    // Never start queued work (or publish a queued file.end) after disconnect.
    if !peer_id.is_empty()
        && settle_disconnect(
            selected.into_iter().chain(commands.drain()),
            &mut sending,
            &mut output,
        )
    {
        resume.save(
            generation,
            peer_id,
            sending.checkpoint(&output),
            receiving.checkpoint(),
        );
    }
    result
}
