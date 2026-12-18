//! One bounded outbox and one interrupted receive for the supervisor's
//! single authenticated connection. No clipboard grants or path lists from
//! an unenumerated selection survive. The supervisor can explicitly export
//! this state on clean exit while it owns the exclusive profile lock.
use crate::{
    paths,
    receive::{Cached, Interrupted, Parked},
    send::Retry,
};
use anyhow::{Result, ensure};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(windows, target_os = "macos"))]
mod protected;
#[cfg(any(windows, target_os = "macos"))]
use protected::{EXTRA, OVERHEAD};
#[cfg(not(any(windows, target_os = "macos")))]
const EXTRA: u64 = 0;
#[cfg(not(any(windows, target_os = "macos")))]
const OVERHEAD: u64 = 0;

const CACHE: &str = ".transfer-v1";
const LIVE: &str = ".transfer-live-v1";
const MAX_HEADER: u64 = 16 * 1024 * 1024;

#[derive(serde::Serialize, serde::Deserialize)]
struct Header {
    peer: String,
    at: SystemTime,
    retry: Option<Retry>,
    partial: Option<Cached>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct LiveHeader {
    peer: String,
    at: SystemTime,
    retry: Option<Retry>,
    partial: Option<Interrupted>,
}

#[derive(Default)]
struct HeaderBytes(Vec<u8>);

impl Write for HeaderBytes {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() > MAX_HEADER as usize - self.0.len() {
            return Err(std::io::Error::other("断点元数据过大"));
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// Preserve the current transfer and receive prefix when optional queued
// selections would exceed the existing restart metadata budget.
fn encode<T: serde::Serialize>(
    header: &mut T,
    retry: fn(&mut T) -> Option<&mut Retry>,
) -> Result<Vec<u8>> {
    let mut bytes = HeaderBytes::default();
    loop {
        match serde_json::to_writer(&mut bytes, &*header) {
            Ok(()) => return Ok(bytes.0),
            Err(_) if retry(header).is_some_and(Retry::drop_last) => bytes.0.clear(),
            Err(e) => return Err(e.into()),
        }
    }
}

pub(super) struct CachedFile {
    file: fs::File,
    #[cfg(any(windows, target_os = "macos"))]
    key: Option<protected::Key>,
}

impl CachedFile {
    pub(super) fn prefix(
        self,
        bytes: u64,
        digest: String,
    ) -> std::io::Result<twindesk_core::transfer::Prefix> {
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(key) = self.key {
            return protected::prefix(self.file, bytes, digest, key);
        }
        twindesk_core::transfer::Prefix::from_cache(self.file, bytes, digest)
    }
}

pub(super) const TTL: Duration = Duration::from_secs(30 * 60);
// Keep the clean shutdown copy bounded even on a fast link. Only the
// existing staging handle (live journal or reconnect) gets the larger limit.
pub(super) const MAX_PREFIX: u64 = 512 * 1024 * 1024;
pub(super) const MAX_LIVE_PREFIX: u64 = 2 * 1024 * 1024 * 1024;

struct Entry {
    peer: String,
    retry: Option<Retry>,
    partial: Option<Parked>,
    at: Instant,
}

#[derive(Default)]
struct State {
    profile: Option<PathBuf>,
    #[cfg(any(windows, target_os = "macos"))]
    key: Option<protected::Key>,
    generation: u64,
    revision: u64,
    entry: Option<Entry>,
    reaping: bool,
}

/// Keep this on the supervisor and pass a clone to each file worker.
#[derive(Clone, Default)]
pub struct ResumeStore(Arc<Mutex<State>>);

#[derive(Debug, PartialEq, Eq)]
pub struct ResumeEpoch(u64);

impl ResumeStore {
    // Called by the journal writer and the supervisor, never the UI or
    // transfer event loop. Keep keychain I/O out of the revocation lock.
    #[cfg(any(windows, target_os = "macos"))]
    fn writer_key(&self, root: &Path) -> Result<protected::Key> {
        {
            let state = self.0.lock().unwrap();
            ensure!(state.profile.as_deref().is_none_or(|path| path == root));
            if let Some(key) = &state.key {
                return Ok(key.clone());
            }
        }
        let key = protected::Key::writer(root)?;
        self.0.lock().unwrap().key = Some(key.clone());
        Ok(key)
    }

