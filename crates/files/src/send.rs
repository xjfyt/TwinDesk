use crate::{IDLE, MAX_FILES, MAX_SIZE, Output, paths, resume::MAX_LIVE_PREFIX};
use flume::{Receiver, Sender};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    fs, io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use twindesk_core::transfer::{self, Frame};
use uuid::Uuid;

const ANSWER: Duration = Duration::from_secs(15);
const MAX_BATCHES: usize = 64;
const MAX_RETRIES: usize = 8;
const PRIORITY_FILES: usize = 16;
const PRIORITY_BYTES: u64 = 8 * 1024 * 1024;
pub(super) type Prepared = Result<Plan, &'static str>;

/// Only the local completion path creates this capability. No deserialization
/// and no reconstruction from the file history, clipboard or a remote path.
#[derive(Clone)]
pub struct SavedFile(Arc<Source>);

impl std::fmt::Debug for SavedFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SavedFile")
    }
}

impl SavedFile {
    pub(super) fn capture(path: &std::path::Path, file: &fs::File) -> Option<Self> {
        let meta = file.metadata().ok()?;
        let rel = paths::portable(path, &mut HashMap::new())?;
        paths::relative(&rel)?;
        Some(Self(Arc::new(Source {
            // A fresh transfer ID is only needed on explicit submission.
            resume_id: Uuid::nil(),
            path: path.to_owned(),
            rel,
            size: meta.len(),
            modified: Some(meta.modified().ok()?),
            #[cfg(unix)]
            identity: Source::identity(&meta),
            #[cfg(windows)]
            identity: Some(Source::identity(file).ok()?),
            #[cfg(windows)]
            created: std::os::windows::fs::MetadataExt::creation_time(&meta),
        })))
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0.path
    }
    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    pub fn unchanged(&self) -> bool {
        paths::open_source(self.path(), self.0.size)
            .and_then(|f| self.0.check_version(&f))
            .is_ok()
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Source {
    resume_id: Uuid,
    path: PathBuf,
    rel: String,
    size: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(windows)]
    created: u64,
    #[cfg(windows)]
    #[serde(default)]
    identity: Option<(u32, u64)>,
}

impl Source {
    fn valid_checkpoint(&self) -> bool {
        self.path.is_absolute()
            && paths::relative(&self.rel).is_some()
            && self.size <= MAX_SIZE
            && self.modified.is_some()
    }

    #[cfg(unix)]
    fn identity(meta: &fs::Metadata) -> (u64, u64, i64, i64) {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
    }

    // File creation and write timestamps can coincide on a rapid replacement.
    // Bind the offer to the volume and file index, just like a receive checkpoint.
    #[cfg(windows)]
    fn identity(file: &fs::File) -> io::Result<(u32, u64)> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file owns a live handle and info is a writable output record.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
        if index == 0 {
            return Err(io::Error::other("无法确认源文件身份"));
        }
        Ok((info.dwVolumeSerialNumber, index))
    }

    #[cfg(windows)]
    fn inspect(path: &std::path::Path, original: &fs::Metadata) -> io::Result<(u32, u64)> {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        };
        // Metadata only. Never read user content before file.accept.
        let handle = fs::File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = handle.metadata()?;
        if paths::linked(&meta)
            || !meta.is_file()
            || meta.len() != original.len()
            || meta.creation_time() != original.creation_time()
            || meta.last_write_time() != original.last_write_time()
        {
            return Err(io::Error::other("源文件已更改"));
        }
        Self::identity(&handle)
    }

    fn check_version(&self, file: &fs::File) -> io::Result<()> {
        let meta = file.metadata()?;
        #[cfg(unix)]
        let changed = Self::identity(&meta) != self.identity;
        #[cfg(windows)]
        let changed = std::os::windows::fs::MetadataExt::creation_time(&meta) != self.created
            || Some(Self::identity(file)?) != self.identity;
        #[cfg(not(any(unix, windows)))]
        let changed = false;
        if changed || meta.len() != self.size || meta.modified().ok() != self.modified {
            return Err(io::Error::other("源文件已更改"));
        }
        Ok(())
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Plan {
    files: Vec<Source>,
    bytes: u64,
    entries: usize,
}

impl Plan {
    fn walk(
        &mut self,
        entries: Vec<PathBuf>,
        parent: &str,
        updates: &Sender<impl Send>,
    ) -> Result<(), &'static str> {
        let mut used = HashMap::new();
        for path in entries {
            if updates.is_disconnected() {
                return Err("已取消文件发送");
            }
            if !path.is_absolute() {
                return Err("需要本机绝对路径");
            }
            let meta = path.symlink_metadata().map_err(|_| "无法读取所选文件")?;
            if paths::linked(&meta) || !(meta.is_dir() || meta.is_file()) {
                continue;
            }
            let name = paths::portable(&path, &mut used).ok_or("文件名无效")?;
            let rel = if parent.is_empty() {
                name
            } else {
                format!("{parent}/{name}")
            };
            paths::relative(&rel).ok_or("文件路径过长或目录层级过深")?;
            let canonical = path.canonicalize().map_err(|_| "无法访问所选文件")?;
            // Children were enumerated under a canonical parent. Reject
            // redirects introduced between enumeration and the walk.
            if !parent.is_empty() && canonical.parent() != path.parent() {
                return Err("所选目录已更改");
            }
            let path = canonical;
            if meta.is_dir() {
                let mut children = Vec::new();
                for entry in fs::read_dir(path).map_err(|_| "无法打开所选目录")? {
                    if updates.is_disconnected() {
                        return Err("已取消文件发送");
                    }
                    let child = entry.map_err(|_| "无法读取目录内容")?;
                    if child.file_name() == ".DS_Store" {
                        continue;
                    }
                    self.entries += 1;
                    if self.entries > 2 * MAX_FILES {
                        return Err("选择的文件和目录过多");
                    }
                    children.push(child.path());
                }
                children.sort_unstable();
                self.walk(children, &rel, updates)?;
            } else {
                if self.files.len() == MAX_FILES {
                    return Err("每批最多发送 10000 个文件");
                }
                let size = meta.len();
                if size > MAX_SIZE {
                    return Err("单个文件不能超过 16 TiB");
                }
                self.bytes += size;
                self.files.push(Source {
                    resume_id: Uuid::new_v4(),
                    #[cfg(windows)]
                    identity: Some(
                        Source::inspect(&path, &meta)
                            .map_err(|_| "无法确认源文件身份，请重新选择文件")?,
                    ),
                    path,
                    rel,
                    size,
                    modified: meta.modified().ok(),
                    #[cfg(unix)]
                    identity: Source::identity(&meta),
                    #[cfg(windows)]
                    created: std::os::windows::fs::MetadataExt::creation_time(&meta),
                });
            }
        }
        Ok(())
    }

    pub fn build(paths: Vec<PathBuf>, updates: &Sender<impl Send>) -> Result<Self, &'static str> {
        if paths.len() > MAX_FILES {
            return Err("选择的文件过多");
        }
        let mut plan = Plan {
            entries: paths.len(),
            ..Plan::default()
        };
        plan.walk(paths, "", updates)?;
        if plan.files.is_empty() {
            return Err("没有可发送的普通文件，空目录和链接会被跳过");
        }
        Ok(plan)
    }

    pub fn manifest(
        &self,
        id: &str,
        auto: bool,
        updates: &Sender<impl Send>,
    ) -> Result<Value, &'static str> {
        use std::collections::{BTreeMap, BTreeSet};
        let mut roots = BTreeMap::new();
        let mut dirs = BTreeSet::new();
        let mut list = Vec::with_capacity(self.files.len());
        for file in &self.files {
            if updates.is_disconnected() {
                return Err("已取消文件发送");
            }
            let mut name = file.rel.as_str();
            while let Some((parent, _)) = name.rsplit_once('/') {
                dirs.insert(parent);
                name = parent;
            }
            let item = roots.entry(name).or_insert((name != file.rel, 0u64));
            item.1 += file.size;
            list.push(json!({"rel":file.rel,"size":file.size}));
        }
        let items: Vec<_> = roots
            .into_iter()
            .map(|(name, (dir, size))| json!({"name":name,"dir":dir,"size":size}))
            .collect();
        let mut manifest = json!({
            "t":"fclip.offer","id":id,"dirs":dirs,
            "bytes":self.bytes,"files":self.files.len()
        });
        // Move rather than serializing every item into another JSON tree.
        manifest["items"] = Value::Array(items);
        manifest["list"] = Value::Array(list);
        if auto {
            // Ask a peer that understands it to download and put the files
            // on its own clipboard, like a text or picture copy.
            manifest["auto"] = json!(true);
        }
        Ok(manifest)
    }
}

pub(super) struct Offer {
    id: String,
    // Keep the original enumeration for a v1 pause. Never re-walk a directory
    // on resume: it could now contain files the user didn't select.
    plan: Arc<Plan>,
    index: usize,
    count: usize,
    bytes: u64,
}

impl Offer {
    fn position(&self) -> usize {
        self.plan.files.len() - self.count + self.index
    }

    fn source(&self) -> &Source {
        &self.plan.files[self.position()]
    }
}

