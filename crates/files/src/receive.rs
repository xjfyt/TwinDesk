use crate::{
    Event, IDLE, MAX_FILES, MAX_SIZE, Output, Settings, identifier, paste, paths,
    resume::{MAX_LIVE_PREFIX, MAX_PREFIX, TTL},
};
use flume::Receiver;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use twindesk_core::transfer::{Frame, Incoming, Prefix};
use uuid::Uuid;

// mac/filesend offers the entire list before pumping accepted files. Keep
// these offers cheap: create a temporary file only on first chunk (or end
// for a zero-byte file). The v1 control channel normally pumps one at a time.
const MAX_OPEN: usize = 8;
const MAX_BATCHES: usize = 64;

struct Writing {
    target: PathBuf,
    sink: Incoming,
    touched: Instant,
    verifying: bool,
}

struct File {
    batch: Option<String>,
    root: Arc<PathBuf>,
    resume_id: Option<Uuid>,
    limit: u64,
    restart: Option<Mark>,
    capped: Option<Mark>,
    can_hold: bool,
    can_stall: bool,
    restored_at: Option<Instant>,
    notified: bool,
    held: bool,
    rel: PathBuf,
    size: u64,
    bytes: u64,
    progress: Instant,
    writing: Option<Writing>,
}

struct Batch {
    grant: Option<paste::Manifest>,
    root: Arc<PathBuf>,
    resumable: bool,
    cont: Option<String>,
    count: usize,
    indices: HashSet<usize>,
    finished: usize,
    saved: usize,
    last_step: Instant,
    last_id: Option<String>,
    tree: paths::Tree,
}

// Snapshot the running hash immediately before a chunk crosses a limit.
// No additional reads or hashing of the payload on the transfer hot path.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Mark {
    bytes: u64,
    digest: String,
}

impl Mark {
    fn limit(self, prefix: Prefix) -> Option<Prefix> {
        if self.bytes == 0 || self.bytes > prefix.bytes() || self.bytes > MAX_LIVE_PREFIX {
            return None;
        }
        Prefix::from_reader(prefix.into_reader(), self.bytes, self.digest).ok()
    }
}

impl File {
    fn before_chunk(&mut self, sink: &Incoming, len: u64) {
        if self.resume_id.is_none() || self.bytes == 0 {
            return;
        }
        let crosses = |limit| self.bytes <= limit && self.bytes + len > limit;
        if crosses(MAX_PREFIX) || crosses(self.limit) {
            let mark = Mark {
                bytes: self.bytes,
                digest: sink.interrupted().2,
            };
            if crosses(MAX_PREFIX) {
                self.restart = Some(mark.clone());
            }
            if crosses(self.limit) {
                self.capped = Some(mark);
            }
        }
    }

    fn checkpoint(&mut self) -> Option<Partial> {
        let token = self.resume_id?;
        let sink = self.writing.take()?.sink;
        let prefix = if self.bytes > self.limit {
            let mark = self.capped.take()?;
            let handle = sink.interrupted().1.try_clone().ok()?;
            identity(&handle)?;
            // checkpoint unlinks and rewinds before we discard the tail.
            let prefix = mark.limit(sink.checkpoint().ok()?)?;
            trim_staging(&handle, prefix.bytes())?;
            prefix
        } else {
            let prefix = sink.checkpoint().ok()?;
            if prefix.bytes() != self.bytes || self.bytes == 0 {
                return None;
            }
            prefix
        };
        Some(Partial {
            token,
            rel: self.rel.clone(),
            size: self.size,
            prefix,
            restart: self.restart.take(),
        })
    }
}

struct Partial {
    token: Uuid,
    rel: PathBuf,
    size: u64,
    prefix: Prefix,
    restart: Option<Mark>,
}

impl Partial {
    fn bounded(mut self, limit: u64) -> Option<Self> {
        if self.prefix.bytes() > limit {
            let restart = self.restart.take().filter(|p| p.bytes <= limit)?;
            self.prefix = restart.limit(self.prefix)?;
        }
        Some(self)
    }
}

pub(super) struct Parked {
    first: String,
    root: Arc<PathBuf>,
    tree: paths::Tree,
    partial: Option<Partial>,
    pub at: Instant,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Cached {
    first: String,
    root: Arc<PathBuf>,
    tree: paths::Tree,
    partial: Option<CachedPrefix>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedPrefix {
    token: Uuid,
    rel: PathBuf,
    size: u64,
    bytes: u64,
    digest: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Interrupted {
    cached: Cached,
    #[serde(default)]
    restart: Option<Mark>,
    temp: PathBuf,
    identity: (u64, u64),
}

#[cfg(unix)]
fn identity(file: &std::fs::File) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata().ok()?;
    (m.nlink() == 1).then_some((m.dev(), m.ino()))
}

#[cfg(windows)]
fn identity(file: &std::fs::File) -> Option<(u64, u64)> {
    windows_identity(file, false)
}

#[cfg(windows)]
fn windows_identity(file: &std::fs::File, removed: bool) -> Option<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the borrowed file holds the handle open and info is writable.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
        || !(info.nNumberOfLinks == 1 || removed && info.nNumberOfLinks == 0)
    {
        return None;
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    (index != 0).then_some((u64::from(info.dwVolumeSerialNumber), index))
}

fn trim_staging(mut handle: &std::fs::File, bytes: u64) -> Option<()> {
    // Don't truncate a still-named inode if the staging path was exchanged
    // between identity verification and removal. Windows deletes on close.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if handle.metadata().ok()?.nlink() != 0 {
            return None;
        }
    }
    #[cfg(windows)]
    windows_identity(handle, true)?;
    handle.set_len(bytes).ok()?;
    std::io::Seek::rewind(&mut handle).ok()
}