    /// Atomically consume the restart cache. No retained path can be reused
    /// by a later worker or override a local cancellation.
    pub fn load(profile: &Path) -> Result<Self> {
        let store = Self::default();
        let root = paths::paste_root(profile)?;
        store.0.lock().unwrap().profile = Some(root.clone());
        let live = root.join(LIVE);
        match live.symlink_metadata() {
            Ok(meta) => {
                let file = paths::open_source(&live, meta.len());
                fs::remove_file(&live)?;
                ensure!(meta.len() <= MAX_HEADER + EXTRA);
                let mut data = Vec::new();
                file?.take(meta.len()).read_to_end(&mut data)?;
                #[cfg(any(windows, target_os = "macos"))]
                let (data, _) = protected::Key::header(&root, data, protected::LIVE)?;
                ensure!(data.len() as u64 <= MAX_HEADER);
                let header: LiveHeader = serde_json::from_slice(&data)?;
                let age = header.at.elapsed()?;
                let at = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
                let partial = header.partial.and_then(|p| p.restore(at));
                if age < TTL && !header.peer.is_empty() {
                    store.remember(
                        ResumeEpoch(0),
                        Entry {
                            peer: header.peer,
                            retry: header.retry.and_then(Retry::after_restart),
                            partial,
                            at,
                        },
                    );
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let path = root.join(CACHE);
        let meta = match path.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(store),
            Err(e) => return Err(e.into()),
        };
        let file = paths::open_source(&path, meta.len());
        fs::remove_file(&path)?;
        let mut file = file?;
        let mut size = [0; 8];
        file.read_exact(&mut size)?;
        let size = u64::from_le_bytes(size);
        ensure!(size <= MAX_HEADER + EXTRA && meta.len() <= size + 8 + MAX_PREFIX + OVERHEAD);
        let mut header = vec![0; size as usize];
        file.read_exact(&mut header)?;
        #[cfg(any(windows, target_os = "macos"))]
        let (header, key) = protected::Key::header(&root, header, protected::HEADER)?;
        let file = CachedFile {
            file,
            #[cfg(any(windows, target_os = "macos"))]
            key,
        };
        ensure!(header.len() as u64 <= MAX_HEADER);
        let header: Header = serde_json::from_slice(&header)?;
        let age = header.at.elapsed()?;
        if age < TTL && !header.peer.is_empty() {
            let at = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
            store.remember(
                ResumeEpoch(0),
                Entry {
                    peer: header.peer,
                    retry: header.retry.and_then(Retry::after_restart),
                    partial: header.partial.and_then(|p| p.restore(file, at)),
                    at,
                },
            );
        }
        Ok(store)
    }

    /// Persist metadata and the bounded binary prefix in one atomic file.
    /// Normal reconnects do no additional disk I/O.
    pub fn shutdown(self, profile: &Path) -> Result<()> {
        let Some(entry) = self
            .0
            .lock()
            .unwrap()
            .entry
            .take()
            .filter(|e| e.at.elapsed() < TTL)
        else {
            return Ok(());
        };
        let root = paths::paste_root(profile)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&root)?;
        let (partial, prefix) = match entry.partial {
            Some(p) => {
                let (meta, data) = p.into_cache();
                (Some(meta), data)
            }
            None => (None, None),
        };
        let header = encode(
            &mut Header {
                peer: entry.peer,
                at: SystemTime::now() - entry.at.elapsed(),
                retry: entry.retry,
                partial,
            },
            |h| h.retry.as_mut(),
        )?;
        #[cfg(any(windows, target_os = "macos"))]
        let key = self.writer_key(&root)?;
        #[cfg(any(windows, target_os = "macos"))]
        let header = key.protect(&header, protected::HEADER)?;
        ensure!(header.len() as u64 <= MAX_HEADER + EXTRA);
        tmp.write_all(&(header.len() as u64).to_le_bytes())?;
        tmp.write_all(&header)?;
        if let Some(prefix) = prefix {
            #[cfg(any(windows, target_os = "macos"))]
            protected::write(prefix, tmp.as_file_mut(), &key)?;
            #[cfg(not(any(windows, target_os = "macos")))]
            prefix.write_to(tmp.as_file_mut())?;
        }
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(root.join(CACHE))?;
        Ok(())
    }

    /// Revoke all cached state on intentional disconnect, forget, or
    /// permission revocation. A concurrent older worker cannot refill it.
    pub fn clear(&self) -> ResumeEpoch {
        let mut state = self.0.lock().unwrap();
        state.generation = state.generation.wrapping_add(1);
        state.entry = None;
        if let Some(profile) = &state.profile
            && paths::check_root(profile).is_ok()
        {
            let _ = fs::remove_file(profile.join(LIVE));
        }
        ResumeEpoch(state.generation)
    }

    pub(super) fn take(&self, peer: &str) -> (ResumeEpoch, Option<Retry>, Option<Parked>) {
        let mut state = self.0.lock().unwrap();
        let entry = state.entry.take_if(|e| e.peer == peer);
        match entry.filter(|e| e.at.elapsed() < TTL) {
            Some(mut e) => {
                if let Some(retry) = &mut e.retry {
                    retry.at = Some(e.at);
                }
                (ResumeEpoch(state.generation), e.retry, e.partial)
            }
            None => (ResumeEpoch(state.generation), None, None),
        }
    }

    pub(super) fn save(
        &self,
        generation: ResumeEpoch,
        peer: String,
        retry: Option<Retry>,
        partial: Option<Parked>,
    ) {
        if retry.is_none() && partial.is_none() {
            return;
        }
        // Repeated empty reconnects must not extend an untouched prefix.
        let at = partial.as_ref().map_or_else(Instant::now, |p| p.at);
        let at = retry
            .as_ref()
            .and_then(|r| r.at)
            .map_or(at, |saved| at.min(saved));
        self.remember(
            generation,
            Entry {
                peer,
                retry,
                partial,
                at,
            },
        );
    }

    fn remember(&self, generation: ResumeEpoch, entry: Entry) {
        let mut state = self.0.lock().unwrap();
        if generation.0 != state.generation {
            return;
        }
        let at = entry.at;
        state.entry = Some(entry);
        if state.reaping {
            return;
        }
        // Expire the anonymous file handle even if the machine stays offline.
        // At most one sleeper per store; it owns no transfer or session.
        let weak = Arc::downgrade(&self.0);
        let worker = thread::Builder::new()
            .name("file-expiry".into())
            .spawn(move || {
                let mut wait = TTL.saturating_sub(at.elapsed());
                loop {
                    thread::sleep(wait);
                    let Some(store) = weak.upgrade() else { break };
                    let mut state = store.lock().unwrap();
                    if let Some(e) = &state.entry
                        && let Some(left) = TTL.checked_sub(e.at.elapsed())
                    {
                        wait = left;
                        continue;
                    }
                    state.entry = None;
                    state.reaping = false;
                    break;
                }
            });
        state.reaping = worker.is_ok();
        if !state.reaping {
            state.entry = None;
        }
    }
}

struct Snapshot {
    generation: u64,
    revision: u64,
    header: LiveHeader,
}

impl Snapshot {
    fn current(&self, state: &State) -> bool {
        self.generation == state.generation && self.revision == state.revision
    }

