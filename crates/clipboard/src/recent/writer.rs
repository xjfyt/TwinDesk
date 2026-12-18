//! One optional encrypted history writer per primary session. Only the
//! latest queued snapshot survives a burst; no queue holds raw image pixels.
use super::Record;
use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

#[derive(Default)]
struct Queue {
    pending: Option<Vec<Record>>,
    closing: bool,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    changed: Condvar,
    failed: AtomicBool,
}

pub(super) struct Writer {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl Writer {
    pub(super) fn start(
        save: impl Fn(&[Record]) -> anyhow::Result<()> + Send + 'static,
    ) -> std::io::Result<Self> {
        Self::with_delay(save, Duration::from_millis(250))
    }

    fn with_delay(
        save: impl Fn(&[Record]) -> anyhow::Result<()> + Send + 'static,
        delay: Duration,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let state = shared.clone();
        let worker = thread::Builder::new()
            .name("clipboard-history".into())
            .spawn(move || {
                loop {
                    let queue = state.queue.lock().unwrap();
                    let queue = state
                        .changed
                        .wait_while(queue, |q| !q.closing && q.pending.is_none())
                        .unwrap();
                    // Fixed window from first change, so a steady stream cannot
                    // postpone saving forever. Shutdown skips the delay.
                    let (mut queue, _) = state
                        .changed
                        .wait_timeout_while(queue, delay, |q| !q.closing)
                        .unwrap();
                    let Some(records) = queue.pending.take() else {
                        break;
                    };
                    drop(queue);
                    state
                        .failed
                        .store(save(&records).is_err(), Ordering::Release);
                }
            })?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    pub(super) fn schedule(&self, records: &[Record]) {
        // Record payloads (including the PNG) are immutable shared buffers.
        // clip.queue is session-only even if encrypted history is enabled
        // after receipt. Don't give this data to the writer thread at all.
        let snapshot = records
            .iter()
            .filter(|r| !r.entry.temporary)
            .cloned()
            .collect();
        let previous = self.shared.queue.lock().unwrap().pending.replace(snapshot);
        if previous.is_none() {
            self.shared.changed.notify_one();
        }
    }

    pub(super) fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::Acquire)
            || self.worker.as_ref().is_some_and(JoinHandle::is_finished)
    }

    pub(super) fn discard(mut self) {
        self.finish(false);
    }

    fn finish(&mut self, flush: bool) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        let mut q = self.shared.queue.lock().unwrap();
        q.closing = true;
        if !flush {
            q.pending = None;
        }
        drop(q);
        self.shared.changed.notify_one();
        // Never let an older session restore the file after deletion.
        let _ = worker.join();
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.finish(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offline_text_never_reaches_storage() {
        let (tx, rx) = flume::bounded(1);
        let writer = Writer::start(move |records| {
            tx.send(records.iter().map(|r| r.entry.id).collect::<Vec<_>>())?;
            Ok(())
        })
        .unwrap();
        let mut queue = Record::text("temporary", true, 2);
        queue.entry.temporary = true;
        let normal = Record::text("regular", true, 1);
        let id = normal.entry.id;
        writer.schedule(&[queue, normal]);
        drop(writer);
        assert_eq!(rx.try_recv().unwrap(), vec![id]);
    }

    #[test]
    fn burst_flushes_only_the_latest_snapshot_or_discards_it() {
        for discard in [false, true] {
            let (tx, rx) = flume::unbounded();
            let writer = Writer::with_delay(
                move |records| {
                    tx.send(records[0].entry.at_ms)?;
                    Ok(())
                },
                Duration::from_secs(60),
            )
            .unwrap();
            for at in 1..=64 {
                writer.schedule(&[Record::text("synthetic", false, at)]);
            }
            if discard {
                writer.discard();
            } else {
                drop(writer);
            }
            assert_eq!(
                rx.drain().collect::<Vec<_>>(),
                if discard { vec![] } else { vec![64] }
            );
        }
    }

    #[test]
    fn stalled_save_never_blocks_new_edits_and_clear_wins() {
        let (begun, progress) = flume::unbounded();
        let (resume, wait) = flume::bounded(1);
        let writer = Writer::with_delay(
            move |records| {
                begun.send(records.len())?;
                if !records.is_empty() {
                    wait.recv_timeout(Duration::from_secs(5))?;
                }
                Ok(())
            },
            Duration::ZERO,
        )
        .unwrap();
        writer.schedule(&[Record::text("initial", false, 1)]);
        assert_eq!(progress.recv_timeout(Duration::from_secs(3)).unwrap(), 1);
        writer.schedule(&[Record::text("intermediate", true, 2)]);
        writer.schedule(&[]);
        resume.send(()).unwrap();
        drop(writer);
        assert_eq!(progress.drain().collect::<Vec<_>>(), vec![0]);
    }
}
