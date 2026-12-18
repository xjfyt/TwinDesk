//! One bounded outbox and one interrupted receive for the supervisor's
//! single authenticated connection. No clipboard grants or path lists from
//! an unenumerated selection survive. The supervisor can explicitly export
//! this state on clean exit while it owns the exclusive profile lock.
use crate::{
    paths,
    receive::{Cached, Parked},
    send::Retry,
};
use anyhow::{Result, ensure};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime},
};

const CACHE: &str = ".transfer-v1";
const MAX_HEADER: u64 = 16 * 1024 * 1024;

#[derive(serde::Serialize, serde::Deserialize)]
struct Header {
    peer: String,
    at: SystemTime,
    retry: Option<Retry>,
    partial: Option<Cached>,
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
    generation: u64,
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
        ensure!(size <= MAX_HEADER && meta.len() <= size + 8 + MAX_PREFIX);
        let mut header = vec![0; size as usize];
        file.read_exact(&mut header)?;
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
        tmp.write_all(&(header.len() as u64).to_le_bytes())?;
        tmp.write_all(&header)?;
        if let Some(prefix) = prefix {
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