impl Interrupted {
    pub fn restore(self, at: Instant) -> Option<Parked> {
        let Cached {
            first,
            root,
            tree,
            partial,
        } = self.cached;
        let p = partial?;
        let nonce = self
            .temp
            .file_name()?
            .to_str()?
            .strip_prefix(".twindesk-receive-")?;
        if nonce.len() != 24
            || !nonce.bytes().all(|b| b.is_ascii_alphanumeric())
            || !root.is_absolute()
            || !tree.valid_cache(&root)
            || identifier(&json!(first)).is_none()
            || p.bytes == 0
            || p.bytes > MAX_LIVE_PREFIX
            || p.bytes > p.size
            || p.size > MAX_SIZE
        {
            return None;
        }
        paths::check_parent(&root, &self.temp).ok()?;
        let size = self.temp.symlink_metadata().ok()?.len();
        if size > p.size {
            return None;
        }
        let file = if size > MAX_LIVE_PREFIX {
            paths::open_staging(&self.temp, size)
        } else {
            paths::open_source(&self.temp, size)
        }
        .ok()?;
        if identity(&file)? != self.identity {
            return None;
        }
        std::fs::remove_file(&self.temp).ok()?;
        if size > MAX_LIVE_PREFIX {
            trim_staging(&file, p.bytes)?;
        }
        let prefix = Prefix::interrupted(file, p.bytes, p.digest).ok()?;
        Some(Parked {
            first,
            root,
            tree,
            at,
            partial: Some(Partial {
                token: p.token,
                rel: p.rel,
                size: p.size,
                prefix,
                restart: self.restart,
            }),
        })
    }
}

impl Parked {
    pub(super) fn into_cache(self) -> (Cached, Option<Prefix>) {
        let mut prefix = None;
        let partial = self.partial.and_then(|p| p.bounded(MAX_PREFIX)).map(|p| {
            let bytes = p.prefix.bytes();
            let digest = p.prefix.digest().to_owned();
            prefix = Some(p.prefix);
            CachedPrefix {
                token: p.token,
                rel: p.rel,
                size: p.size,
                bytes,
                digest,
            }
        });
        (
            Cached {
                first: self.first,
                root: self.root,
                tree: self.tree,
                partial,
            },
            prefix,
        )
    }
}

impl Cached {
    pub(super) fn restore(self, file: crate::resume::CachedFile, at: Instant) -> Option<Parked> {
        if !self.root.is_absolute()
            || !self.tree.valid_cache(&self.root)
            || identifier(&json!(self.first)).is_none()
        {
            return None;
        }
        let partial = if let Some(p) = self.partial {
            if p.bytes > MAX_PREFIX || p.bytes > p.size || p.size > MAX_SIZE {
                return None;
            }
            Some(Partial {
                token: p.token,
                rel: p.rel,
                size: p.size,
                restart: None,
                prefix: file.prefix(p.bytes, p.digest).ok()?,
            })
        } else {
            None
        };
        Some(Parked {
            first: self.first,
            root: self.root,
            tree: self.tree,
            partial,
            at,
        })
    }
}

pub(super) type Restored = std::io::Result<(Incoming, String)>;

struct Restoring {
    id: String,
    target: PathBuf,
    result: Receiver<Restored>,
    worker: thread::JoinHandle<()>,
}

impl Restoring {
    // Stop at the next block boundary and release the staging file before
    // attempting to remove any now-empty directories of the batch.
    fn cancel(self) {
        drop(self.result);
        let _ = self.worker.join();
    }
}

enum Stop {
    Local,
    Peer,
    Pause,
}

impl Batch {
    fn report(&self, key: &str, output: &mut Output) {
        output.push(json!({
            "t":"files.done", "batch":key, "ok":self.saved == self.count, "files":self.saved
        }));
        if self.count > 1 {
            output.status(format!("本批已接收 {} / {} 个文件", self.saved, self.count));
        }
    }
}

#[derive(Default)]
pub(super) struct Queue {
    root: Option<Arc<PathBuf>>,
    pub parked: Option<Parked>,
    restoring: Option<Restoring>,
    files: HashMap<String, File>,
    batches: HashMap<String, Batch>,
    // JS pauses end the old batch. Keep only directory mappings, never
    // temporary files or grants, and only within this connection and root.
    kept: VecDeque<(String, paths::Tree)>,
    // Completed traffic must not evict the cancellation history.
    stopped: crate::RecentBatches,
    finished: crate::RecentBatches,
    reserved: HashSet<PathBuf>,
    activity: Option<Instant>,
}

impl Drop for Queue {
    fn drop(&mut self) {
        // Temp files must go before attempting to remove empty directories.
        self.files.clear();
        if let Some(r) = self.restoring.take() {
            r.cancel();
        }
        for b in self.batches.values() {
            b.tree.cleanup(&b.root);
        }
    }
}

impl Queue {
    pub fn restored_at(&self, id: &str) -> Option<Instant> {
        self.files.get(id)?.restored_at
    }

    pub fn live_progress(&self, id: &str) -> Option<u64> {
        let file = self.files.get(id)?;
        file.writing.as_ref()?;
        Some(file.capped.as_ref().map_or(file.bytes, |mark| mark.bytes))
    }

    pub fn interrupted(&self) -> Option<(String, u64, Interrupted)> {
        let (id, file) = self
            .files
            .iter()
            .find(|(_, f)| f.resume_id.is_some() && f.writing.is_some() && f.bytes > 0)?;
        let key = file.batch.as_ref()?;
        let batch = self.batches.get(key)?;
        let (temp, handle, digest) = file.writing.as_ref()?.sink.interrupted();
        let mark = file.capped.clone().unwrap_or(Mark {
            bytes: file.bytes,
            digest,
        });
        Some((
            id.clone(),
            file.bytes,
            Interrupted {
                cached: Cached {
                    first: batch.cont.clone().unwrap_or_else(|| key.clone()),
                    root: file.root.clone(),
                    tree: batch.tree.clone(),
                    partial: Some(CachedPrefix {
                        token: file.resume_id?,
                        rel: file.rel.clone(),
                        size: file.size,
                        bytes: mark.bytes,
                        digest: mark.digest,
                    }),
                },
                restart: file.restart.clone(),
                temp: temp.to_owned(),
                identity: identity(handle)?,
            },
        ))
    }

    pub fn active(&self) -> bool {
        !self.files.is_empty()
    }