pub(super) enum Update {
    Offer(Offer),
    Data(Frame),
    Error(&'static str),
}

// One reader per batch, with at most two frames of read-ahead. It never
// reads file contents before accept and never writes directly to the session.
enum Work {
    Paths(Vec<PathBuf>),
    Planned(Arc<Plan>, Option<Instant>),
    Resume(Retry),
    Paste(String, Plan, Instant),
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Retry {
    plan: Arc<Plan>,
    start: usize,
    cont: String,
    paused: bool,
    // A lost acknowledgement is not permission to create a second copy.
    prefix_required: bool,
    // A stop may cross the timeout while the user is reviewing the queue.
    // The identifiers are scoped to this session and the pending retry only.
    #[serde(skip)]
    timed_out: Option<(String, String)>,
    // Only the head can have an in-flight offer. Other entries are frozen
    // selections, never clipboard grants or paths to re-enumerate later.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    queued: Vec<Arc<Plan>>,
    #[serde(skip)]
    pub(super) at: Option<Instant>,
}

impl Retry {
    fn new(plan: Arc<Plan>, cont: String) -> Self {
        Self {
            plan,
            cont,
            start: 0,
            paused: false,
            prefix_required: false,
            timed_out: None,
            queued: Vec::new(),
            at: None,
        }
    }

    fn stopped_after_timeout(&self, m: &Value) -> bool {
        self.timed_out
            .as_ref()
            .is_some_and(|(batch, id)| match m["t"].as_str() {
                Some("files.done") => m["batch"] == *batch && m["ok"] == false,
                Some("file.cancel") => {
                    m["id"] == *id && m.get("batch").is_none_or(|v| *v == *batch)
                }
                _ => false,
            })
    }

    pub(super) fn drop_last(&mut self) -> bool {
        self.queued.pop().is_some()
    }

