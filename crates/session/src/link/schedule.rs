//! Keep the authenticated input path serviceable during bulk WSS transfers.
//! No independent stream of clipboard messages: file offers, paste grants,
//! other control messages and earlier clipboard items remain order barriers.
use super::{kind, stats::Traffic};
use anyhow::{Context, Result};
use flume::Receiver;
use serde_json::Value;
use std::{collections::VecDeque, time::Duration};
use tokio::time::{Instant, sleep_until};

fn chunk(m: &Value) -> bool {
    matches!(kind(m), "file.chunk" | "folder.chunk")
}

#[derive(Default)]
pub(super) struct Pending {
    queue: VecDeque<Value>,
    overtakes: u8,
}

impl Pending {
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn push(&mut self, m: Value) {
        self.queue.push_back(m);
    }

    // Look no further than the first non-chunk, even for a release or
    // cancellation. Send at least one bulk chunk every four selections.
    fn index(&self) -> usize {
        if self.overtakes < 3
            && self.queue.front().is_some_and(chunk)
            && let Some((index, m)) = self.queue.iter().enumerate().find(|(_, m)| !chunk(m))
            && matches!(
                kind(m),
                "clip"
                    | "clip.text"
                    | "clip.policy"
                    | "clip.request"
                    | "clip.image"
                    | "clip.image.part"
                    | "clip.image.ack"
                    | "clip.image.cancel"
            )
        {
            return index;
        }
        0
    }

    pub fn take(&mut self) -> Value {
        let i = self.index();
        self.overtakes = if i == 0 { 0 } else { self.overtakes + 1 };
        self.queue.remove(i).expect("nonempty send queue")
    }
}

#[derive(Default)]
pub(super) struct Writer {
    pending: Pending,
    next: Option<Instant>,
    congested: Option<Instant>,
}

impl Writer {
    fn delayed(&self, now: Instant, pressure: u8) -> Option<Instant> {
        let until = self.next?;
        (pressure != 0
            && until > now
            && self
                .pending
                .queue
                .get(self.pending.index())
                .is_some_and(chunk))
        .then_some(until)
    }

    pub fn ready(&self, queue: &Receiver<Value>, traffic: &Traffic) -> bool {
        if self.pending.len() == 0 {
            // Do not disable the urgent arm just because an unread
            // chunk might be queued during a pacing delay.
            return !queue.is_empty()
                && (traffic.pressure() == 0 || self.next.is_none_or(|t| t <= Instant::now()));
        }
        self.delayed(Instant::now(), traffic.pressure()).is_none()
    }

    // This future may lose a select to an input event at any time. Every
    // consumed frame stays in the writer until returned to the winning arm.
    pub async fn next(&mut self, queue: &Receiver<Value>, traffic: &Traffic) -> Result<Value> {
        if self.pending.len() == 0 {
            self.pending
                .push(queue.recv_async().await.context("发送消息通道已关闭")?);
        }
        while let Some(at) = self.delayed(Instant::now(), traffic.pressure()) {
            tokio::select! {
                _ = sleep_until(at) => break,
                m = queue.recv_async(), if self.pending.len() < 4 => {
                    self.pending.push(m.context("发送消息通道已关闭")?);
                }
            }
        }
        Ok(self.pending.take())
    }

    pub fn sent(&mut self, m: &Value, bytes: usize, started: Instant, pressure: u8) {
        if !chunk(m) {
            return;
        }
        if pressure == 0
            || self
                .next
                .is_none_or(|t| started.saturating_duration_since(t) > Duration::from_secs(1))
        {
            self.congested = None;
        }
        // One frame at a time. A slow socket write already used its slot.
        let kib_per_sec = match pressure {
            0 => {
                self.next = None;
                return;
            }
            1 => {
                if self.congested.is_some() {
                    1024
                } else {
                    4096
                }
            }
            _ => match (started - *self.congested.get_or_insert(started)).as_secs() {
                0 => 1024,
                1..=2 => 512,
                _ => 256,
            },
        };
        self.next = Some(
            started + Duration::from_nanos(bytes as u64 * 1_000_000_000 / (kib_per_sec * 1024)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clipboard_overtakes_bulk_only_in_order_and_file_progress_cannot_starve() {
        let mut q = Pending::default();
        for t in [
            "file.chunk",
            "folder.chunk",
            "clip.image",
            "clip.image.part",
            "clip.image.cancel",
            "clip",
            "file.end",
            "clip.text",
        ] {
            q.push(json!({"t": t}));
        }
        let sent = (0..q.len())
            .map(|_| kind(&q.take()).to_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            sent,
            [
                "clip.image",
                "clip.image.part",
                "clip.image.cancel",
                "file.chunk",
                "clip",
                "folder.chunk",
                "file.end",
                "clip.text"
            ]
        );
        for barrier in [
            "fclip.offer",
            "drag.start",
            "file.accept",
            "file.cancel",
            "clip.queue",
        ] {
            for t in ["file.chunk", barrier, "clip"] {
                q.push(json!({"t":t}));
            }
            assert_eq!(kind(&q.take()), "file.chunk");
            assert_eq!(kind(&q.take()), barrier);
            assert_eq!(kind(&q.take()), "clip");
        }
    }

    #[test]
    fn only_bulk_waits_and_slow_writes_use_their_own_slot() {
        let mut writer = Writer::default();
        let chunk = json!({"t":"file.chunk"});
        let now = Instant::now();
        writer.pending.push(chunk.clone());
        writer.sent(&chunk, 65536, now, 2);
        assert!(writer.delayed(now, 2).is_some());
        assert_eq!(writer.delayed(now, 0), None);
        assert_eq!(writer.delayed(now + Duration::from_millis(90), 2), None);
        writer.pending.push(json!({"t":"clip.policy"}));
        assert_eq!(writer.delayed(now, 2), None);
        assert_eq!(kind(&writer.pending.take()), "clip.policy");
        assert!(writer.delayed(now, 2).is_some());
        writer.sent(&chunk, 65536, now, 0);
        assert_eq!(writer.delayed(now, 2), None);
    }
}