    // A verified rebuild may already be ready at the instant the link
    // drops. Retain it without an accept, progress event or publication.
    pub fn park_restored(&mut self, result: Restored) {
        let Some(r) = self.restoring.take() else {
            return;
        };
        if let Ok((sink, _)) = result
            && let Some(file) = self.files.get_mut(&r.id)
        {
            file.writing = Some(Writing {
                target: r.target,
                sink,
                touched: Instant::now(),
                verifying: true,
            });
        }
    }

    // Our ordinary sender has one unacknowledged file at a time. Keep at
    // most one anonymous prefix plus the nonempty folders of that batch.
    pub fn checkpoint(&mut self) -> Option<Parked> {
        if let Some(r) = &self.restoring
            && let Ok(result) = r.result.try_recv()
        {
            self.park_restored(result);
        }
        if let Some(r) = self.restoring.take() {
            r.cancel();
        }
        let active = self
            .files
            .values_mut()
            .find(|f| f.resume_id.is_some() && f.writing.is_some());
        let at = active
            .as_ref()
            .and_then(|f| f.restored_at)
            .unwrap_or_else(Instant::now);
        let (key, partial) = if let Some(f) = active {
            let partial = f.checkpoint();
            (f.batch.clone()?, partial)
        } else if let Some((key, _)) = self
            .batches
            .iter()
            .filter(|(_, b)| b.resumable && b.tree.dir_count() > 0)
            .max_by_key(|(_, b)| b.last_step)
        {
            (key.clone(), None)
        } else {
            return self.parked.take().filter(|p| p.at.elapsed() < TTL);
        };
        self.files.clear();
        let mut b = self.batches.remove(&key)?;
        b.tree.suspend(&b.root);
        if partial.is_none() && b.tree.dir_count() == 0 {
            return None;
        }
        Some(Parked {
            first: b.cont.unwrap_or(key),
            root: b.root,
            tree: b.tree,
            partial,
            at,
        })
    }

    fn resume_prefix(&mut self, m: &Value, file: &mut File) -> Option<Prefix> {
        let token = file.resume_id?;
        let batch = self.batches.get_mut(file.batch.as_ref()?)?;
        let first = identifier(&m["cont"])?;
        if batch.indices.len() != 1 {
            return None;
        }
        // A late request for another file in this batch must not
        // consume the matching file's checkpoint.
        let parked = self.parked.take_if(|p| {
            p.first == first
                && p.root == file.root
                && p.at.elapsed() < TTL
                && p.partial
                    .as_ref()
                    .is_none_or(|f| f.token == token && f.rel == file.rel && f.size == file.size)
        })?;
        batch.tree = parked.tree;
        let partial = parked.partial?.bounded(file.limit)?;
        file.restored_at = Some(parked.at);
        file.restart = partial.restart;
        Some(partial.prefix)
    }

    pub fn restoring(&self) -> Option<&Receiver<Restored>> {
        self.restoring.as_ref().map(|r| &r.result)
    }

    // Reconstructing and hashing a prefix can take time. Keep handling
    // cancellation and the opposite direction while waiting to accept.
    fn restore(&mut self, id: &str, file: &mut File, prefix: Prefix) -> anyhow::Result<()> {
        let Writing { target, sink, .. } = self.begin(id, file)?;
        let (tx, result) = flume::bounded(1);
        file.bytes = prefix.bytes();
        let worker = thread::Builder::new()
            .name("file-restore".into())
            .spawn(move || {
                let r = sink.restore(prefix, || !tx.is_disconnected());
                let _ = tx.send(r);
            })
            .inspect_err(|_| {
                self.reserved.remove(&target);
            })?;
        self.restoring = Some(Restoring {
            id: id.to_owned(),
            target,
            result,
            worker,
        });
        Ok(())
    }

    pub fn restored(&mut self, result: Result<Restored, flume::RecvError>, output: &mut Output) {
        let Some(Restoring { id, target, .. }) = self.restoring.take() else {
            return;
        };
        let file = self.files.get_mut(&id).unwrap();
        file.notified = false;
        file.progress = Instant::now();
        let Ok(Ok((sink, digest))) = result else {
            self.reserved.remove(&target);
            // Drop the entire corrupt prefix. A fresh accept with no
            // offset lets the sender revalidate and stream from byte zero.
            // A sender with an ambiguous final ACK still refuses this.
            file.bytes = 0;
            file.restored_at = None;
            file.restart = None;
            self.activity = Some(Instant::now());
            let mut accept = json!({"t":"file.accept","id":id});
            if file.can_hold {
                accept["hold"] = json!(1);
            }
            output.push(accept);
            return output.status("断点校验失败，已请求从头传输");
        };
        let now = Instant::now();
        file.writing = Some(Writing {
            target,
            sink,
            touched: now,
            verifying: true,
        });
        self.activity = Some(now);
        let mut accept = json!({
            "t":"file.accept", "id":id, "resumeId":file.resume_id.unwrap().to_string(),
            "offset":file.bytes, "prefixSha256":digest
        });
        if file.can_hold {
            accept["hold"] = json!(1);
        }
        output.progress(&file.rel.to_string_lossy(), true, file.bytes, file.size);
        output.push(accept);
    }