    pub(super) fn after_restart(mut self) -> Option<Self> {
        let files = &self.plan.files;
        if self.start >= files.len()
            || files.len() > MAX_FILES
            || Uuid::try_parse(&self.cont).is_err()
            || !files.iter().all(Source::valid_checkpoint)
        {
            return None;
        }
        // Older Windows checkpoints lack file IDs. Do not guess from times.
        #[cfg(windows)]
        if files[self.start..].iter().any(|f| f.identity.is_none()) {
            return None;
        }
        let mut total = files.len();
        self.queued.truncate(MAX_RETRIES - 1);
        self.queued.retain(|plan| {
            if plan.files.is_empty()
                || plan.files.len() > MAX_FILES - total
                || !plan.files.iter().all(Source::valid_checkpoint)
            {
                return false;
            }
            #[cfg(windows)]
            if plan.files.iter().any(|f| f.identity.is_none()) {
                return false;
            }
            total += plan.files.len();
            true
        });
        // Resending after a restart requires an explicit local Continue.
        self.paused = true;
        Some(self)
    }
}

enum Answer {
    Skip,
    Send(Option<(u64, String)>),
}

fn produce(
    work: Work,
    updates: Sender<Update>,
    accepted: Receiver<Answer>,
    skip_before: Arc<AtomicUsize>,
) {
    let retrying = matches!(work, Work::Resume(_) | Work::Planned(..));
    let (plan, start) = match work {
        Work::Paths(paths) => match Plan::build(paths, &updates) {
            Ok(plan) => (Arc::new(plan), 0),
            Err(e) => {
                let _ = updates.send(Update::Error(e));
                return;
            }
        },
        Work::Resume(retry) => (retry.plan, retry.start),
        Work::Planned(plan, _) => (plan, 0),
        Work::Paste(_, plan, _) => (Arc::new(plan), 0),
    };
    let files = &plan.files[start..];
    let count = files.len();
    let bytes = files.iter().map(|f| f.size).sum();
    for (index, source) in files.iter().enumerate() {
        let id = Uuid::new_v4().to_string();
        let offer = Offer {
            id: id.clone(),
            plan: plan.clone(),
            index,
            count,
            bytes,
        };
        if updates.send(Update::Offer(offer)).is_err() {
            return;
        }
        let prefix = match accepted.recv() {
            Ok(Answer::Send(prefix)) if !updates.is_disconnected() => prefix,
            Ok(Answer::Skip) => continue,
            _ => return,
        };
        // The receiver may fail to create/write this file while its first
        // frames are still in flight. Stop reading without restarting the
        // batch, re-enumerating its directory, or consuming the next accept.
        let active = || !updates.is_disconnected() && index >= skip_before.load(Ordering::Relaxed);
        if !active() {
            continue;
        }
        let result = paths::open_source(&source.path, source.size).and_then(|file| {
            if retrying && source.modified.is_none() {
                return Err(io::Error::other("无法验证源文件版本"));
            }
            source.check_version(&file)?;
            transfer::stream_from(
                &file,
                &id,
                source.size,
                prefix
                    .as_ref()
                    .map(|(bytes, digest)| (*bytes, digest.as_str())),
                active,
                |frame| {
                    if !active() {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    // A same-size edit during a long hold could otherwise yield
                    // a valid hash of a mixture of two versions.
                    if matches!(frame, Frame::End { .. }) {
                        source.check_version(&file)?;
                    }
                    updates
                        .send(Update::Data(frame))
                        .map_err(|_| io::ErrorKind::Interrupted.into())
                },
            )
        });
        if result.is_err()
            && active()
            && updates
                .send(Update::Error("读取失败或源文件已更改"))
                .is_err()
        {
            return;
        }
    }
}

#[derive(PartialEq)]
enum Phase {
    Next,
    Offered,
    Streaming,
    Confirming,
    Pasting,
}

struct Batch {
    id: String,
    cont: Option<String>,
    kind: &'static str,
    updates: Receiver<Update>,
    accepted: Sender<Answer>,
    skip_before: Arc<AtomicUsize>,
    retry: Option<Retry>,
    phase: Phase,
    file: Option<Offer>,
    last_id: Option<String>,
    can_hold: bool,
    verifying: bool,
    notified: bool,
    touched: Instant,
    progress: Instant,
    sent: u64,
    failed: usize,
}

impl Batch {
    fn start(work: Work) -> io::Result<Self> {
        let (kind, id, cont) = match &work {
            Work::Paths(_) | Work::Planned(..) => ("send", Uuid::new_v4().to_string(), None),
            Work::Resume(retry) => ("send", Uuid::new_v4().to_string(), Some(retry.cont.clone())),
            Work::Paste(id, ..) => ("paste", id.clone(), None),
        };
        let retry = match &work {
            Work::Resume(retry) => Some(Retry {
                timed_out: None,
                ..retry.clone()
            }),
            Work::Planned(plan, at) => Some(Retry {
                at: *at,
                ..Retry::new(plan.clone(), id.clone())
            }),
            _ => None,
        };
        let (tx, updates) = flume::bounded(2);
        let (accepted, rx) = flume::bounded(1);
        let skip_before = Arc::new(AtomicUsize::new(0));
        let reader_skip = skip_before.clone();
        thread::Builder::new()
            .name("twindesk-files-read".into())
            .spawn(move || produce(work, tx, rx, reader_skip))?;
        Ok(Self {
            id,
            cont,
            kind,
            updates,
            accepted,
            skip_before,
            retry,
            phase: Phase::Next,
            file: None,
            last_id: None,
            can_hold: false,
            verifying: false,
            notified: false,
            touched: Instant::now(),
            progress: Instant::now(),
            sent: 0,
            failed: 0,
        })
    }

    fn owns(&self, message: &Value) -> bool {
        self.file.as_ref().is_some_and(|f| message["id"] == f.id)
            // A batch stop can cross the last acknowledgement before
            // the peer has seen our next offer. Never treat a late
            // single-file cancellation as a stop for its successor.
            || (message["t"] == "file.cancel" && message["stop"] == true
                && message["batch"] == self.id
                && self.last_id.as_ref().is_some_and(|id| message["id"] == *id))
    }

    fn status(&self, output: &Output, text: impl Into<String>) {
        if self.kind == "paste" {
            output.paste_status(text);
        } else {
            output.status(text);
        }
    }

    fn touch(&mut self) {
        self.touched = Instant::now();
        self.notified = false;
    }

    fn suspended(&self, paused: bool) -> bool {
        paused
            && self.kind == "send"
            && (self.phase == Phase::Streaming
                || (self.phase == Phase::Next && self.last_id.is_none()))
    }

    fn unsent_end(&self, output: &Output) -> bool {
        self.phase == Phase::Confirming
            && self.file.as_ref().is_some_and(|f| {
                output
                    .wire
                    .iter()
                    .any(|m| m["t"] == "file.end" && m["id"] == f.id)
            })
    }

    fn discard(&self, output: &mut Output, notify: bool) {
        let mut id = self.last_id.as_ref();
        if let Some(f) = &self.file {
            id = Some(&f.id);
            output.wire.retain(|m| {
                if m["id"] == f.id && m["t"] == "file.offer" {
                    // This offer hasn't reached the session. Only the previous
                    // file, if any, can identify this batch to the peer.
                    id = self.last_id.as_ref();
                    return false;
                }
                m["id"] != f.id
                    || !matches!(
                        m["t"].as_str(),
                        Some("file.chunk" | "file.end" | "file.hold")
                    )
            });
        }
        if notify && let Some(id) = id {
            output.push(json!({"t":"file.cancel", "id":id, "batch":self.id, "stop":true}));
        }
        if notify && self.kind == "paste" {
            output.push(json!({"t":"fclip.gone","id":self.id}));
        }
    }
}

#[derive(Default)]
pub(super) struct Queue {
    pending: VecDeque<Work>,
    current: Option<Batch>,
    // Keep the reader for an unpublished paused selection or a negotiated
    // ordinary stream behind one paste. Never reopen or re-offer it.
    held: Option<Batch>,
    // Service debt after a paste, cleared on the next ordinary file boundary.
    ordinary_due: u64,
    preparing: Option<Receiver<Prepared>>,
    paused: bool,
}

impl Queue {
    // At most one directory walk overlaps an ordinary transfer. The first
    // unplanned Paths entry stays in place until the result is consumed.
    pub fn preparing(&mut self) -> Option<Receiver<Prepared>> {
        if let Some(rx) = &self.preparing {
            return Some(rx.clone());
        }
        if self.pending.is_empty() {
            return None;
        }
        let mut count = self.ordinary()?.retry.as_ref()?.plan.files.len();
        for work in self.pending.iter().take(MAX_RETRIES - 1) {
            match work {
                Work::Planned(plan, _) => count += plan.files.len(),
                Work::Paths(paths) if count < MAX_FILES && paths.len() <= MAX_FILES - count => {
                    let (tx, rx) = flume::bounded(1);
                    let paths = paths.clone();
                    thread::Builder::new()
                        .name("files-prepare".into())
                        .spawn(move || {
                            let plan = Plan::build(paths, &tx);
                            let _ = tx.send(plan);
                        })
                        .ok()?;
                    self.preparing = Some(rx.clone());
                    return Some(rx);
                }
                Work::Paths(_) => break,
                _ => {}
            }
        }
        None
    }

    pub fn prepared(&mut self, result: Result<Prepared, flume::RecvError>, output: &Output) {
        self.preparing = None;
        let Some(index) = self
            .pending
            .iter()
            .position(|w| matches!(w, Work::Paths(_)))
        else {
            return;
        };
        match result.unwrap_or(Err("文件清单读取中断")) {
            Ok(plan) => self.pending[index] = Work::Planned(Arc::new(plan), None),
            Err(e) => {
                self.pending.remove(index);
                output.status(e);
            }
        }
    }

    fn with_pending(&self, mut retry: Retry) -> Retry {
        let mut remaining = MAX_FILES - retry.plan.files.len();
        for work in &self.pending {
            if let Work::Planned(plan, at) = work {
                if retry.queued.len() >= MAX_RETRIES - 1 || plan.files.len() > remaining {
                    break;
                }
                if let Some(at) = at {
                    if at.elapsed() >= crate::resume::TTL {
                        continue;
                    }
                    retry.at = Some(retry.at.unwrap_or(*at).min(*at));
                }
                remaining -= plan.files.len();
                retry.queued.push(plan.clone());
            }
        }
        retry
    }

    pub fn planned_count(&self) -> usize {
        self.pending
            .iter()
            .filter(|w| matches!(w, Work::Planned(..)))
            .count()
    }

    fn ordinary(&self) -> Option<&Batch> {
        self.held
            .as_ref()
            .or_else(|| self.current.as_ref().filter(|b| b.kind == "send"))
    }

    pub fn live_retry(&self) -> Option<Retry> {
        let batch = self.ordinary()?;
        if batch.phase != Phase::Streaming {
            return None;
        }
        Some(self.with_pending(batch.retry.clone()?))
    }

    pub fn live_id(&self) -> Option<(&str, u64)> {
        let batch = self.ordinary()?;
        (batch.phase == Phase::Streaming).then_some((batch.file.as_ref()?.id.as_str(), batch.sent))
    }

    pub fn active(&self) -> bool {
        self.current.is_some() || self.held.is_some()
    }

    pub fn checkpoint(&mut self, output: &Output) -> Option<Retry> {
        // Never block teardown on a slow walk or retain its raw paths.
        if let Some(rx) = self.preparing.take()
            && let Ok(Ok(plan)) = rx.try_recv()
            && let Some(work) = self
                .pending
                .iter_mut()
                .find(|w| matches!(w, Work::Paths(_)))
        {
            *work = Work::Planned(Arc::new(plan), None);
        }
        let active = self
            .held
            .take()
            .or(self.current.take())
            .filter(|b| b.kind == "send")
            .and_then(|b| {
                // Only an end handed to the session can leave the peer's
                // commit uncertain. Preserve any earlier ambiguity.
                let uncertain = b.phase == Phase::Confirming && !b.unsent_end(output);
                let mut retry = b.retry?;
                retry.prefix_required |= uncertain;
                Some(retry)
            });
        let mut retry = active.or_else(|| {
            std::iter::from_fn(|| self.pending.pop_front()).find_map(|w| match w {
                Work::Resume(retry) => Some(retry),
                Work::Planned(plan, at) => Some(Retry {
                    at,
                    ..Retry::new(plan, Uuid::new_v4().to_string())
                }),
                _ => None,
            })
        })?;
        retry.paused = self.paused;
        Some(self.with_pending(retry))
    }

    pub fn retry(&mut self, mut retry: Retry, output: &Output) {
        retry.timed_out = None;
        let batches = retry.queued.len() + 1;
        self.pending.extend(
            std::mem::take(&mut retry.queued)
                .into_iter()
                .map(|p| Work::Planned(p, retry.at)),
        );
        let current = &retry.plan.files[retry.start];
        output.status(format!(
            "{}（{} 批）：{}",
            if retry.paused {
                "上次发送已暂停，等待继续"
            } else {
                "已重新连接，尝试续传"
            },
            batches,
            current.rel
        ));
        self.paused = retry.paused;
        self.pending.push_front(Work::Resume(retry));
    }

    pub fn state(&mut self) -> (bool, bool) {
        let active =
            self.ordinary().is_some() || self.pending.iter().any(|w| !matches!(w, Work::Paste(..)));
        if !active && self.current.is_none() {
            self.ordinary_due = 0;
        }
        self.paused &= active;
        (active, self.paused)
    }

    pub fn pause(&mut self, on: bool, output: &mut Output) {
        if !self.state().0 || on == self.paused {
            return;
        }
        self.paused = on;
        output.status(if on {
            "已暂停文件发送"
        } else {
            "继续发送文件"
        });
        self.sync_pause(output);
    }

    // Offers and final acknowledgements still have deadlines. Once accepted
    // the peer either holds this exact stream, or ends the old v1 batch. Never
    // retry an unacknowledged file.end: it may already have been committed.
    fn sync_pause(&mut self, output: &mut Output) {
        let Some(b) = self.current.as_mut() else {
            return;
        };
        if b.suspended(true) {
            b.touch();
        }
        if b.kind != "send" || b.phase != Phase::Streaming {
            return;
        }
        let f = b.file.as_ref().unwrap();
        if b.can_hold {
            output.push(json!({"t":"file.hold","id":f.id,"on":self.paused}));
            if !self.paused {
                output.progress(&f.source().rel, false, b.sent, f.source().size);
            }
        } else if self.paused {
            b.discard(output, false);
            output.push(json!({"t":"file.cancel","id":f.id,"pause":true}));
            let first = usize::from(matches!(self.pending.front(), Some(Work::Paste(..))));
            self.pending
                .insert(first, Work::Resume(b.retry.take().unwrap()));
            self.current = None;
            output.status("已暂停，对方使用旧版协议，继续时将重发当前文件");
        }
    }

    pub fn forward(&mut self, receipt: SavedFile, output: &Output) {
        if self.pending.len() >= MAX_BATCHES {
            return output.status("发送队列已满或选择的文件过多");
        }
        // A receipt is always one file. Do not walk the path again. The
        // transfer worker rechecks its identity on open and before file.end.
        let mut source = (*receipt.0).clone();
        source.resume_id = Uuid::new_v4();
        let plan = Plan {
            bytes: source.size,
            entries: 1,
            files: vec![source],
        };
        self.pending.push_back(Work::Planned(Arc::new(plan), None));
        output.status("文件已加入发送队列");
    }

    pub fn enqueue(&mut self, paths: Vec<PathBuf>, output: &Output) {
        if paths.is_empty() {
            return;
        }
        if self.pending.len() >= MAX_BATCHES || paths.len() > MAX_FILES {
            output.status("发送队列已满或选择的文件过多");
            return;
        }
        self.pending.push_back(Work::Paths(paths));
        output.status("文件已加入发送队列");
    }

    pub fn paste(&mut self, id: String, plan: Plan, output: &mut Output) {
        // One waiting grant can overlap the previous batch's final ACK.
        // Do not let it outlive the receiver's grant or block ordinary sends.
        if self.pending.len() >= MAX_BATCHES
            || self.pending.iter().any(|w| matches!(w, Work::Paste(..)))
        {
            output.push(json!({"t":"fclip.gone","id":id}));
            output.paste_status("正在传输其他文件，请稍后再复制");
        } else {
            if self.current.is_some() {
                output.paste_status("剪贴板文件已排队，正在等待发送");
            }
            self.pending
                .push_front(Work::Paste(id, plan, Instant::now()));
        }
    }

    pub fn is_pasting(&self, id: &str) -> bool {
        self.current
            .as_ref()
            .is_some_and(|b| b.kind == "paste" && b.id == id)
            || self
                .pending
                .iter()
                .any(|w| matches!(w, Work::Paste(key, ..) if key == id))
    }

    // Used only on disconnect. Never exempt a checkpoint cancellation or
    // an ambiguous identifier from the conservative teardown rule.
    pub fn paste_reply(&self, m: &Value) -> bool {
        if m["checkpoint"] == true
            || self.stopped_retry(m).is_some()
            || self
                .ordinary()
                .is_some_and(|b| b.owns(m) || m["batch"] == b.id)
        {
            return false;
        }
        if m["t"] == "files.done" {
            return m["batch"].as_str().is_some_and(|id| self.is_pasting(id));
        }
        self.current.as_ref().is_some_and(|b| {
            b.kind == "paste" && b.owns(m) && m.get("batch").is_none_or(|id| *id == b.id)
        })
    }

    pub fn revoke_paste(&mut self, output: &mut Output) {
        self.revoke_grant(None, output);
    }

    pub fn revoke_grant(&mut self, grant: Option<&str>, output: &mut Output) {
        self.pending.retain(|w| {
            if let Work::Paste(id, ..) = w
                && grant.is_none_or(|key| key == id)
            {
                output.push(json!({"t":"fclip.gone","id":id}));
                return false;
            }
            true
        });
        if self
            .current
            .as_ref()
            .is_some_and(|b| b.kind == "paste" && grant.is_none_or(|key| key == b.id))
            && let Some(b) = self.current.take()
        {
            b.discard(output, true);
        }
    }

    // Run before flushing the wire. Both hold transitions are FIFO barriers:
    // no ordinary data frame can pass the paste or its release.
    pub fn schedule_paste(&mut self, output: &mut Output) {
        if self.current.is_none() && self.held.is_some() {
            self.current = self.held.take();
            if !self.paused {
                self.sync_pause(output);
            }
        }
        let Some(Work::Paste(_, plan, at)) = self.pending.front() else {
            return;
        };
        if plan.files.len() > PRIORITY_FILES
            || plan.bytes > PRIORITY_BYTES
            || at.elapsed() >= IDLE - ANSWER
            || (!self.paused && self.ordinary_due > 0)
            || !self.current.as_ref().is_some_and(|b| {
                // A manual pause during enumeration leaves the first offer
                // unread. No stream exists on the peer to hold or release.
                b.kind == "send"
                    && (b.phase == Phase::Streaming && b.can_hold
                        || self.paused && b.phase == Phase::Next && b.last_id.is_none())
            })
        {
            return;
        }
        let Some(paste) = self.start_pending(0, output) else {
            return;
        };
        let batch = self.current.replace(paste).unwrap();
        if !self.paused {
            let file = batch.file.as_ref().unwrap();
            output.push(json!({"t":"file.hold","id":file.id,"on":true}));
        }
        self.held = Some(batch);
    }

    fn start_pending(&mut self, index: usize, output: &mut Output) -> Option<Batch> {
        let work = self.pending.remove(index)?;
        let paste = match &work {
            Work::Paste(id, _, at) if at.elapsed() >= IDLE - ANSWER => {
                output.push(json!({"t":"fclip.gone","id":id}));
                output.paste_status("剪贴板文件排队超时，请重新复制");
                return None;
            }
            Work::Paste(id, ..) => Some(id.clone()),
            _ => None,
        };
        match Batch::start(work) {
            Ok(batch) => {
                if paste.is_some() {
                    self.ordinary_due = PRIORITY_BYTES;
                }
                Some(batch)
            }
            Err(_) => {
                if let Some(id) = paste {
                    output.push(json!({"t":"fclip.gone","id":id}));
                    output.paste_status("无法启动剪贴板文件读取任务");
                } else {
                    output.status("无法启动文件读取任务");
                }
                None
            }
        }
    }

    pub fn source(&mut self, output: &mut Output) -> Option<&Receiver<Update>> {
        while self.current.is_none() {
            if self.paused && !matches!(self.pending.front(), Some(Work::Paste(..))) {
                return None;
            }
            let index = usize::from(
                !self.paused
                    && self.ordinary_due > 0
                    && self.pending.len() > 1
                    && matches!(self.pending.front(), Some(Work::Paste(..))),
            );
            if self.preparing.is_some() && matches!(self.pending.get(index), Some(Work::Paths(_))) {
                return None;
            }
            self.pending.get(index)?;
            self.current = self.start_pending(index, output);
        }
        let b = self.current.as_ref()?;
        (matches!(b.phase, Phase::Next | Phase::Streaming) && !b.suspended(self.paused))
            .then_some(&b.updates)
    }

    fn stopped_retry(&self, message: &Value) -> Option<usize> {
        // A paused head can sit behind one waiting clipboard grant.
        self.pending
            .iter()
            .take(2)
            .position(|work| matches!(work, Work::Resume(r) if r.stopped_after_timeout(message)))
    }

    pub fn owns(&self, message: &Value) -> bool {
        self.current.as_ref().is_some_and(|b| b.owns(message))
            || self.held.as_ref().is_some_and(|b| b.owns(message))
            || self.stopped_retry(message).is_some()
    }

    pub fn update(&mut self, result: Result<Update, flume::RecvError>, output: &mut Output) {
        let Some(b) = &mut self.current else { return };
        // A single producer emits in order. After an early negative ACK
        // only its bounded read-ahead can precede the next offer.
        if b.phase == Phase::Next
            && b.last_id.is_some()
            && matches!(result, Ok(Update::Data(_) | Update::Error(_)))
        {
            return;
        }
        b.touch();
        match result {
            Ok(Update::Offer(f)) => {
                let source = f.source();
                let name = source.rel.rsplit('/').next().unwrap();
                let mut offer = json!({
                    "t":"file.offer", "id":f.id, "name":name, "size":source.size,
                    "drop":b.kind, "batch":b.id, "rel":source.rel, "index":f.index,
                    "count":f.count, "bytes":f.bytes,
                });
                if b.kind == "send" {
                    offer["hold"] = json!(1);
                    offer["stall"] = json!(1);
                    offer["resumeLimit"] = json!(MAX_LIVE_PREFIX);
                    offer["resumeId"] = json!(source.resume_id.to_string());
                    b.retry
                        .get_or_insert_with(|| Retry::new(f.plan.clone(), b.id.clone()));
                }
                if let Some(cont) = &b.cont {
                    offer["cont"] = json!(cont);
                }
                output.push(offer);
                b.status(
                    output,
                    format!(
                        "等待对方接收（{}/{}）：{}",
                        f.index + 1,
                        f.count,
                        source.rel
                    ),
                );
                b.phase = Phase::Offered;
                b.file = Some(f);
                b.sent = 0;
            }
            Ok(Update::Data(frame)) => {
                b.verifying = false;
                if let Some(r) = &mut b.retry {
                    r.at = None;
                }
                let f = b.file.as_ref().unwrap().source();
                match &frame {
                    Frame::Chunk { data, .. } => {
                        let bytes = crate::decoded_len(data);
                        b.sent += bytes;
                        if b.kind == "send" {
                            self.ordinary_due = self.ordinary_due.saturating_sub(bytes);
                        }
                        if b.progress.elapsed() >= Duration::from_millis(100) || b.sent == f.size {
                            output.progress(&f.rel, false, b.sent, f.size);
                            b.progress = b.touched;
                        }
                    }
                    Frame::End { .. } => b.phase = Phase::Confirming,
                }
                output.push(json!(frame));
            }
            Ok(Update::Error(reason)) => {
                if b.kind == "paste" {
                    b.discard(output, true);
                    b.status(output, reason);
                    self.current = None;
                } else if let Some(f) = &b.file {
                    output.push(json!({"t":"file.cancel","id":f.id}));
                    self.advance(false, reason, output);
                } else {
                    b.status(output, reason);
                    self.current = None;
                }
            }
            Err(_) => {
                b.discard(output, true);
                b.status(output, "文件读取任务已中断");
                self.current = None;
            }
        }
    }

    pub fn answer(&mut self, message: &Value, output: &mut Output) {
        if let Some(index) = self.stopped_retry(message) {
            self.pending.remove(index);
            output.status("对方已停止接收此批文件");
            return;
        }
        if message["t"] == "files.done" && message["ok"] == false {
            let before = self.pending.len();
            self.pending
                .retain(|w| !matches!(w, Work::Paste(id, ..) if message["batch"] == *id));
            if self.pending.len() < before {
                output.paste_status("对方已停止接收此批文件");
            }
        }
        // A peer cancellation or write failure can still target the held
        // ordinary file. Apply it to that batch without disturbing the paste.
        if self.held.as_ref().is_some_and(|b| {
            b.owns(message) || message["t"] == "files.done" && message["batch"] == b.id
        }) {
            std::mem::swap(&mut self.current, &mut self.held);
            self.answer_current(message, output);
            std::mem::swap(&mut self.current, &mut self.held);
        } else {
            self.answer_current(message, output);
        }
    }

    fn answer_current(&mut self, message: &Value, output: &mut Output) {
        let Some(b) = &mut self.current else { return };
        let owns = b.owns(message);
        let ok = message["ok"] == true;
        if ok
            && (b.unsent_end(output)
                || message["t"] == "file.done" && message.get("batch").is_some_and(|k| *k != b.id)
                || message["t"] == "files.done"
                    && b.file.as_ref().is_some_and(|f| {
                        message
                            .get("files")
                            .is_some_and(|n| n.as_u64() != Some(f.count as u64))
                    }))
        {
            return;
        }
        if message["t"] == "files.done" {
            // Some v1 receivers report the final batch before file.done.
            if message["batch"] == b.id {
                if matches!(b.phase, Phase::Confirming | Phase::Pasting)
                    && b.file.as_ref().is_some_and(|f| f.index + 1 == f.count)
                {
                    self.advance(ok, "对方未能保存整批文件", output);
                } else if !ok {
                    b.discard(output, true);
                    b.status(output, "对方已停止接收此批文件");
                    self.current = None;
                }
            }
            return;
        }
        if !owns {
            return;
        }
        if message["t"] == "file.cancel" {
            if message["stalled"] == true
                && message["batch"] == b.id
                && b.file.as_ref().is_some_and(|f| {
                    message["id"] == f.id && message["resumeId"] == f.source().resume_id.to_string()
                })
                && b.kind == "send"
                && matches!(b.phase, Phase::Offered | Phase::Streaming)
            {
                self.pause_stalled(output, false);
                return;
            }
            b.discard(output, false);
            b.status(
                output,
                if b.phase == Phase::Confirming {
                    "文件传输中断，保存结果未知，请检查接收端"
                } else {
                    "文件传输已中断或被对方取消"
                },
            );
            self.current = None;
            return;
        }
        let Some(f) = b.file.as_ref() else { return };
        if b.kind == "paste"
            && ((message["t"] == "file.refuse" && b.phase == Phase::Offered)
                || (message["t"] == "file.done" && !ok))
        {
            // A partial clipboard manifest cannot produce a valid paste
            // receipt. Revoke this grant and let independent sends run.
            b.discard(output, true);
            b.status(output, "对方未能接收全部剪贴板文件，请重新复制");
            self.current = None;
            return;
        }
        match message["t"].as_str() {
            Some("file.accept") if b.phase == Phase::Offered => {
                let prefix = message["offset"]
                    .as_u64()
                    .filter(|&n| {
                        n > 0
                            && n <= f.source().size.min(MAX_LIVE_PREFIX)
                            && b.cont.is_some()
                            && message["resumeId"] == f.source().resume_id.to_string()
                    })
                    .zip(
                        message["prefixSha256"]
                            .as_str()
                            .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
                            .map(str::to_owned),
                    );
                if prefix.is_none()
                    && (message["offset"].as_u64().unwrap_or(0) != 0
                        || b.retry.as_ref().is_some_and(|r| r.prefix_required))
                {
                    output.push(json!({"t":"file.cancel","id":f.id}));
                    let _ = b.accepted.try_send(Answer::Skip);
                    self.advance(false, "无法确认断点，已避免重复发送", output);
                    return;
                }
                b.can_hold = b.kind == "send" && message["hold"] == 1;
                b.phase = Phase::Streaming;
                if self.paused && b.kind == "send" && !b.can_hold {
                    self.sync_pause(output);
                    return;
                }
                b.verifying = prefix.is_some();
                b.sent = prefix.as_ref().map_or(0, |(bytes, _)| *bytes);
                if b.sent > 0 {
                    b.status(
                        output,
                        format!("从 {} 字节处续传：{}", b.sent, f.source().rel),
                    );
                }
                if b.accepted.try_send(Answer::Send(prefix)).is_err() {
                    b.discard(output, true);
                    b.status(output, "文件读取任务已中断");
                    self.current = None;
                    return;
                }
                b.touched = Instant::now();
                b.notified = false;
                b.progress = b.touched;
                if self.paused && b.kind == "send" {
                    self.sync_pause(output);
                } else {
                    output.progress(&f.source().rel, false, b.sent, f.source().size);
                }
            }
            Some("file.refuse") if b.phase == Phase::Offered => {
                if message["why"] == "not_allowed" {
                    b.status(output, "对方不允许接收文件");
                    self.current = None;
                    return;
                }
                let reason = match message["why"].as_str() {
                    Some("too_big") => "文件超出对方的大小限制",
                    Some("busy") => "对方正在接收其他文件",
                    _ => "对方拒绝接收",
                };
                let _ = b.accepted.try_send(Answer::Skip);
                self.advance(false, reason, output);
            }
            Some("file.done") if b.phase == Phase::Confirming => {
                if ok && b.kind == "paste" && f.index + 1 == f.count {
                    // Windows native paste acknowledges the staging file
                    // before Explorer reports whether the paste succeeded.
                    b.phase = Phase::Pasting;
                    b.touch();
                    b.status(output, "文件已传输，等待对方确认整批接收");
                } else {
                    self.advance(ok, "对方保存文件失败", output);
                }
            }
            Some("file.done")
                if message["ok"] == false
                    && matches!(b.phase, Phase::Offered | Phase::Streaming) =>
            {
                if b.phase == Phase::Offered {
                    let _ = b.accepted.try_send(Answer::Skip);
                } else {
                    b.skip_before.store(f.index + 1, Ordering::Relaxed);
                    b.discard(output, false);
                }
                self.advance(false, "对方保存文件失败", output);
            }
            Some("file.done") if !ok && matches!(b.phase, Phase::Offered | Phase::Streaming) => {
                b.discard(output, true);
                b.status(output, "对方接收失败，已停止发送此批文件");
                self.current = None;
            }
            _ => {}
        }
    }

    fn advance(&mut self, ok: bool, reason: &str, output: &mut Output) {
        let b = self.current.as_mut().unwrap();
        let f = b.file.take().unwrap();
        if b.kind == "send" {
            self.ordinary_due = 0;
        }
        if ok {
            output.complete(f.source().rel.clone(), false, f.source().size);
        } else {
            b.failed += 1;
            b.status(output, format!("{reason}：{}", f.source().rel));
        }
        if f.index + 1 == f.count {
            if b.failed == 0 {
                b.status(output, format!("已发送 {} 个文件", f.count));
            } else if f.count > 1 {
                b.status(
                    output,
                    format!("本批 {} 个文件，{} 个发送失败", f.count, b.failed),
                );
            }
            self.current = None;
        } else {
            if let Some(r) = &mut b.retry {
                r.start = f.position() + 1;
                r.prefix_required = false;
            }
            b.last_id = Some(f.id);
            b.phase = Phase::Next;
            b.touch();
        }
    }

    pub fn cancel_prefix(&mut self, m: &Value, output: &mut Output) {
        let matches = |r: &Retry| {
            m["cont"] == r.cont && m["id"] == r.plan.files[r.start].resume_id.to_string()
        };
        if let Some(i) = self
            .pending
            .iter()
            .position(|w| matches!(w, Work::Resume(r) if matches(r)))
        {
            self.pending.remove(i);
        } else if let Some(b) = self.held.take_if(|b| b.retry.as_ref().is_some_and(matches)) {
            b.discard(output, true);
        } else if let Some(b) = self
            .current
            .take_if(|b| b.retry.as_ref().is_some_and(matches))
        {
            b.discard(output, true);
        } else {
            return;
        }
        output.status("对方已取消续传");
    }

    pub fn cancel(&mut self, output: &mut Output) {
        self.revoke_paste(output);
        if let Some(Work::Resume(r)) = self.pending.front() {
            output.cancel_prefix(&r.cont, r.plan.files[r.start].resume_id);
        }
        self.pending.clear();
        self.preparing = None;
        self.paused = false;
        self.ordinary_due = 0;
        if let Some(b) = self.held.take().or(self.current.take()) {
            b.discard(output, true);
            output.status("已停止文件发送");
        }
    }

    pub fn suspend_recovery(&mut self) {
        // Freeze the checkpoint without sending a hold frame to a dead session.
        self.paused = true;
    }

    // Only before file.end. A missing final acknowledgement never grants
    // permission to re-offer a file that could already have been published.
    fn pause_stalled(&mut self, output: &mut Output, notify: bool) {
        let mut batch = self.current.take().unwrap();
        let file = batch.file.as_ref().unwrap();
        batch.discard(output, false);
        if notify {
            output.push(json!({
                "t":"file.cancel", "id":file.id, "batch":batch.id,
                "pause":true, "stalled":true, "resumeId":file.source().resume_id.to_string()
            }));
        }
        self.park_retry(batch.retry.take().unwrap());
        output.status("文件传输停滞，已暂停发送。检查连接后点「继续发送」");
    }

    fn park_retry(&mut self, mut retry: Retry) {
        retry.at.get_or_insert_with(Instant::now);
        self.paused = true;
        let first = usize::from(matches!(self.pending.front(), Some(Work::Paste(..))));
        self.pending.insert(first, Work::Resume(retry));
    }

    pub fn expire(&mut self, output: &mut Output) {
        self.pending.retain(|w| {
            let saved = match w {
                Work::Planned(_, at) => *at,
                Work::Resume(r) => r.at,
                _ => None,
            };
            if saved.is_some_and(|at| at.elapsed() >= crate::resume::TTL) {
                output.status("未开始的续传批次已过期，请重新选择文件");
                return false;
            }
            if let Work::Paste(id, _, since) = w
                && since.elapsed() >= IDLE - ANSWER
            {
                output.push(json!({"t":"fclip.gone","id":id}));
                output.paste_status("剪贴板文件排队超时，请重新复制");
                return false;
            }
            true
        });
        let Some(b) = &mut self.current else { return };
        if b.suspended(self.paused) {
            return;
        }
        // The offer, data, or final frame has not reached the session yet.
        // Its own backpressure timeout remains enforced by Output::flush.
        let queued = (!output.wire.is_empty()
            && matches!(b.phase, Phase::Next | Phase::Streaming)
            && !b.updates.is_empty())
            || b.file.as_ref().is_some_and(|f| {
                output.wire.iter().any(|m| {
                    m["id"] == f.id
                        && matches!(
                            m["t"].as_str(),
                            Some("file.offer" | "file.chunk" | "file.end" | "file.hold")
                        )
                })
            });
        if queued {
            b.touched = Instant::now();
        }
        let elapsed = if queued {
            output.stalled.map_or(Duration::ZERO, |at| at.elapsed())
        } else {
            b.touched.elapsed()
        };
        if !b.notified && b.kind == "send" && elapsed >= crate::NOTICE {
            b.notified = true;
            output.status(if queued {
                "文件发送通道繁忙，正在等待队列恢复"
            } else {
                match b.phase {
                    Phase::Offered if b.cont.is_some() => "正在等待对方核验续传断点",
                    Phase::Offered => "正在等待对方接收文件",
                    Phase::Streaming if b.verifying => "正在核验本机文件断点",
                    Phase::Confirming => "文件已发出，正在等待对方确认保存",
                    _ => "正在等待本机读取文件",
                }
            });
        }
        let limit = match b.phase {
            Phase::Offered if b.cont.is_none() => ANSWER,
            Phase::Offered => crate::VERIFY_IDLE,
            Phase::Streaming if b.verifying => crate::VERIFY_IDLE,
            _ => IDLE,
        };
        if queued || elapsed < limit {
            return;
        }
        if b.kind == "send" && matches!(b.phase, Phase::Offered | Phase::Streaming) {
            self.pause_stalled(output, true);
            return;
        }
        // file.end left our queue. The receiver may already have saved it.
        // Never send it twice or report success. Preserve only the unoffered
        // suffix of this exact selection, requiring explicit local resume.
        if b.kind == "send"
            && b.phase == Phase::Confirming
            && let Some(file) = &b.file
            && file.index + 1 < file.count
        {
            let mut retry = b.retry.take().unwrap();
            retry.start = file.position() + 1;
            retry.prefix_required = false;
            retry.timed_out = Some((b.id.clone(), file.id.clone()));
            output.push(
                json!({"t":"file.cancel","id":file.id,"batch":b.id,"stop":true,"pause":true}),
            );
            self.current = None;
            self.ordinary_due = 0;
            self.park_retry(retry);
            output.status("等待保存确认超时，请检查接收端。继续时将跳过该文件，发送剩余项目");
            return;
        }
        if b.phase == Phase::Pasting {
            output.paste_status("文件已传输，未收到对方的整批确认");
        } else {
            b.discard(output, true);
            b.status(
                output,
                if b.phase == Phase::Confirming {
                    "等待保存确认超时，未重发，请检查接收端"
                } else {
                    "文件发送超时，已停止此批文件"
                },
            );
        }
        self.current = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_one(queue: &mut Queue, output: &mut Output) -> Value {
        let event = queue
            .source(output)
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        queue.update(Ok(event), output);
        output.wire.pop_front().unwrap()
    }

    #[test]
    fn paused_before_first_offer_still_allows_small_pastes() {
        let dir = tempfile::tempdir().unwrap();
        let item = dir.path().join("item");
        fs::write(&item, "abc").unwrap();
        let (events, _rx) = flume::bounded(32);
        let mut out = Output::new(events.clone());
        let mut q = Queue::default();
        q.enqueue(vec![item.clone(), item.clone()], &out);
        // The worker has started its walk but hasn't consumed its first offer.
        let reader = q.source(&mut out).unwrap().clone();
        q.pause(true, &mut out);
        for key in ["first", "second"] {
            let plan = Plan::build(vec![item.clone()], &events).unwrap();
            q.paste(key.into(), plan, &mut out);
            q.schedule_paste(&mut out);
            assert!(out.wire.is_empty());
            let paste = read_one(&mut q, &mut out);
            assert_eq!(paste["batch"], key);
            q.answer(&json!({"t":"file.accept","id":paste["id"]}), &mut out);
            assert_eq!(read_one(&mut q, &mut out)["t"], "file.chunk");
            assert_eq!(read_one(&mut q, &mut out)["t"], "file.end");
            q.answer(&json!({"t":"files.done","batch":key,"ok":true}), &mut out);
            q.schedule_paste(&mut out);
            assert!(q.source(&mut out).is_none());
            assert_eq!(q.state(), (true, true));
        }
        q.pause(false, &mut out);
        assert!(out.wire.is_empty());
        assert!(q.source(&mut out).unwrap().same_channel(&reader));
        drop(reader);
        let regular = read_one(&mut q, &mut out);
        assert_eq!(regular["drop"], "send");
        assert_eq!(regular["index"], 0);
        assert_eq!(regular["count"], 2);
    }

    #[test]
    fn priority_paste_never_starves_a_large_file_and_honors_manual_pause() {
        let dir = tempfile::tempdir().unwrap();
        let item = dir.path().join("large");
        fs::File::create(&item)
            .unwrap()
            .set_len(PRIORITY_BYTES + 2 * 65536)
            .unwrap();
        let clip = dir.path().join("clip");
        fs::write(&clip, "abc").unwrap();
        let (events, _rx) = flume::bounded(32);
        let plan = || Plan::build(vec![clip.clone()], &events).unwrap();
        let mut output = Output::new(events.clone());
        let mut q = Queue::default();
        q.enqueue(vec![item], &output);
        let offer = read_one(&mut q, &mut output);
        q.answer(
            &json!({"t":"file.accept","id":offer["id"],"hold":1}),
            &mut output,
        );
        assert_eq!(read_one(&mut q, &mut output)["seq"], 0);
        q.paste("first".into(), plan(), &mut output);
        q.schedule_paste(&mut output);
        assert_eq!(output.wire.pop_front().unwrap()["on"], true);
        let paste = read_one(&mut q, &mut output);
        assert_eq!(paste["batch"], "first");
        assert_eq!(q.live_id().unwrap(), (offer["id"].as_str().unwrap(), 65536));
        assert_eq!(q.live_retry().unwrap().cont, offer["batch"]);
        q.paste("second".into(), plan(), &mut output);
        q.answer(&json!({"t":"file.refuse","id":paste["id"]}), &mut output);
        q.schedule_paste(&mut output);
        assert_eq!(output.wire.pop_front().unwrap()["id"], paste["id"]);
        assert_eq!(output.wire.pop_front().unwrap()["id"], "first");
        assert_eq!(output.wire.pop_front().unwrap()["on"], false);
        for seq in 1..=PRIORITY_BYTES / 65536 {
            q.schedule_paste(&mut output);
            let chunk = read_one(&mut q, &mut output);
            assert_eq!(chunk["seq"], seq);
            assert_eq!(chunk["id"], offer["id"]);
        }
        q.schedule_paste(&mut output);
        assert_eq!(output.wire.pop_front().unwrap()["on"], true);
        assert_eq!(read_one(&mut q, &mut output)["batch"], "second");
        q.pause(true, &mut output);
        q.revoke_grant(Some("second"), &mut output);
        q.schedule_paste(&mut output);
        assert_eq!(output.wire.pop_front().unwrap()["t"], "file.cancel");
        assert_eq!(output.wire.pop_front().unwrap()["t"], "fclip.gone");
        assert!(output.wire.is_empty());
        assert!(q.source(&mut output).is_none());
        q.pause(false, &mut output);
        assert_eq!(output.wire.pop_front().unwrap()["on"], false);
        assert_eq!(
            read_one(&mut q, &mut output)["seq"],
            PRIORITY_BYTES / 65536 + 1
        );
        assert_eq!(read_one(&mut q, &mut output)["t"], "file.end");
    }

    #[test]
    fn priority_paste_keeps_stop_and_disconnect_scoped_to_the_ordinary_file() {
        let dir = tempfile::tempdir().unwrap();
        let item = dir.path().join("file");
        fs::write(&item, "abc").unwrap();
        for stop in [false, true] {
            let mut q = Queue::default();
            let (events, _rx) = flume::bounded(32);
            let mut output = Output::new(events.clone());
            q.enqueue(vec![item.clone()], &output);
            let offer = read_one(&mut q, &mut output);
            q.answer(
                &json!({"t":"file.accept","id":offer["id"],"hold":1}),
                &mut output,
            );
            let plan = Plan::build(vec![item.clone()], &events).unwrap();
            q.paste("grant".into(), plan, &mut output);
            q.schedule_paste(&mut output);
            assert_eq!(output.wire.pop_front().unwrap()["on"], true);
            let paste = read_one(&mut q, &mut output);
            assert_eq!(paste["batch"], "grant");
            if stop {
                let cancel = json!({"t":"file.cancel","id":offer["id"]});
                assert!(q.owns(&cancel));
                q.answer(&cancel, &mut output);
                assert_eq!(q.state(), (false, false));
                q.answer(&json!({"t":"file.accept","id":paste["id"]}), &mut output);
                assert_eq!(read_one(&mut q, &mut output)["id"], paste["id"]);
                assert!(q.checkpoint(&output).is_none());
            } else {
                let retry = q.checkpoint(&output).unwrap();
                assert_eq!(retry.cont, offer["batch"]);
                assert!(!retry.paused);
                assert!(retry.queued.is_empty());
            }
        }
    }

    #[test]
    fn disconnect_scopes_paste_refusals_to_their_own_grant() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        fs::write(&path, b"abc").unwrap();
        let (events, _rx) = flume::bounded(32);
        let mut out = Output::new(events.clone());
        let mut q = Queue::default();
        q.enqueue(vec![path.clone()], &out);
        let regular = read_one(&mut q, &mut out);
        q.answer(
            &json!({"t":"file.accept","id":regular["id"],"hold":1}),
            &mut out,
        );
        let plan = Plan::build(vec![path], &events).unwrap();
        q.paste("clip".into(), plan, &mut out);
        q.schedule_paste(&mut out);
        assert_eq!(out.wire.pop_front().unwrap()["on"], true);
        let paste = read_one(&mut q, &mut out);
        let reject = json!({"t":"file.refuse","id":paste["id"]});
        let failed = json!({"t":"files.done","batch":"clip","ok":false,"files":0});
        for id in [regular["id"].clone(), json!("unknown")] {
            let cancel = json!({"t":"file.cancel","id":id});
            assert!(!crate::settle_disconnect(
                [crate::Command::Wire(cancel)].into_iter(),
                &mut q,
                &mut out
            ));
        }
        let commands = [
            crate::Command::Pause(true),
            crate::Command::Wire(reject),
            crate::Command::Wire(failed),
        ];
        assert!(crate::settle_disconnect(
            commands.into_iter(),
            &mut q,
            &mut out
        ));
        let retry = q.checkpoint(&out).unwrap();
        assert!(retry.paused);
        assert_eq!(retry.cont, regular["batch"]);
        assert_eq!(retry.plan.files.len(), 1);
    }

    #[test]
    fn disconnect_honors_only_matching_confirmations_after_dispatched_end() {
        for batch in [false, true] {
            for dispatched in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let item = dir.path().join("item");
                fs::write(&item, b"").unwrap();
                let (events, rx) = flume::bounded(32);
                let mut out = Output::new(events);
                let mut queue = Queue::default();
                queue.enqueue(vec![item], &out);
                let offer = read_one(&mut queue, &mut out);
                queue.answer(&json!({"t":"file.accept","id":offer["id"]}), &mut out);
                let end = read_one(&mut queue, &mut out);
                assert_eq!(end["t"], "file.end");
                if !dispatched {
                    out.push(end);
                    let (tx, rx) = flume::bounded(1);
                    drop(rx);
                    assert!(out.flush(&tx, (true, false), (true, false)).is_err());
                }
                let ack = if batch {
                    json!({"t":"files.done","ok":true,"batch":offer["batch"],"files":1})
                } else {
                    json!({"t":"file.done","ok":true,"id":offer["id"]})
                };
                queue.answer(
                    &json!({"t":"files.done","batch":offer["batch"],"files":0,"ok":true}),
                    &mut out,
                );
                assert!(queue.active());
                let commands = [crate::Command::Wire(ack.clone()), crate::Command::Wire(ack)];
                assert!(crate::settle_disconnect(
                    commands.into_iter(),
                    &mut queue,
                    &mut out
                ));
                let saved = queue.checkpoint(&out);
                if dispatched {
                    assert!(saved.is_none());
                } else {
                    assert!(!saved.unwrap().prefix_required);
                }
                assert_eq!(
                    rx.drain()
                        .filter(|e| matches!(e, crate::Event::Completed { .. }))
                        .count(),
                    dispatched as usize
                );
            }
        }
    }

    #[test]
    fn disconnect_saves_a_pending_pause_and_skips_the_confirmed_item() {
        let dir = tempfile::tempdir().unwrap();
        let item = dir.path().join("item");
        fs::write(&item, "a").unwrap();
        let mut out = Output::new(flume::bounded(32).0);
        let mut queue = Queue::default();
        queue.enqueue(vec![item.clone(), item], &out);
        let offer = read_one(&mut queue, &mut out);
        queue.answer(&json!({"t":"file.accept","id":offer["id"]}), &mut out);
        read_one(&mut queue, &mut out);
        read_one(&mut queue, &mut out);
        let commands = [
            crate::Command::Pause(true),
            crate::Command::Wire(json!({"t":"file.done","id":offer["id"],"ok":true})),
            crate::Command::Pause(false),
        ];
        assert!(crate::settle_disconnect(
            commands.into_iter(),
            &mut queue,
            &mut out
        ));
        let retry = queue.checkpoint(&out).unwrap();
        assert!(retry.paused);
        assert_eq!(retry.start, 1);
        let mut next = Queue::default();
        next.retry(retry, &out);
        assert!(next.source(&mut out).is_none());
        next.pause(false, &mut out);
        let second = read_one(&mut next, &mut out);
        assert_ne!(second["resumeId"], offer["resumeId"]);
        assert_eq!(second["count"], 1);
    }

    #[test]
    fn a_blocked_offer_waits_then_requires_manual_continue_after_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let item = dir.path().join("item");
        fs::write(&item, "abc").unwrap();
        let (events, rx) = flume::bounded(32);
        let mut output = Output::new(events);
        let mut q = Queue::default();
        q.enqueue(vec![item], &output);
        let offer = read_one(&mut q, &mut output);
        output.push(offer.clone());
        q.current.as_mut().unwrap().touched = Instant::now() - ANSWER;
        q.expire(&mut output);
        assert_eq!(q.state(), (true, false));
        assert_eq!(output.wire.pop_front().unwrap(), offer);
        q.expire(&mut output);
        assert!(output.wire.is_empty());
        rx.drain().for_each(drop);
        q.current.as_mut().unwrap().touched = Instant::now() - crate::NOTICE;
        q.expire(&mut output);
        q.expire(&mut output);
        assert_eq!(rx.len(), 1);
        q.current.as_mut().unwrap().touched = Instant::now() - ANSWER;
        q.expire(&mut output);
        assert_eq!(q.state(), (true, true));
        let stop = output.wire.pop_front().unwrap();
        assert_eq!(stop["stalled"], true);
        assert_eq!(stop["resumeId"], offer["resumeId"]);
        q.answer(&json!({"t":"file.accept","id":offer["id"]}), &mut output);
        assert!(q.source(&mut output).is_none());
        let mut next = Queue::default();
        next.retry(q.checkpoint(&output).unwrap(), &output);
        assert!(next.source(&mut output).is_none());
        next.pause(false, &mut output);
        let retry = read_one(&mut next, &mut output);
        assert_ne!(retry["id"], offer["id"]);
        assert_eq!(retry["cont"], offer["batch"]);
        assert_eq!(retry["resumeId"], offer["resumeId"]);
        next.answer(&json!({"t":"file.accept","id":retry["id"]}), &mut output);
        assert_eq!(read_one(&mut next, &mut output)["t"], "file.chunk");
        assert_eq!(read_one(&mut next, &mut output)["t"], "file.end");
        next.current.as_mut().unwrap().touched = Instant::now() - IDLE;
        next.expire(&mut output);
        assert_eq!(next.state(), (false, false));
        assert!(next.checkpoint(&output).is_none());
    }

