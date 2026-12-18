//! TD-024. Local sender policy. No remote field ever becomes a helper command.
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Quality {
    #[default]
    Auto,
    Saver,
    Detail,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct VideoStats {
    pub fps: u32,
    pub kbps: u64,
    pub ack_ms: Option<u64>,
    pub dropped: u32,
    pub tier: u8,
}

pub(super) struct Rate {
    started: Instant,
    frames: u32,
    bytes: u64,
    dropped: u32,
    pending: [Option<(u64, Instant)>; 2],
    ack_ms: Option<u64>,
    tier: u8,
    clear: u8,
}

impl Rate {
    pub(super) fn new() -> Self {
        Self {
            started: Instant::now(),
            frames: 0,
            bytes: 0,
            dropped: 0,
            pending: [None; 2],
            ack_ms: None,
            tier: 2,
            clear: 0,
        }
    }

    pub(super) fn sent(&mut self, seq: u64, bytes: usize, now: Instant) {
        self.frames += 1;
        self.bytes += bytes as u64;
        self.pending[(seq % 2) as usize] = Some((seq, now));
    }

    pub(super) fn ack(&mut self, seq: u64, now: Instant) {
        if let Some((saved, sent)) = self.pending[(seq % 2) as usize]
            && saved == seq
        {
            let elapsed = now.saturating_duration_since(sent).as_millis().min(12_000) as u64;
            self.ack_ms = Some(self.ack_ms.map_or(elapsed, |old| (old * 3 + elapsed) / 4));
        }
    }

    pub(super) fn drop_frame(&mut self) {
        self.dropped += 1;
    }

    pub(super) fn update(
        &mut self,
        now: Instant,
        quality: Quality,
        control: bool,
        force: bool,
    ) -> Option<VideoStats> {
        let interval = now.saturating_duration_since(self.started);
        if !force && interval < Duration::from_secs(1) {
            return None;
        }
        let ms = interval.as_millis().max(1) as u64;
        let kbps = self.bytes * 8 / ms;
        let strained = self.dropped >= 2
            || self.ack_ms.is_some_and(|v| v >= 160)
            || kbps > if control { 3000 } else { 6000 };
        // Back off in one window. Require three clear windows before a
        // resolution increase so a marginal link does not oscillate.
        self.tier = match quality {
            Quality::Saver => 0,
            Quality::Detail => 2,
            Quality::Auto if strained => {
                self.clear = 0;
                self.tier.saturating_sub(1)
            }
            Quality::Auto => {
                if self.frames > 0 && self.dropped == 0 && self.ack_ms.is_some_and(|v| v <= 100) {
                    self.clear += 1;
                } else {
                    self.clear = 0;
                }
                if self.clear >= 3 {
                    self.clear = 0;
                    (self.tier + 1).min(2)
                } else {
                    self.tier
                }
            }
        };
        if quality == Quality::Auto && control {
            self.tier = self.tier.min(1);
        }
        let stats = VideoStats {
            fps: ((u64::from(self.frames) * 1000 + ms / 2) / ms) as u32,
            kbps,
            ack_ms: self.ack_ms,
            dropped: self.dropped,
            tier: self.tier,
        };
        self.started = now;
        self.frames = 0;
        self.bytes = 0;
        self.dropped = 0;
        Some(stats)
    }
}