    fn persist(mut self, store: &ResumeStore, root: &Path) -> Result<()> {
        if !self.current(&store.0.lock().unwrap()) {
            return Ok(());
        }
        paths::check_root(root)?;
        let data = encode(&mut self.header, |h| h.retry.as_mut())?;
        #[cfg(any(windows, target_os = "macos"))]
        let data = store.writer_key(root)?.protect(&data, protected::LIVE)?;
        ensure!(data.len() as u64 <= MAX_HEADER + EXTRA);
        let mut temp = tempfile::NamedTempFile::new_in(root)?;
        temp.write_all(&data)?;
        temp.as_file().sync_data()?;
        paths::check_root(root)?;
        // Revocation and the final rename are ordered, even when a slow
        // encryption or sync finishes after the transfer has already ended.
        let state = store.0.lock().unwrap();
        if self.current(&state) {
            temp.persist(root.join(LIVE))?;
        }
        Ok(())
    }
}

/// At most one snapshot being sealed plus one queued. A stalled disk
/// never backpressures ordinary file frames or the cancel command.
struct Writer {
    tx: Option<flume::Sender<Snapshot>>,
    worker: Option<thread::JoinHandle<()>>,
    failed: Arc<AtomicBool>,
}

impl Writer {
    fn start(store: ResumeStore, root: PathBuf) -> Result<Self> {
        let (tx, rx) = flume::bounded::<Snapshot>(1);
        let failed = Arc::new(AtomicBool::new(false));
        let signal = failed.clone();
        let worker = thread::Builder::new()
            .name("file-journal".into())
            .spawn(move || {
                while let Ok(snapshot) = rx.recv() {
                    if snapshot.persist(&store, &root).is_err() {
                        signal.store(true, Ordering::Release);
                    }
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            worker: Some(worker),
            failed,
        })
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Write only metadata at a low cadence. Never copy the payload from the
/// staging file. Invalidation precedes outbound file.end and its ACK.
pub(super) struct Journal {
    store: ResumeStore,
    writer: Option<Writer>,
    profile: Option<PathBuf>,
    sender: Option<String>,
    receiver: Option<String>,
    bytes: (u64, u64),
    queued: usize,
    last: Instant,
    refreshed: Instant,
}

impl Journal {
    pub fn new(store: &ResumeStore) -> Self {
        Self {
            store: store.clone(),
            writer: None,
            profile: store.0.lock().unwrap().profile.clone(),
            sender: None,
            receiver: None,
            bytes: (0, 0),
            queued: 0,
            last: Instant::now(),
            refreshed: Instant::now(),
        }
    }

    pub fn retire(&mut self) {
        if self.sender.is_some() || self.receiver.is_some() {
            let mut state = self.store.0.lock().unwrap();
            state.revision = state.revision.wrapping_add(1);
            if let Some(root) = &self.profile
                && paths::check_root(root).is_ok()
            {
                let _ = fs::remove_file(root.join(LIVE));
            }
            self.sender = None;
            self.receiver = None;
        }
    }

    pub fn update(
        &mut self,
        generation: &ResumeEpoch,
        peer: &str,
        sending: &crate::send::Queue,
        receiving: &crate::receive::Queue,
    ) -> Result<()> {
        if self.profile.is_none() || peer.is_empty() {
            return Ok(());
        }
        let source = sending.live_id();
        if self
            .sender
            .as_deref()
            .is_some_and(|id| source.is_none_or(|s| s.0 != id))
            || self
                .receiver
                .as_deref()
                .is_some_and(|id| receiving.live_progress(id).is_none())
        {
            self.retire();
        }
        if self.last.elapsed() < Duration::from_secs(2) {
            return Ok(());
        }
        self.last = Instant::now();
        if self
            .writer
            .as_ref()
            .is_some_and(|w| w.failed.swap(false, Ordering::AcqRel))
        {
            self.retire();
            anyhow::bail!("断点写入失败");
        }
        // Sender offsets aren't serialized. Refresh a continuing sender's
        // TTL once per minute, not every time a new frame was consumed.
        // A capped receive still advances on disk. Refresh it at the same
        // slower cadence once the last reusable offset has been recorded.
        let queued = sending.planned_count();
        if queued == self.queued
            && self.sender.as_deref() == source.map(|s| s.0)
            && self.receiver.as_deref().map_or_else(
                || !receiving.active(),
                |id| {
                    receiving
                        .live_progress(id)
                        .is_some_and(|offset| offset <= self.bytes.1)
                },
            )
            && self.refreshed.elapsed() < Duration::from_secs(60)
        {
            return Ok(());
        }
        let sender = source.map(|(id, _)| id.to_owned());
        let partial = receiving.interrupted();
        let receiver = partial.as_ref().map(|p| p.0.clone());
        let bytes = (
            source.map_or(0, |s| s.1),
            partial.as_ref().map_or(0, |p| p.1),
        );
        if sender.is_none() && receiver.is_none()
            || queued == self.queued
                && self.sender == sender
                && self.receiver == receiver
                && self.bytes == bytes
        {
            return Ok(());
        }
        let revision = {
            let state = self.store.0.lock().unwrap();
            if state.generation != generation.0 {
                return Ok(());
            }
            state.revision
        };
        let retry = sending.live_retry();
        let age = retry
            .as_ref()
            .and_then(|r| r.at)
            .into_iter()
            .chain(receiver.as_deref().and_then(|id| receiving.restored_at(id)))
            .min()
            .map_or(Duration::ZERO, |at| at.elapsed());
        let header = LiveHeader {
            peer: peer.to_owned(),
            at: SystemTime::now() - age,
            retry,
            partial: partial.map(|(_, _, p)| p),
        };
        if self.writer.is_none() {
            self.writer = Some(Writer::start(
                self.store.clone(),
                self.profile.clone().unwrap(),
            )?);
        }
        let tx = self.writer.as_ref().unwrap().tx.as_ref().unwrap();
        match tx.try_send(Snapshot {
            generation: generation.0,
            revision,
            header,
        }) {
            Ok(()) => {}
            Err(flume::TrySendError::Full(_)) => return Ok(()),
            Err(flume::TrySendError::Disconnected(_)) => anyhow::bail!("断点线程已停止"),
        }
        self.refreshed = Instant::now();
        self.sender = sender;
        self.receiver = receiver;
        self.bytes = bytes;
        self.queued = queued;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> Snapshot {
        Snapshot {
            generation: 0,
            revision: 0,
            header: LiveHeader {
                peer: "peer".into(),
                at: SystemTime::now(),
                retry: None,
                partial: None,
            },
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn legacy_cache_is_consumed_and_cannot_replace_sealed_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CACHE);
        let header = serde_json::to_vec(&Header {
            peer: "legacy".into(),
            at: SystemTime::now(),
            retry: None,
            partial: None,
        })
        .unwrap();
        let mut old = (header.len() as u64).to_le_bytes().to_vec();
        old.extend(header);
        fs::write(&path, &old).unwrap();
        let store = ResumeStore::load(dir.path()).unwrap();
        assert!(!path.exists());
        store.shutdown(dir.path()).unwrap();
        let sealed = fs::read(&path).unwrap();
        assert!(!sealed.windows(6).any(|part| part == b"legacy"));
        ResumeStore::load(dir.path()).unwrap();
        fs::write(&path, old).unwrap();
        assert!(ResumeStore::load(dir.path()).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn completed_and_revoked_writes_cannot_recreate_live_log() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let store = ResumeStore::load(&root).unwrap();
        let mut journal = Journal::new(&store);
        journal.sender = Some("batch".into());
        let writer = Writer::start(store.clone(), root.clone()).unwrap();
        writer.tx.as_ref().unwrap().try_send(snapshot()).unwrap();
        journal.retire();
        drop(writer);
        assert!(!root.join(LIVE).exists());
        let stale = Snapshot {
            revision: 1,
            ..snapshot()
        };
        store.clear();
        stale.persist(&store, &root).unwrap();
        assert!(!root.join(LIVE).exists());
    }
}