    #[test]
    fn lost_save_ack_freezes_only_unoffered_files_for_manual_continue() {
        for reconnect in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let folder = root.path().join("dir");
            fs::create_dir(&folder).unwrap();
            for name in ["a", "b", "c"] {
                fs::write(folder.join(name), b"abc").unwrap();
            }
            let (events, rx) = flume::bounded(32);
            let mut out = Output::new(events);
            let mut q = Queue::default();
            q.enqueue(vec![folder.clone()], &out);
            let offer = read_one(&mut q, &mut out);
            q.answer(&json!({"t":"file.accept","id":offer["id"]}), &mut out);
            assert_eq!(read_one(&mut q, &mut out)["t"], "file.chunk");
            assert_eq!(read_one(&mut q, &mut out)["t"], "file.end");
            fs::write(folder.join("late"), b"never selected").unwrap();
            q.current.as_mut().unwrap().touched = Instant::now() - IDLE;
            q.expire(&mut out);
            assert_eq!(q.state(), (true, true));
            let pause = out.wire.pop_front().unwrap();
            assert_eq!(pause["stop"], true);
            assert_eq!(pause["pause"], true);
            assert_eq!(pause["id"], offer["id"]);
            assert!(q.source(&mut out).is_none());
            assert!(
                !rx.drain()
                    .any(|e| matches!(e, crate::Event::Completed { .. }))
            );
            if reconnect {
                let saved = q.checkpoint(&out).unwrap();
                assert!(saved.paused);
                assert_eq!(saved.start, 1);
                q = Queue::default();
                q.retry(saved, &out);
                assert!(q.source(&mut out).is_none());
            }
            q.pause(false, &mut out);
            let next = read_one(&mut q, &mut out);
            assert_eq!(next["cont"], offer["batch"]);
            assert_ne!(next["batch"], offer["batch"]);
            assert_ne!(next["id"], offer["id"]);
            assert_ne!(next["name"], offer["name"]);
            assert_ne!(next["name"], "late");
            assert_eq!(next["count"], 2);
            assert_eq!(next["index"], 0);
            assert_eq!(next["bytes"], 6);
            q.cancel(&mut out);
            assert!(q.checkpoint(&out).is_none());
        }
    }