    pub fn offer(
        &mut self,
        m: &Value,
        settings: &Settings,
        clipboard: &mut paste::Clipboard,
        output: &mut Output,
    ) {
        let Some(id) = identifier(&m["id"]) else {
            return;
        };
        if self.files.contains_key(id) {
            // Never let a second offer replace an existing sink.
            return;
        }
        let is_batch = m["drop"] == "send" || m["drop"] == "paste";
        let batch = is_batch.then(|| identifier(&m["batch"])).flatten();
        let grant = batch.and_then(|key| clipboard.take_grant(key));
        // Late offers must not restart a cancelled or completed batch.
        if batch.is_some_and(|key| {
            !self.batches.contains_key(key)
                && (self.stopped.contains(key) || self.finished.contains(key))
        }) {
            output.push(json!({"t":"file.refuse", "id":id, "why":"not_allowed"}));
            return;
        }
        let result = if self.files.len() + output.completed.len() >= MAX_FILES {
            Err("busy")
        } else {
            self.prepare(m, settings, is_batch, batch, grant)
        };
        match result {
            Ok(mut file) => {
                if let Some(prefix) = self.resume_prefix(m, &mut file) {
                    if self.restore(id, &mut file, prefix).is_err() {
                        output.push(json!({"t":"file.refuse","id":id,"why":"busy"}));
                        self.step(id, batch, false, output);
                        return output.status("无法准备续传文件");
                    }
                    self.files.insert(id.to_owned(), file);
                    self.activity = Some(Instant::now());
                    return;
                }
                let mut accept = json!({"t":"file.accept", "id":id});
                if file.can_hold {
                    accept["hold"] = json!(1);
                }
                self.files.insert(id.to_owned(), file);
                self.activity = Some(Instant::now());
                output.push(accept);
            }
            Err(why) => {
                output.push(json!({"t":"file.refuse", "id":id, "why":why}));
                // The original Mac sender clears batch UI on files.done,
                // including when its first offer was refused.
                if let Some(key) = batch {
                    if self.batches.contains_key(key) {
                        self.stop_batch(key, Stop::Local, output);
                    } else {
                        self.stopped.remember(key);
                        output.push(json!({"t":"files.done","batch":key,"ok":false,"files":0}));
                    }
                }
                let text = match why {
                    "not_allowed" if !settings.receive => "已关闭文件接收",
                    "not_allowed" => "无法接收文件，请检查接收目录或传输类型",
                    "too_big" => "文件大小无效或超过 16 TiB",
                    "busy" => "文件接收队列已满",
                    _ => "文件名、路径或批次信息无效",
                };
                output.status(text);
            }
        }
    }

