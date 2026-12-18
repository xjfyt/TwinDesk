//! TD-024 / TD-064. Only the local sender chooses the encoder profile.
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Quality {
    #[default]
    Auto,
    Saver,
    Detail,
    FullHd,
    Smooth,
}

// Local profile byte shared with Media.cs and Media.swift. Always JPEG on the wire.
const EMERGENCY: u8 = 5;

impl Quality {
    pub(super) fn extended(self) -> bool {
        matches!(self, Self::FullHd | Self::Smooth)
    }

    // The numbers are local helper byte codes, not quality rankings. Smooth
    // goes straight to 540p/6 when strained rather than increasing resolution.
    fn ladder(self, priority: u8) -> &'static [u8] {
        match self {
            Self::Saver => &[EMERGENCY, 0],
            _ if priority >= 2 => &[EMERGENCY, 0],
            _ if priority == 1 => &[EMERGENCY, 0, 1],
            Self::Auto | Self::Detail => &[EMERGENCY, 0, 1, 2],
            Self::FullHd => &[EMERGENCY, 0, 1, 2, 3],
            Self::Smooth => &[EMERGENCY, 0, 1, 4],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VideoStats {
    pub fps: u32,
    pub kbps: u64,
    pub ack_ms: Option<u64>,
    pub dropped: u32,
    pub repeated: u32,
    pub tier: u8,
}

impl VideoStats {
    pub fn emergency(self) -> bool {
        self.tier == EMERGENCY
    }

    pub fn target(self) -> &'static str {
        match self.tier {
            EMERGENCY => "240p · 2 fps",
            0 => "360p · 3 fps",
            1 => "540p · 6 fps",
            2 => "720p · 10 fps",
            3 => "1080p · 10 fps",
            4 => "540p · 15 fps",
            _ => "—",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlaybackStats {
    pub fps: u32,
    pub dropped: u32,
}

pub(super) struct Rate {
    started: Instant,
    frames: u32,
    bytes: u64,
    dropped: u32,
    repeated: u32,
    fresh_ack: bool,
    confirmed: bool,
    // Receiver reports a cumulative count so a lost ACK does not lose the
    // feedback. Each channel is unidirectional and has its own counter.
    receiver_drops: u64,
    pending: [Option<(u64, Instant)>; 2],
    ack_ms: Option<u64>,
    tier: u8,
    clear: u8,
    slow_at_floor: bool,
}

impl Rate {
    pub(super) fn new() -> Self {
        Self {
            started: Instant::now(),
            frames: 0,
            bytes: 0,
            dropped: 0,
            repeated: 0,
            fresh_ack: false,
            confirmed: false,
            receiver_drops: 0,
            pending: [None; 2],
            ack_ms: None,
            tier: 2,
            clear: 0,
            slow_at_floor: false,
        }
    }

    pub(super) fn sent(&mut self, seq: u64, bytes: usize, now: Instant) {
        self.frames += 1;
        self.confirmed = false;
        self.bytes += bytes as u64;
        self.pending[(seq % 2) as usize] = Some((seq, now));
    }

    pub(super) fn ack(&mut self, seq: u64, now: Instant) {
        if let Some((saved, sent)) = self.pending[(seq % 2) as usize]
            && saved == seq
        {
            let elapsed = now.saturating_duration_since(sent).as_millis().min(12_000) as u64;
            self.ack_ms = Some(self.ack_ms.map_or(elapsed, |old| (old * 3 + elapsed) / 4));
            self.fresh_ack = true;
        }
    }

    pub(super) fn confirm_picture(&mut self) {
        self.confirmed = true;
    }

    pub(super) fn repeated(&mut self) {
        self.repeated = self.repeated.saturating_add(1);
    }

    pub(super) fn drop_frame(&mut self) {
        self.dropped = self.dropped.saturating_add(1);
    }

    pub(super) fn skipped(&mut self) {
        self.receiver_drops = self.receiver_drops.saturating_add(1);
        self.drop_frame();
    }

    pub(super) fn skips(&self) -> u64 {
        self.receiver_drops
    }

    pub(super) fn peer_skips(&mut self, total: u64) {
        if total > self.receiver_drops {
            let added = (total - self.receiver_drops).min(u64::from(u32::MAX));
            self.dropped = self.dropped.saturating_add(added as u32);
            self.receiver_drops = total;
        }
    }

    pub(super) fn decoded(&mut self) {
        self.frames += 1;
    }

    fn fps(&self, ms: u64) -> u32 {
        ((u64::from(self.frames) * 1000 + ms / 2) / ms) as u32
    }

    pub(super) fn playback(&mut self, now: Instant) -> Option<PlaybackStats> {
        let interval = now.saturating_duration_since(self.started);
        if interval < Duration::from_secs(1) {
            return None;
        }
        let stats = PlaybackStats {
            fps: self.fps(interval.as_millis() as u64),
            dropped: self.dropped,
        };
        self.started = now;
        self.frames = 0;
        self.dropped = 0;
        Some(stats)
    }

    // Apply a tighter cap between reports without resetting the interval
    // (or calculating a bitrate over a few milliseconds).
    pub(super) fn constrain(&mut self, quality: Quality, priority: u8) -> Option<u8> {
        let ladder = quality.ladder(priority);
        if ladder.contains(&self.tier) {
            return None;
        }
        self.clear = 0;
        self.slow_at_floor = false;
        self.tier = *ladder.last()?;
        Some(self.tier)
    }

    pub(super) fn update(
        &mut self,
        now: Instant,
        quality: Quality,
        priority: u8,
        force: bool,
    ) -> Option<VideoStats> {
        let interval = now.saturating_duration_since(self.started);
        if !force && interval < Duration::from_secs(1) {
            return None;
        }
        let ms = interval.as_millis().max(1) as u64;
        let kbps = self.bytes * 8 / ms;
        let budget = match quality {
            _ if priority != 0 => 3000,
            Quality::FullHd => 16000,
            Quality::Smooth => 9000,
            _ => 6000,
        };
        // One slow acknowledgement must not keep downgrading a still image.
        let ack_ms = if self.fresh_ack { self.ack_ms } else { None };
        let strained = (quality != Quality::Detail || priority != 0)
            && (self.dropped >= 2 || ack_ms.is_some_and(|v| v >= 160) || kbps > budget);
        let ladder = quality.ladder(priority);
        let last = ladder.len() - 1;
        let current = ladder.iter().position(|p| *p == self.tier).unwrap_or(last);
        // One pressure spike caps capture at 360p. Go lower only if the
        // video stream itself is still struggling at that cap twice in a
        // row. A single old ACK or quiet desktop must not trigger this.
        let slow_at_floor =
            !force && self.tier == 0 && (self.dropped >= 2 || ack_ms.is_some_and(|ms| ms >= 300));
        let emergency = slow_at_floor && self.slow_at_floor;
        self.slow_at_floor = slow_at_floor;
        // Start a newly selected profile at its target. Back off in one
        // window, then require three clear windows to raise the profile.
        let step = if force {
            self.clear = 0;
            last
        } else if emergency {
            self.clear = 0;
            0
        } else if strained {
            self.clear = 0;
            if current <= 1 { current } else { current - 1 }
        } else if current < last
            && self.dropped == 0
            // An acknowledged still screen has no new frames to measure.
            // Let it recover detail once both links have cleared.
            && (ack_ms.is_some_and(|v| v <= 100)
                || (self.frames == 0 && self.confirmed && ack_ms.is_none()))
        {
            self.clear += 1;
            if self.clear >= 3 {
                self.clear = 0;
                current + 1
            } else {
                current
            }
        } else {
            self.clear = 0;
            current.min(last)
        };
        self.tier = ladder[step];
        let stats = VideoStats {
            fps: self.fps(ms),
            kbps,
            ack_ms,
            dropped: self.dropped,
            repeated: self.repeated,
            tier: self.tier,
        };
        self.started = now;
        self.frames = 0;
        self.bytes = 0;
        self.dropped = 0;
        self.repeated = 0;
        self.fresh_ack = false;
        Some(stats)
    }
}
