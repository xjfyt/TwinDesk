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

#[cfg(windows)]
pub(super) mod protected;
#[cfg(windows)]
use protected::{EXTRA, OVERHEAD};
#[cfg(not(windows))]
const EXTRA: u64 = 0;
#[cfg(not(windows))]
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

pub(super) const TTL: Duration = Duration::from_secs(30 * 60);
pub(super) const MAX_PREFIX: u64 = 512 * 1024 * 1024;

struct Entry {
    peer: String,
    retry: Option<Retry>,
    partial: Option<Parked>,
    at: Instant,
}

#[derive(Default)]
struct State {
    profile: Option<PathBuf>,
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
                #[cfg(windows)]
                let data = twindesk_core::dpapi::unprotect(&data, protected::LIVE)?;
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
        #[cfg(windows)]
        let header = twindesk_core::dpapi::unprotect(&header, protected::HEADER)?;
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
        let header = serde_json::to_vec(&Header {
            peer: entry.peer,
            at: SystemTime::now() - entry.at.elapsed(),
            retry: entry.retry,
            partial,
        })?;
        ensure!(header.len() as u64 <= MAX_HEADER);
        #[cfg(windows)]
        let header = twindesk_core::dpapi::protect(&header, protected::HEADER)?;
        ensure!(header.len() as u64 <= MAX_HEADER + EXTRA);
        tmp.write_all(&(header.len() as u64).to_le_bytes())?;
        tmp.write_all(&header)?;
        if let Some(prefix) = prefix {
            #[cfg(windows)]
            protected::write(prefix, tmp.as_file_mut())?;
            #[cfg(not(windows))]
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
            Some(e) => (ResumeEpoch(state.generation), e.retry, e.partial),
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

    fn persist(self, store: &ResumeStore, root: &Path) -> Result<()> {
        if !self.current(&store.0.lock().unwrap()) {
            return Ok(());
        }
        paths::check_root(root)?;
        let data = serde_json::to_vec(&self.header)?;
        ensure!(data.len() as u64 <= MAX_HEADER);
        #[cfg(windows)]
        let data = twindesk_core::dpapi::protect(&data, protected::LIVE)?;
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
        // Avoid cloning the entire directory map for a paused receiver.
        if self.sender.as_deref() == source.map(|s| s.0)
            && self.receiver.as_deref().map_or_else(
                || !receiving.active(),
                |id| receiving.live_progress(id) == Some(self.bytes.1),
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
            || self.sender == sender && self.receiver == receiver && self.bytes == bytes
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
        let header = LiveHeader {
            peer: peer.to_owned(),
            at: SystemTime::now(),
            retry: sending.live_retry(),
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