    fn prepare(
        &mut self,
        m: &Value,
        settings: &Settings,
        is_batch: bool,
        batch: Option<&str>,
        grant: Option<paste::Manifest>,
    ) -> Result<File, &'static str> {
        // Android mesh offers with a destination are intended for another
        // device. This endpoint cannot route them and must not save locally.
        if !settings.receive
            || m.get("to").is_some_and(|to| to != "")
            || !(is_batch || m.get("drop").is_none() || m["drop"] == "point")
        {
            return Err("not_allowed");
        }
        let size = m["size"]
            .as_u64()
            .filter(|&n| n <= MAX_SIZE)
            .ok_or("too_big")?;
        let name = m["name"].as_str().ok_or("bad_message")?;
        if name.contains('/') || paths::relative(name).is_none() {
            return Err("bad_message");
        }
        let rel = match m.get("rel") {
            Some(v) if is_batch => v.as_str().ok_or("bad_message")?,
            Some(_) => return Err("bad_message"),
            None => name,
        };
        let rel = paths::relative(rel).ok_or("bad_message")?;
        if rel.file_name() != Some(name.as_ref()) {
            return Err("bad_message");
        }
        let resume_id = if m["drop"] == "send" {
            identifier(&m["resumeId"]).and_then(|s| Uuid::parse_str(s).ok())
        } else {
            None
        };
        let root = if let Some(root) = batch.and_then(|key| self.batches.get(key)).map(|b| &b.root)
        {
            root.clone()
        } else if let Some(root) = grant.as_ref().and_then(|g| g.directory.as_ref()) {
            paths::check_root(root).map_err(|_| "not_allowed")?;
            Arc::new(root.clone())
        } else {
            if self.root.is_none() {
                self.root = Some(Arc::new(
                    paths::root(&settings.directory).map_err(|_| "not_allowed")?,
                ));
            }
            self.root.clone().unwrap()
        };
        if is_batch {
            let key = batch.ok_or("bad_message")?;
            let pasting = m["drop"] == "paste";
            let manifest = self
                .batches
                .get(key)
                .and_then(|b| b.grant.as_ref())
                .or(grant.as_ref());
            if pasting != manifest.is_some()
                || pasting && !settings.paste
                || manifest.is_some_and(|g| !g.matches(m))
                || grant.is_some() && self.batches.contains_key(key)
            {
                return Err("not_allowed");
            }
            let count = m["count"]
                .as_u64()
                .filter(|n| (1..=MAX_FILES as u64).contains(n))
                .ok_or("bad_message")? as usize;
            if !self.batches.contains_key(key) && self.batches.len() >= MAX_BATCHES {
                return Err("busy");
            }
            let b = self.batches.entry(key.to_owned()).or_insert_with(|| {
                let kept = if pasting {
                    None
                } else {
                    identifier(&m["cont"])
                        .and_then(|id| self.kept.iter().position(|(k, _)| k == id))
                        .and_then(|i| self.kept.remove(i))
                };
                let (cont, tree) = kept.map(|(id, tree)| (Some(id), tree)).unwrap_or_default();
                Batch {
                    grant,
                    root: root.clone(),
                    resumable: resume_id.is_some(),
                    cont: cont.or_else(|| {
                        resume_id.and_then(|_| identifier(&m["cont"]).map(str::to_owned))
                    }),
                    count,
                    indices: HashSet::new(),
                    finished: 0,
                    saved: 0,
                    last_step: Instant::now(),
                    last_id: None,
                    tree,
                }
            });
            let index = match m.get("index") {
                Some(v) => v
                    .as_u64()
                    .filter(|&n| n < count as u64)
                    .ok_or("bad_message")? as usize,
                None => b.indices.len(),
            };
            if count != b.count || b.indices.len() == count || !b.indices.insert(index) {
                return Err("bad_message");
            }
        }
        Ok(File {
            batch: batch.map(str::to_owned),
            root,
            resume_id,
            // An older sender explicitly rejects offsets beyond 512 MiB.
            limit: if m["resumeLimit"]
                .as_u64()
                .is_some_and(|n| n >= MAX_LIVE_PREFIX)
            {
                MAX_LIVE_PREFIX
            } else {
                MAX_PREFIX
            },
            restart: None,
            capped: None,
            can_hold: m["drop"] == "send" && m["hold"] == 1,
            can_stall: resume_id.is_some() && m["stall"] == 1,
            restored_at: None,
            notified: false,
            held: false,
            rel,
            size,
            bytes: 0,
            progress: Instant::now(),
            writing: None,
        })
    }

    pub fn hold(&mut self, m: &Value, output: &Output) {
        let (Some(id), Some(on)) = (identifier(&m["id"]), m["on"].as_bool()) else {
            return;
        };
        let Some(file) = self.files.get_mut(id) else {
            return;
        };
        if !file.can_hold || file.held == on {
            return;
        }
        file.held = on;
        let now = Instant::now();
        file.progress = now;
        file.notified = false;
        self.activity = Some(now);
        if let Some(w) = &mut file.writing {
            w.touched = now;
        }
        output.status(if on {
            "对方已暂停发送"
        } else {
            "对方已继续发送"
        });
    }

    fn begin(&mut self, id: &str, file: &File) -> anyhow::Result<Writing> {
        if self.reserved.len() >= MAX_OPEN {
            anyhow::bail!("并行接收的文件过多");
        }
        let mut single = paths::Tree::default();
        let tree = match &file.batch {
            Some(key) => &mut self.batches.get_mut(key).unwrap().tree,
            None => &mut single,
        };
        let target = tree.target(&file.root, &file.rel, &self.reserved)?;
        let sink = Incoming::start(id.to_owned(), file.size, target.clone())?;
        self.reserved.insert(target.clone());
        Ok(Writing {
            target,
            sink,
            touched: Instant::now(),
            verifying: false,
        })
    }

    pub fn data(&mut self, message: Value, output: &mut Output) {
        let Some(id) = identifier(&message["id"]) else {
            return;
        };
        if self.restoring.as_ref().is_some_and(|r| r.id == id) {
            let batch = self.remove(id);
            self.step(id, batch.as_deref(), false, output);
            return output.push(json!({"t":"file.cancel","id":id}));
        }
        let Some((id, mut file)) = self.files.remove_entry(id) else {
            return;
        };
        // In-order v1 transport: a peer must release the hold before data.
        if file.held {
            if let Some(w) = file.writing.take() {
                self.reserved.remove(&w.target);
            }
            self.fail(&id, &file, "暂停期间收到文件数据", output);
            return;
        }
        let writing = match file.writing.take() {
            Some(w) => w,
            None => match self.begin(&id, &file) {
                Ok(w) => {
                    output.progress(&file.rel.to_string_lossy(), true, 0, file.size);
                    w
                }
                Err(_) => {
                    self.fail(&id, &file, "无法创建接收文件", output);
                    return;
                }
            },
        };
        let Writing { target, sink, .. } = writing;
        let mut bytes = 0;
        let mut renamed = None;
        let mut receipt = None;
        let result = serde_json::from_value::<Frame>(message)
            .ok()
            .and_then(|frame| {
                match &frame {
                    Frame::Chunk { data, .. } => {
                        bytes = crate::decoded_len(data);
                        file.before_chunk(&sink, bytes);
                    }
                    Frame::End { .. } => paths::check_parent(&file.root, &target).ok()?,
                }
                sink.receive_with_receipt(
                    frame,
                    || {
                        let candidate = paths::available_sibling(
                            &file.root,
                            &target,
                            &file.rel,
                            &self.reserved,
                        )?;
                        renamed = Some(candidate.clone());
                        Ok(Some(candidate))
                    },
                    |path, handle| {
                        // Clipboard and paste grants have their own lifetime.
                        if !file.batch.as_ref().is_some_and(|key| {
                            self.batches
                                .get(key)
                                .is_some_and(|batch| batch.grant.is_some())
                        }) {
                            receipt = crate::SavedFile::capture(path, handle);
                        }
                    },
                )
                .ok()
            });
        let now = Instant::now();
        self.activity = Some(now);
        match result {
            Some(Some(sink)) => {
                file.notified = false;
                file.restored_at = None;
                file.bytes += bytes;
                if file.progress.elapsed() >= Duration::from_millis(100) || file.bytes == file.size
                {
                    output.progress(&file.rel.to_string_lossy(), true, file.bytes, file.size);
                    file.progress = now;
                }
                file.writing = Some(Writing {
                    target,
                    sink,
                    touched: now,
                    verifying: false,
                });
                self.files.insert(id, file);
            }
            Some(None) => {
                self.reserved.remove(&target);
                let target = renamed.unwrap_or(target);
                output.push(json!({"t":"file.done","id":id,"ok":true}));
                let saved = target
                    .strip_prefix(file.root.as_path())
                    .unwrap_or(&file.rel);
                output.complete(saved.to_string_lossy().into_owned(), true, file.size);
                let staged = file
                    .batch
                    .as_ref()
                    .and_then(|key| self.batches.get_mut(key))
                    .and_then(|b| b.grant.as_mut())
                    .is_some_and(|grant| grant.committed(&target));
                if !staged {
                    output
                        .completed
                        .push_back(Event::Done(target, file.batch.clone(), receipt));
                }
                self.step(&id, file.batch.as_deref(), true, output);
            }
            None => {
                self.reserved.remove(&target);
                self.fail(&id, &file, "文件校验或保存失败", output);
            }
        }
    }

    fn fail(&mut self, id: &str, file: &File, reason: &str, output: &mut Output) {
        output.push(json!({"t":"file.done","id":id,"ok":false,"error":reason}));
        output.status(format!("{reason}：{}", file.rel.display()));
        self.step(id, file.batch.as_deref(), false, output);
    }

    fn step(&mut self, id: &str, batch: Option<&str>, ok: bool, output: &mut Output) {
        let Some(key) = batch else { return };
        let Some(b) = self.batches.get_mut(key) else {
            return;
        };
        // The OS clipboard and frontmost-app handoffs require every verified
        // path. Retire the grant on the first failure without waiting for a
        // peer cancellation or accepting later files into an unusable stage.
        if !ok && b.grant.as_ref().is_some_and(paste::Manifest::requires_all) {
            self.stop_batch(key, Stop::Local, output);
            return;
        }
        b.finished += 1;
        b.last_step = Instant::now();
        b.last_id = Some(id.to_owned());
        if ok {
            b.saved += 1;
        }
        if b.finished == b.count {
            let b = self.batches.remove(key).unwrap();
            self.finished.remember(key);
            b.report(key, output);
            if b.saved < b.count {
                b.tree.cleanup(&b.root);
            } else if let Some(grant) = b.grant {
                grant.finish();
            }
        }
    }

    fn remove(&mut self, id: &str) -> Option<String> {
        let file = self.files.remove(id)?;
        if let Some(r) = self.restoring.take_if(|r| r.id == id) {
            self.reserved.remove(&r.target);
            r.cancel();
        }
        if let Some(w) = file.writing {
            self.reserved.remove(&w.target);
        }
        file.batch
    }

    fn stop_batch(&mut self, key: &str, stop: Stop, output: &mut Output) {
        let Some(mut b) = self.batches.remove(key) else {
            return;
        };
        let report = matches!(stop, Stop::Local);
        self.stopped.remember(key);
        let ids: HashSet<_> = self
            .files
            .iter()
            .filter(|(_, f)| f.batch.as_deref() == Some(key))
            .map(|(id, _)| id.clone())
            .collect();
        output
            .wire
            .retain(|m| m["t"] != "file.accept" || !ids.contains(m["id"].as_str().unwrap_or("")));
        for id in ids {
            self.remove(&id);
            if report {
                output.push(json!({"t":"file.cancel", "id":id}));
            }
        }
        if report {
            b.report(key, output);
        }
        if matches!(stop, Stop::Pause) && b.grant.is_none() {
            b.tree.suspend(&b.root);
            if b.tree.dir_count() > 0 {
                let first = b.cont.unwrap_or_else(|| key.to_owned());
                self.kept.push_back((first, b.tree));
                while self.kept.len() > MAX_BATCHES
                    || self
                        .kept
                        .iter()
                        .map(|(_, tree)| tree.dir_count())
                        .sum::<usize>()
                        > MAX_FILES
                {
                    self.kept.pop_front();
                }
            }
        } else {
            b.tree.cleanup(&b.root);
        }
    }

    pub fn revoke_paste(&mut self, id: Option<&str>, output: &mut Output) {
        let keys: Vec<_> = self
            .batches
            .iter()
            .filter(|(key, b)| b.grant.is_some() && id.is_none_or(|id| *key == id))
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            self.stop_batch(&key, Stop::Local, output);
            output.status("已停止接收剪贴板文件");
        }
    }

    // Keep just this stalled ordinary file. Other receives, clipboard
    // grants and an unrelated existing checkpoint must remain untouched.
    fn stall(&mut self, id: &str, remote: Option<&Value>, output: &mut Output) -> bool {
        let Some(file) = self.files.get_mut(id).filter(|f| f.can_stall) else {
            return false;
        };
        let (Some(token), Some(key)) = (file.resume_id, file.batch.clone()) else {
            return false;
        };
        if self.parked.is_some()
            || self
                .batches
                .get(&key)
                .is_none_or(|b| b.grant.is_some() || b.indices.len() != b.finished + 1)
            || remote.is_some_and(|m| m["batch"] != key || m["resumeId"] != token.to_string())
        {
            return false;
        }
        if let Some(w) = &file.writing {
            self.reserved.remove(&w.target);
        }
        let at = file.restored_at.unwrap_or_else(Instant::now);
        let partial = file.checkpoint();
        self.remove(id);
        output
            .wire
            .retain(|m| m["t"] != "file.accept" || m["id"] != id);
        let mut batch = self.batches.remove(&key).unwrap();
        self.stopped.remember(&key);
        if remote.is_none() {
            output.push(json!({"t":"file.cancel", "id":id, "batch":key,
                "stalled":true, "resumeId":token.to_string()}));
        }
        batch.tree.suspend(&batch.root);
        output.status(if partial.is_some() {
            "文件接收停滞，已保留断点，等待对方继续发送"
        } else {
            "文件接收停滞，等待对方重新发起"
        });
        if partial.is_some() || batch.tree.dir_count() > 0 {
            self.parked = Some(Parked {
                first: batch.cont.unwrap_or(key),
                root: batch.root,
                tree: batch.tree,
                partial,
                at,
            });
        }
        true
    }

    pub fn abort(&mut self, m: &Value, output: &mut Output) {
        let Some(id) = identifier(&m["id"]) else {
            return;
        };
        // A local cancel can cross the last file.done between two offers.
        // Unlike a v1 per-file read error, stop explicitly ends the batch.
        if m["stop"] == true
            && let Some(key) = identifier(&m["batch"])
            && (self.files.get(id).and_then(|f| f.batch.as_deref()) == Some(key)
                || self.batches.get(key).and_then(|b| b.last_id.as_deref()) == Some(id))
        {
            // The sender timed out after dispatching file.end. It will not
            // replay this file. Preserve nonempty directories for the tail
            // only if this ordinary batch is already between offers.
            if m["pause"] == true
                && self.batches.get(key).is_some_and(|b| {
                    b.resumable && b.grant.is_none() && b.indices.len() == b.finished
                })
            {
                self.stop_batch(key, Stop::Pause, output);
                output.status("对方已暂停发送");
            } else {
                self.stop_batch(key, Stop::Peer, output);
                output.status("对方已取消发送");
            }
            return;
        }
        if !self.files.contains_key(id) {
            return;
        }
        if m["pause"] == true && m["stalled"] == true && self.stall(id, Some(m), output) {
            return;
        }
        output
            .wire
            .retain(|msg| msg["t"] != "file.accept" || msg["id"] != id);
        let batch = self.remove(id);
        if let Some(key) = batch.as_deref().filter(|_| m["pause"] == true) {
            self.stop_batch(key, Stop::Pause, output);
            output.status("对方已暂停发送");
        } else {
            self.step(id, batch.as_deref(), false, output);
            output.status("对方已取消发送");
        }
    }

    pub fn cancel_prefix(&mut self, m: &Value) {
        self.parked.take_if(|p| {
            m["cont"] == p.first
                && p.partial
                    .as_ref()
                    .is_some_and(|f| m["id"] == f.token.to_string())
        });
    }

    pub fn cancel(&mut self, output: &mut Output) {
        if let Some(p) = &self.parked
            && let Some(f) = &p.partial
        {
            output.cancel_prefix(&p.first, f.token);
        }
        output.wire.retain(|m| m["t"] != "file.accept");
        for id in self.files.keys() {
            output.push(json!({"t":"file.cancel", "id":id}));
        }
        let mut previous = std::mem::take(self);
        self.stopped = std::mem::take(&mut previous.stopped);
        self.finished = std::mem::take(&mut previous.finished);
        for (key, b) in &previous.batches {
            self.stopped.remember(key);
            b.report(key, output);
        }
        if !previous.files.is_empty() || !previous.batches.is_empty() {
            output.status("已停止文件接收");
        }
    }

    pub fn expire(&mut self, output: &mut Output) {
        self.parked.take_if(|p| p.at.elapsed() >= TTL);
        // Pending Mac offers can wait behind a large file for hours. Apply
        // individual deadlines only once the first chunk has arrived.
        if self.files.is_empty() && self.batches.is_empty() {
            return;
        }
        let idle = self.activity.is_some_and(|at| at.elapsed() >= IDLE);
        let mut batches = HashSet::new();
        for (key, b) in &self.batches {
            // Leave time for an ordinary sender's matching stop/pause at
            // IDLE before retiring a batch that lost its last file.done.
            let deadline = if b.resumable {
                IDLE + Duration::from_secs(15)
            } else {
                IDLE
            };
            if b.indices.len() == b.finished && b.last_step.elapsed() >= deadline {
                batches.insert(key.clone());
            }
        }
        let waiting: HashSet<_> = output
            .wire
            .iter()
            .filter(|m| m["t"] == "file.accept")
            .filter_map(|m| m["id"].as_str())
            .collect();
        let mut expired = Vec::new();
        for (id, file) in &mut self.files {
            if file.held {
                continue;
            }
            if waiting.contains(id.as_str()) {
                file.progress = Instant::now();
                if let Some(w) = &mut file.writing {
                    w.touched = file.progress;
                }
                self.activity = Some(file.progress);
                continue;
            }
            let restoring = self.restoring.as_ref().is_some_and(|r| r.id == *id);
            let verifying = restoring || file.writing.as_ref().is_some_and(|w| w.verifying);
            let elapsed = file
                .writing
                .as_ref()
                .map_or(file.progress, |w| w.touched)
                .elapsed();
            let timed_out = if verifying {
                elapsed >= crate::VERIFY_IDLE
            } else if file.writing.is_some() || file.can_stall {
                elapsed >= IDLE
            } else {
                idle
            };
            if timed_out {
                expired.push(id.clone());
            } else if file.can_stall && elapsed >= crate::NOTICE && !file.notified {
                file.notified = true;
                output.status(if verifying {
                    "正在核验文件断点，请稍候"
                } else {
                    "文件接收暂无新数据，正在等待对方"
                });
            }
        }
        for id in expired {
            if self.stall(&id, None, output) {
                continue;
            }
            if let Some(key) = &self.files[&id].batch {
                batches.insert(key.clone());
            } else {
                self.remove(&id);
                output.push(json!({"t":"file.cancel", "id":id}));
                output.status("文件接收超时");
            }
        }
        for key in batches {
            self.stop_batch(&key, Stop::Local, output);
            output.status("文件接收超时");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_sessions_publish_same_name_without_losing_a_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings {
            directory: dir.path().to_owned(),
            receive: true,
            send: false,
            copy: false,
            paste: false,
            auto_copy: false,
            auto_paste: false,
        };
        let mut sessions = [Queue::default(), Queue::default(), Queue::default()];
        let mut output = Output::new(flume::bounded(64).0);
        for q in &mut sessions {
            q.offer(
                &json!({"t":"file.offer", "id":"one", "batch":"batch",
                    "name":"note.txt", "size":3, "drop":"send", "count":1}),
                &settings,
                &mut paste::Clipboard::default(),
                &mut output,
            );
            q.data(
                json!({"t":"file.chunk","id":"one","seq":0,"data":"YWJj"}),
                &mut output,
            );
            assert_eq!(q.reserved.len(), 1);
        }
        std::fs::write(dir.path().join("note.txt"), "local").unwrap();
        for (index, q) in sessions.iter_mut().enumerate() {
            q.data(
                json!({"t":"file.end","id":"one",
                "sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}),
                &mut output,
            );
            assert!(
                matches!(output.completed.pop_front(), Some(Event::Completed { name, received: true, bytes: 3 }) if name == format!("note {}.txt", index + 2))
            );
            let Some(Event::Done(path, _, Some(receipt))) = output.completed.pop_front() else {
                panic!("missing receipt")
            };
            assert_eq!(
                path.file_name().unwrap().to_str().unwrap(),
                format!("note {}.txt", index + 2)
            );
            assert_eq!(receipt.path(), path);
            assert!(receipt.unchanged() && receipt.same(&receipt.clone()));
            assert_eq!(std::fs::read(path).unwrap(), b"abc");
            assert!(q.reserved.is_empty());
        }
        assert_eq!(
            std::fs::read(dir.path().join("note.txt")).unwrap(),
            b"local"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 4);
    }

    #[test]
    fn stalled_receive_resumes_from_verified_bytes_only_after_a_new_offer() {
        for remote in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let settings = Settings {
                directory: dir.path().to_owned(),
                receive: true,
                send: false,
                copy: false,
                paste: false,
                auto_copy: false,
                auto_paste: false,
            };
            let mut q = Queue::default();
            let mut output = Output::new(flume::bounded(32).0);
            let mut clip = paste::Clipboard::default();
            let mut offer = json!({"t":"file.offer", "id":"first", "batch":"batch",
                "name":"item", "size":6, "drop":"send", "count":1, "hold":1, "stall":1,
                "resumeId":Uuid::new_v4().to_string()});
            q.offer(&offer, &settings, &mut clip, &mut output);
            q.files.get_mut("first").unwrap().progress = Instant::now() - IDLE;
            q.expire(&mut output);
            assert_eq!(output.wire.pop_front().unwrap()["t"], "file.accept");
            q.data(
                json!({"t":"file.chunk","id":"first","seq":0,"data":"YWJj"}),
                &mut output,
            );
            q.hold(&json!({"id":"first","on":true}), &output);
            q.files
                .get_mut("first")
                .unwrap()
                .writing
                .as_mut()
                .unwrap()
                .touched = Instant::now() - IDLE;
            q.expire(&mut output);
            assert!(q.active());
            q.hold(&json!({"id":"first","on":false}), &output);
            if remote {
                q.abort(
                    &json!({"t":"file.cancel","id":"first","batch":"batch","stalled":true,
                    "pause":true,"resumeId":offer["resumeId"]}),
                    &mut output,
                );
            } else {
                q.files
                    .get_mut("first")
                    .unwrap()
                    .writing
                    .as_mut()
                    .unwrap()
                    .touched = Instant::now() - IDLE;
                q.expire(&mut output);
                let stop = output.wire.pop_front().unwrap();
                assert_eq!(stop["stalled"], true);
                assert_eq!(stop["resumeId"], offer["resumeId"]);
            }
            assert!(!q.active());
            assert!(q.parked.is_some());
            assert!(output.wire.is_empty());
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
            offer["id"] = json!("second");
            offer["cont"] = json!("batch");
            offer["batch"] = json!("again");
            let mut stale = offer.clone();
            stale["resumeId"] = json!(Uuid::new_v4().to_string());
            let mut file = q
                .prepare(&stale, &settings, true, Some("stale"), None)
                .unwrap();
            assert!(q.resume_prefix(&stale, &mut file).is_none());
            let at = q.parked.as_ref().unwrap().at;
            q.offer(&offer, &settings, &mut clip, &mut output);
            let result = q.restoring().unwrap().recv().unwrap();
            if remote {
                q.park_restored(result);
                assert!(output.wire.is_empty());
            } else {
                q.restored(Ok(result), &mut output);
                assert_eq!(output.wire.pop_front().unwrap()["offset"], 3);
            }
            let saved = q.checkpoint().unwrap();
            assert_eq!(saved.at, at);
            assert_eq!(saved.partial.unwrap().prefix.bytes(), 3);
            q.cancel(&mut output);
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn stop_after_lost_ack_keeps_completed_folder_for_the_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings {
            directory: dir.path().to_owned(),
            receive: true,
            send: false,
            copy: false,
            paste: false,
            auto_copy: false,
            auto_paste: false,
        };
        let mut q = Queue::default();
        let mut out = Output::new(flume::bounded(16).0);
        let mut clip = paste::Clipboard::default();
        for (id, count) in [("a", 2), ("b", 1)] {
            let mut offer = json!({"t":"file.offer","id":id,"batch":id,
                "name":id,"rel":format!("folder/{id}"),"size":0,
                "drop":"send","count":count,"resumeId":Uuid::new_v4().to_string()});
            if id == "b" {
                offer["cont"] = json!("a");
            }
            q.offer(&offer, &settings, &mut clip, &mut out);
            assert_eq!(out.wire.pop_front().unwrap()["t"], "file.accept");
            q.data(
                json!({"t":"file.end","id":id,
                "sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"}),
                &mut out,
            );
            assert_eq!(out.wire.pop_front().unwrap()["ok"], true);
            if id == "a" {
                q.batches.get_mut("a").unwrap().last_step = Instant::now() - IDLE;
                q.expire(&mut out);
                assert!(out.wire.is_empty());
                q.abort(
                    &json!({"t":"file.cancel","id":"a","batch":"a","stop":true,"pause":true}),
                    &mut out,
                );
                assert_eq!(q.kept.len(), 1);
            }
        }
        assert!(q.kept.is_empty());
        assert!(dir.path().join("folder/a").is_file());
        assert!(dir.path().join("folder/b").is_file());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn over_limit_retains_only_the_last_complete_chunk_for_live_and_reconnect() {
        for live in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut q = Queue::default();
            let mut output = Output::new(flume::bounded(4).0);
            let settings = Settings {
                directory: dir.path().to_owned(),
                receive: true,
                send: false,
                copy: false,
                paste: false,
                auto_copy: false,
                auto_paste: false,
            };
            let mut offer = json!({"t":"file.offer", "id":"first", "batch":"batch",
                "name":"item", "size":9, "drop":"send", "count":1,
                "resumeId":Uuid::new_v4().to_string()});
            let mut clipboard = paste::Clipboard::default();
            q.offer(&offer, &settings, &mut clipboard, &mut output);
            let file = q.files.get_mut("first").unwrap();
            assert_eq!(file.limit, MAX_PREFIX);
            // Exercise the real rollback path without writing GiB in unit tests.
            file.limit = 4;
            for (seq, data) in ["YWJj", "ZGVm"].iter().enumerate() {
                q.data(
                    json!({"t":"file.chunk","id":"first","seq":seq,"data":data}),
                    &mut output,
                );
            }
            assert_eq!(q.live_progress("first"), Some(3));
            let parked = if live {
                let (_, bytes, snapshot) = q.interrupted().unwrap();
                assert_eq!(bytes, 6);
                snapshot.restore(Instant::now()).unwrap()
            } else {
                q.checkpoint().unwrap()
            };
            drop(q);
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
            let mut next = Queue::default();
            next.parked.replace(parked);
            offer["resumeLimit"] = json!(MAX_LIVE_PREFIX);
            offer["id"] = json!("again");
            offer["batch"] = json!("new");
            offer["cont"] = json!("batch");
            next.offer(&offer, &settings, &mut clipboard, &mut output);
            assert_eq!(next.files["again"].limit, MAX_LIVE_PREFIX);
            let result = next.restoring().unwrap().recv().unwrap();
            next.restored(Ok(result), &mut output);
            assert_eq!(output.wire.back().unwrap()["offset"], 3);
            next.cancel(&mut output);
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn orderly_shutdown_downgrades_large_offsets_without_rereading_the_file() {
        let partial = Partial {
            token: Uuid::new_v4(),
            rel: "item".into(),
            size: MAX_LIVE_PREFIX,
            prefix: Prefix::from_reader(std::io::repeat(1), MAX_PREFIX + 1, "a".repeat(64))
                .unwrap(),
            restart: Some(Mark {
                bytes: MAX_PREFIX,
                digest: "b".repeat(64),
            }),
        };
        let p = partial.bounded(MAX_PREFIX).unwrap();
        assert_eq!(p.prefix.bytes(), MAX_PREFIX);
        assert_eq!(p.prefix.digest(), "b".repeat(64));
    }
}