    #[test]
    fn matching_late_batch_stop_revokes_the_queued_suffix() {
        for batch in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path();
            fs::write(dir.join("a"), b"").unwrap();
            fs::write(dir.join("b"), b"").unwrap();
            let mut out = Output::new(flume::bounded(16).0);
            let mut q = Queue::default();
            q.enqueue(vec![dir.to_owned()], &out);
            let offer = read_one(&mut q, &mut out);
            q.answer(&json!({"t":"file.accept","id":offer["id"]}), &mut out);
            assert_eq!(read_one(&mut q, &mut out)["t"], "file.end");
            q.current.as_mut().unwrap().touched = Instant::now() - IDLE;
            q.expire(&mut out);
            let mut stop = if batch {
                json!({"t":"files.done","batch":"wrong","ok":false})
            } else {
                json!({"t":"file.cancel","batch":"wrong","id":offer["id"]})
            };
            q.answer(&stop, &mut out);
            assert_eq!(q.state(), (true, true));
            stop["batch"] = offer["batch"].clone();
            assert!(q.owns(&stop));
            q.answer(&stop, &mut out);
            assert_eq!(q.state(), (false, false));
            assert!(q.checkpoint(&out).is_none());
        }
    }

    #[test]
    fn only_peer_stall_preserves_active_stream_for_manual_retry() {
        for stalled in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let item = dir.path().join("item");
            fs::write(&item, "abc").unwrap();
            let mut output = Output::new(flume::bounded(32).0);
            let mut q = Queue::default();
            q.enqueue(vec![item], &output);
            let offer = read_one(&mut q, &mut output);
            q.answer(&json!({"t":"file.accept","id":offer["id"]}), &mut output);
            q.answer(
                &json!({"t":"file.cancel","id":offer["id"],"batch":offer["batch"],
                "stalled":stalled,"resumeId":offer["resumeId"]}),
                &mut output,
            );
            assert_eq!(q.state(), (stalled, stalled));
            assert!(q.source(&mut output).is_none());
            assert!(output.wire.is_empty());
            assert_eq!(q.checkpoint(&output).is_some(), stalled);
        }
    }

    #[test]
    fn queued_batches_keep_order_identity_and_original_directory_selection() {
        for restart in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let selection = root.join("selection");
            fs::create_dir(&selection).unwrap();
            let item = selection.join("item");
            fs::write(&item, "old").unwrap();
            let last = root.join("last");
            fs::write(&last, "next").unwrap();
            let mut queue = Queue::default();
            let mut output = Output::new(flume::bounded(16).0);
            queue.enqueue(vec![last.clone()], &output);
            let first = read_one(&mut queue, &mut output);
            queue.enqueue(vec![selection.clone()], &output);
            queue.enqueue(vec![last], &output);
            for _ in 0..2 {
                let result = queue.preparing().unwrap().recv().unwrap();
                queue.prepared(Ok(result), &output);
            }
            assert_eq!(queue.planned_count(), 2);
            queue.answer(&json!({"t":"file.accept","id":first["id"]}), &mut output);
            assert_eq!(queue.live_retry().unwrap().queued.len(), 2);
            let mut store = crate::ResumeStore::default();
            store.save(
                store.clear(),
                "paired".to_owned(),
                queue.checkpoint(&output),
                None,
            );
            if restart {
                store.shutdown(root).unwrap();
                store = crate::ResumeStore::load(root).unwrap();
            }
            assert!(store.take("other").1.is_none());
            let mut next = Queue::default();
            next.retry(store.take("paired").1.unwrap(), &output);
            assert_eq!(next.state(), (true, restart));
            next.pause(false, &mut output);
            fs::write(selection.join("late"), "ignore").unwrap();
            fs::rename(&item, root.join("saved")).unwrap();
            fs::write(&item, "new").unwrap();
            let head = read_one(&mut next, &mut output);
            assert_eq!(head["cont"], first["batch"]);
            next.answer(&json!({"t":"file.refuse","id":head["id"]}), &mut output);
            let frozen = read_one(&mut next, &mut output);
            assert_eq!(frozen["name"], "item");
            assert_eq!(frozen["count"], 1);
            assert!(frozen.get("cont").is_none());
            next.answer(&json!({"t":"file.accept","id":frozen["id"]}), &mut output);
            assert_eq!(read_one(&mut next, &mut output)["t"], "file.cancel");
            let tail = read_one(&mut next, &mut output);
            assert_eq!(tail["name"], "last");
            next.cancel(&mut output);
            assert!(next.checkpoint(&output).is_none());
        }
    }

    #[test]
    fn paused_queue_cannot_extend_its_original_expiry() {
        let root = tempfile::tempdir().unwrap();
        let item = root.path().join("item");
        fs::write(&item, "original").unwrap();
        let mut queue = Queue::default();
        let mut output = Output::new(flume::bounded(16).0);
        queue.enqueue(vec![item.clone()], &output);
        read_one(&mut queue, &mut output);
        queue.enqueue(vec![item], &output);
        let result = queue.preparing().unwrap().recv().unwrap();
        queue.prepared(Ok(result), &output);
        queue.pause(true, &mut output);
        let mut retry = queue.checkpoint(&output).unwrap();
        retry.at = Some(Instant::now() - crate::resume::TTL);
        let mut next = Queue::default();
        next.retry(retry, &output);
        next.expire(&mut output);
        assert_eq!(next.state(), (false, false));
        assert!(next.checkpoint(&output).is_none());
    }

    #[test]
    fn batch_stop_crossing_an_ack_is_scoped_to_the_previous_id_and_batch() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("file");
        fs::write(&file, "hello").unwrap();
        let mut queue = Queue::default();
        let mut output = Output::new(flume::bounded(16).0);
        queue.enqueue(vec![file.clone(), file.clone()], &output);
        queue.enqueue(vec![file], &output);
        let first = read_one(&mut queue, &mut output);
        queue.answer(&json!({"t":"file.accept","id":first["id"]}), &mut output);
        assert_eq!(read_one(&mut queue, &mut output)["t"], "file.chunk");
        assert_eq!(read_one(&mut queue, &mut output)["t"], "file.end");
        queue.answer(
            &json!({"t":"file.done","id":first["id"],"ok":true}),
            &mut output,
        );
        let mut cancel = json!({"t":"file.cancel","id":first["id"],"batch":first["batch"]});
        assert!(!queue.owns(&cancel));
        cancel["stop"] = true.into();
        cancel["batch"] = "different".into();
        assert!(!queue.owns(&cancel));
        cancel["batch"] = first["batch"].clone();
        assert!(queue.owns(&cancel));
        queue.answer(&cancel, &mut output);
        let next = read_one(&mut queue, &mut output);
        assert_ne!(next["batch"], first["batch"]);
        assert_eq!(next["count"], 1);
        assert!(!queue.owns(&cancel));
    }

    #[test]
    fn pause_during_accept_holds_or_reoffers_without_reading_a_new_selection() {
        for hold in [true, false] {
            let mut queue = Queue::default();
            let mut output = Output::new(flume::bounded(16).0);
            let root = tempfile::tempdir().unwrap();
            let manifest = root.path().join("item");
            fs::write(&manifest, "pause test").unwrap();
            queue.enqueue(vec![manifest], &output);
            let offer = read_one(&mut queue, &mut output);
            queue.pause(true, &mut output);
            let mut reply = json!({"t":"file.accept", "id":offer["id"]});
            if hold {
                reply["hold"] = json!(1);
            }
            queue.answer(&reply, &mut output);
            assert!(queue.source(&mut output).is_none());
            let pause = output.wire.pop_front().unwrap();
            assert_eq!(pause["id"], offer["id"]);
            queue.pause(false, &mut output);
            if hold {
                assert_eq!(pause["t"], "file.hold");
                assert_eq!(pause["on"], true);
                let resume = output.wire.pop_front().unwrap();
                assert_eq!(resume["on"], false);
                assert_eq!(resume["id"], offer["id"]);
                let chunk = read_one(&mut queue, &mut output);
                assert_eq!(chunk["t"], "file.chunk");
                assert_eq!(chunk["id"], offer["id"]);
            } else {
                assert_eq!(pause["t"], "file.cancel");
                assert_eq!(pause["pause"], true);
                let resumed = read_one(&mut queue, &mut output);
                assert_eq!(resumed["cont"], offer["batch"]);
                assert_ne!(resumed["batch"], offer["batch"]);
                assert_ne!(resumed["id"], offer["id"]);
                assert_eq!(resumed["rel"], offer["rel"]);
            }
            queue.cancel(&mut output);
            assert_eq!(queue.state(), (false, false));
            assert!(queue.source(&mut output).is_none());
        }
    }
}

#[cfg(windows)]
#[test]
fn identical_windows_timestamps_cannot_authorize_a_replacement() {
    use std::os::windows::fs::FileTimesExt;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("item");
    fs::write(&path, b"original").unwrap();
    let meta = path.metadata().unwrap();
    let (tx, _rx) = flume::bounded::<()>(1);
    let plan = Plan::build(vec![path.clone()], &tx).unwrap();
    let source = &plan.files[0];
    fs::rename(&path, tmp.path().join("old")).unwrap();
    fs::write(&path, b"replaced").unwrap();
    let times = fs::FileTimes::new()
        .set_created(meta.created().unwrap())
        .set_modified(meta.modified().unwrap());
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(times)
        .unwrap();
    let replacement = paths::open_source(&source.path, source.size).unwrap();
    let meta = replacement.metadata().unwrap();
    assert_eq!(meta.modified().ok(), source.modified);
    assert_eq!(
        std::os::windows::fs::MetadataExt::creation_time(&meta),
        source.created
    );
    assert!(source.check_version(&replacement).is_err());
}
