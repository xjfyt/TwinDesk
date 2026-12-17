//! One bounded outbox and one interrupted receive for the supervisor's
//! single authenticated connection. No clipboard grants or path lists from
//! an unenumerated selection survive. All state is process-local.
use crate::{receive::Parked, send::Retry};
use std::{
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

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
        let mut state = self.0.lock().unwrap();
        if generation.0 != state.generation {
            return;
        }
        // Repeated empty reconnects must not extend an untouched prefix.
        let at = partial.as_ref().map_or_else(Instant::now, |p| p.at);
        state.entry = Some(Entry {
            peer,
            retry,
            partial,
            at,
        });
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
