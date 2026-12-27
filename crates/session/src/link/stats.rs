//! Session-local counters. HTTPS range tasks share the same meter; no payloads,
//! device identifiers or timestamps from the peer are retained for diagnostics.
use super::{Event, lane::Lane, wire::SILENCE};
use flume::Sender;
use std::{
    cell::RefCell,
    collections::VecDeque,
    sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed},
    time::Duration,
};
use tokio::time::Instant;

/// Rates in bytes/second. Totals count WSS payloads, authenticated UDP
/// datagrams and HTTPS file bodies, including protocol heartbeats.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Local monotonic time of the sample, independent of peer clocks and UI polling.
    pub sampled_at: Option<std::time::Instant>,
    pub rtt_ms: Option<u64>,
    /// Smoothed absolute differences between successive authenticated RTT samples.
    pub jitter_ms: Option<u64>,
    /// Age of the oldest unanswered heartbeat. This is not a loss percentage.
    pub pending_ms: Option<u64>,
    /// Session-local congestion state: 0 unrestricted, 1 constrained, 2 congested.
    pub pressure: u8,
    /// Heartbeat evidence in this interval, before input queue pressure and recovery.
    pub heartbeat_pressure: u8,
    pub pressure_secs: u64,
    /// Nearest-rank quantiles of authenticated heartbeat replies in the last minute.
    pub rtt_p50_ms: Option<u64>,
    pub rtt_p95_ms: Option<u64>,
    pub rtt_samples: usize,
    /// Up to 60 authenticated input probe replies, no older than one minute.
    pub udp_p50_ms: Option<u64>,
    pub udp_p95_ms: Option<u64>,
    pub udp_samples: usize,
    /// Local UDP steps folded into earlier motion in this session.
    pub moves_merged: u64,
    /// Local inter-event gaps, separate from probe RTT and native injection.
    pub motion_out: MotionGaps,
    pub motion_in: MotionGaps,
    /// Peak of the input and priority write queues during input handoff, not their sum.
    pub input_peak: usize,
    /// Includes intervals when the view was too busy to receive a sample.
    pub input_peak_60s: usize,
    pub tx_bps: u64,
    pub rx_bps: u64,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub input_udp: bool,
    pub input_fallback: bool,
    /// Last file data path used in either direction, not just negotiated.
    pub file_channel: Option<&'static str>,
    pub file_fallback: bool,
}

impl Stats {
    /// Current local input evidence only. A 60-second peak may already be resolved.
    pub fn input_pressure(&self) -> u8 {
        Pressure::queue_level(self.input_peak)
    }
}

const WSS: u8 = 1;
const FX: u8 = 2;
const FX2: u8 = 3;
// Folder sync always streams over WSS, independently of file.* negotiation.
const FOLDER_WSS: u8 = 4;

#[derive(Default)]
pub(super) struct Traffic {
    tx: AtomicU64,
    rx: AtomicU64,
    file: AtomicU8,
    pressure: AtomicU8,
}

impl Traffic {
    pub fn pressure(&self) -> u8 {
        self.pressure.load(Relaxed)
    }

    pub fn wss(&self, sending: bool, len: usize, kind: &str) {
        self.record(sending, len);
        match kind {
            "file.chunk" => self.file.store(WSS, Relaxed),
            "folder.chunk" => self.file.store(FOLDER_WSS, Relaxed),
            _ => {}
        }
    }

    pub fn https(&self, sending: bool, len: usize, v2: bool) {
        self.record(sending, len);
        self.file.store(if v2 { FX2 } else { FX }, Relaxed);
    }

    fn record(&self, sending: bool, len: usize) {
        let bytes = if sending { &self.tx } else { &self.rx };
        bytes.fetch_add(len as u64, Relaxed);
    }
}

#[derive(Default)]
pub(super) struct Heartbeat {
    pending: RefCell<VecDeque<(u64, Instant)>>,
    history: RefCell<VecDeque<(Instant, u64)>>,
    latest: std::cell::Cell<Option<(Instant, u64)>>,
    jitter: std::cell::Cell<Option<u64>>,
}

impl Heartbeat {
    pub fn ping(&self, ts: u64) {
        let mut pending = self.pending.borrow_mut();
        if pending.len() >= 8 {
            pending.pop_front();
        }
        pending.push_back((ts, Instant::now()));
    }

    pub fn pong(&self, ts: u64) {
        self.reply(ts, true);
    }

    pub fn udp_pong(&self, ts: u64) {
        self.reply(ts, false);
    }

    fn reply(&self, ts: u64, ordered: bool) {
        let mut pending = self.pending.borrow_mut();
        if let Some(i) = pending.iter().position(|(sent, _)| *sent == ts) {
            let now = Instant::now();
            let elapsed = now - pending[i].1;
            if ordered {
                pending.drain(..=i);
            } else {
                // A later UDP probe may overtake a slow one. Keep both samples.
                pending.remove(i);
            }
            if elapsed < SILENCE {
                let ms = elapsed.as_millis() as u64;
                if let Some(previous) = self.rtt() {
                    let delta = previous.abs_diff(ms);
                    self.jitter.set(Some(
                        self.jitter.get().map_or(delta, |j| (3 * j + delta + 2) / 4),
                    ));
                } else {
                    self.jitter.set(None);
                }
                self.latest.set(Some((now, ms)));
                let mut history = self.history.borrow_mut();
                if history.len() >= 60 {
                    history.pop_front();
                }
                history.push_back((now, ms));
            }
        }
    }

    pub(super) fn percentiles(&self, now: Instant) -> (Option<u64>, Option<u64>, usize) {
        let history = self.history.borrow();
        let mut samples = [0u64; 60];
        let mut count = 0;
        for &(at, ms) in history.iter().rev() {
            if now.duration_since(at) >= Duration::from_secs(60) {
                break;
            }
            samples[count] = ms;
            count += 1;
        }
        if count == 0 {
            return (None, None, 0);
        }
        samples[..count].sort_unstable();
        let rank = |p: usize| Some(samples[(count * p).div_ceil(100) - 1]);
        (rank(50), rank(95), count)
    }

    fn rtt(&self) -> Option<u64> {
        self.latest
            .get()
            .filter(|(t, _)| t.elapsed() < SILENCE)
            .map(|(_, ms)| ms)
    }
}

// A single strong signal can slow bulk traffic. Recover one step only after
// three fresh replies, never on a timer with no evidence of recovery.
#[derive(Default)]
struct Pressure {
    level: u8,
    healthy: u8,
    last_reply: Option<Instant>,
    limited: Duration,
}

impl Pressure {
    fn queue_level(peak: usize) -> u8 {
        match peak {
            32.. => 2,
            12.. => 1,
            _ => 0,
        }
    }

    fn sample(&mut self, beat: &Heartbeat, pending: u64, peak: usize, interval: Duration) -> u8 {
        if self.level != 0 {
            self.limited += interval;
        }
        let reply = beat.latest.get().map(|(at, _)| at);
        let fresh = reply != self.last_reply;
        self.last_reply = reply;
        let rtt = beat.rtt().unwrap_or_default();
        let jitter = beat.rtt().and(beat.jitter.get()).unwrap_or_default();
        // Keep a stable long-distance link usable. Use short-term queueing
        // above the recent floor, not the rolling P95, for rapid recovery.
        let floor = beat
            .history
            .borrow()
            .iter()
            .rev()
            .take(20)
            .map(|(_, ms)| *ms)
            .min()
            .unwrap_or(rtt);
        let excess = rtt.saturating_sub(floor);
        let network = if pending >= 1800 || rtt >= 500 || excess >= 220 || jitter >= 130 {
            2
        } else if pending >= 1100 || rtt >= 250 || excess >= 65 || jitter >= 35 {
            1
        } else {
            0
        };
        let level = network.max(Self::queue_level(peak));
        if level >= self.level {
            self.level = level;
            self.healthy = 0;
        } else if fresh && pending < 1000 {
            self.healthy += 1;
            if self.healthy == 3 {
                self.level -= 1;
                self.healthy = 0;
            }
        }
        network
    }
}

/// At most 512 recent steps per direction. Intervals are rounded up to
/// milliseconds. A zero sample count means there is no recent activity.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct MotionGaps {
    pub count: u16,
    pub p95_ms: u8,
    pub p99_ms: u8,
    pub max_ms: u8,
}

#[derive(Default)]
struct Cadence {
    last: Option<Instant>,
    samples: VecDeque<(Instant, u8)>,
}

impl Cadence {
    const LIMIT: usize = 512;

    fn observe(&mut self, kind: &str, now: Instant) {
        if kind != "k.mm" {
            if matches!(kind, "kvm.take" | "kvm.home" | "kvm.release" | "kvm.refuse") {
                self.last = None;
            }
            return;
        }
        let Some(last) = self.last.replace(now) else {
            return;
        };
        let gap = now.duration_since(last);
        if gap >= Duration::from_millis(250) {
            return;
        }
        if self.samples.len() == Self::LIMIT {
            self.samples.pop_front();
        }
        self.samples
            .push_back((now, gap.as_nanos().div_ceil(1_000_000) as u8));
    }

    fn snapshot(&mut self, now: Instant) -> MotionGaps {
        while self
            .samples
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) >= Duration::from_secs(60))
        {
            self.samples.pop_front();
        }
        let count = self.samples.len();
        if count == 0 {
            return MotionGaps::default();
        }
        // Build the histogram only at the UI sampling rate, never per move.
        let mut bins = [0u16; 251];
        for &(_, gap) in &self.samples {
            bins[gap as usize] += 1;
        }
        let mut total = 0;
        let mut summary = MotionGaps {
            count: count as u16,
            ..Default::default()
        };
        for (gap, n) in bins.into_iter().enumerate() {
            if n == 0 {
                continue;
            }
            if total * 100 < count * 95 {
                summary.p95_ms = gap as u8;
            }
            if total * 100 < count * 99 {
                summary.p99_ms = gap as u8;
            }
            summary.max_ms = gap as u8;
            total += n as usize;
        }
        summary
    }
}

pub(super) struct Sampler {
    motion: [Cadence; 2],
    pressure: Pressure,
    last: Instant,
    tx: u64,
    rx: u64,
    input_peak: usize,
    peaks: VecDeque<(Instant, usize)>,
}

impl Sampler {
    pub fn new() -> Self {
        Self {
            motion: Default::default(),
            pressure: Pressure::default(),
            last: Instant::now(),
            tx: 0,
            rx: 0,
            input_peak: 0,
            peaks: VecDeque::new(),
        }
    }

    pub fn motion(&mut self, incoming: bool, kind: &str) {
        if kind == "k.mm" || kind.starts_with("kvm.") {
            self.motion[usize::from(incoming)].observe(kind, Instant::now());
        }
    }

    // Include the message in hand. Before dispatch it has just been taken
    // off the input queue. At WSS handoff it has not yet entered the writer
    // queue. Either can fill while the other stays empty.
    pub fn input_queue(&mut self, traffic: &Traffic, waiting: usize) {
        let depth = (waiting + 1).min(64);
        if depth <= self.input_peak {
            return;
        }
        let previous = Pressure::queue_level(self.input_peak);
        self.input_peak = depth;
        let level = Pressure::queue_level(depth);
        // The relay owns all pressure updates. Slow bulk writers immediately
        // on threshold crossings, without advancing the heartbeat clock or
        // lowering the previous sample's level before normal recovery.
        if level > previous && level > self.pressure.level {
            traffic.pressure.store(level, Relaxed);
        }
    }

    pub fn deadline(&self) -> Instant {
        self.last + Duration::from_secs(1)
    }

    pub fn publish(
        &mut self,
        events: &Sender<Event>,
        traffic: &Traffic,
        beat: &Heartbeat,
        lane: Option<&Lane>,
        fast_files: Option<&str>,
    ) {
        let now = Instant::now();
        let interval = now - self.last;
        let pending_ms = beat
            .pending
            .borrow()
            .front()
            .map(|(_, at)| (now - *at).as_millis() as u64);
        let heartbeat_pressure = self.pressure.sample(
            beat,
            pending_ms.unwrap_or_default(),
            self.input_peak,
            interval,
        );
        traffic.pressure.store(self.pressure.level, Relaxed);
        let secs = interval.as_secs_f64();
        self.last = now;
        let (udp_tx, udp_rx, input_udp) = lane.map(Lane::stats).unwrap_or_default();
        let tx_bytes = traffic.tx.load(Relaxed) + udp_tx;
        let rx_bytes = traffic.rx.load(Relaxed) + udp_rx;
        let tx_bps = ((tx_bytes - self.tx) as f64 / secs).round() as u64;
        let rx_bps = ((rx_bytes - self.rx) as f64 / secs).round() as u64;
        self.tx = tx_bytes;
        self.rx = rx_bytes;
        let input_peak = std::mem::take(&mut self.input_peak);
        // Only keep non-zero peaks that can still become the rolling maximum.
        while self
            .peaks
            .front()
            .is_some_and(|(at, _)| now - *at >= Duration::from_secs(60))
        {
            self.peaks.pop_front();
        }
        if input_peak != 0 {
            while self
                .peaks
                .back()
                .is_some_and(|(_, peak)| *peak <= input_peak)
            {
                self.peaks.pop_back();
            }
            self.peaks.push_back((now, input_peak));
        }
        // Never accumulate obsolete samples behind connection or pairing events.
        if events.is_empty() {
            let path = traffic.file.load(Relaxed);
            let file_channel = match path {
                WSS | FOLDER_WSS => Some("wss"),
                FX => Some("fx"),
                FX2 => Some("fx2"),
                _ => None,
            };
            let (rtt_p50_ms, rtt_p95_ms, rtt_samples) = beat.percentiles(now);
            let (udp_p50_ms, udp_p95_ms, udp_samples) =
                lane.map(|l| l.probes.percentiles(now)).unwrap_or_default();
            let _ = events.try_send(Event::Stats(Stats {
                sampled_at: Some(now.into_std()),
                udp_p50_ms,
                udp_p95_ms,
                udp_samples,
                moves_merged: lane.map_or(0, |l| l.merged),
                motion_out: self.motion[0].snapshot(now),
                motion_in: self.motion[1].snapshot(now),
                rtt_p50_ms,
                rtt_p95_ms,
                rtt_samples,
                input_peak,
                input_peak_60s: self.peaks.front().map_or(0, |&(_, peak)| peak),
                rtt_ms: beat.rtt(),
                jitter_ms: beat.rtt().and(beat.jitter.get()),
                pending_ms,
                pressure: self.pressure.level,
                heartbeat_pressure,
                pressure_secs: self.pressure.limited.as_secs(),
                tx_bps,
                rx_bps,
                tx_bytes,
                rx_bytes,
                input_udp,
                input_fallback: lane.is_some() && !input_udp,
                file_channel,
                file_fallback: path != FOLDER_WSS
                    && file_channel.is_some()
                    && fast_files.is_some()
                    && file_channel != fast_files,
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cadence_ignores_idle_handoffs_and_keeps_tail_percentiles() {
        let mut c = Cadence::default();
        let mut now = Instant::now();
        c.observe("k.mm", now);
        now += Duration::from_secs(1);
        c.observe("k.mm", now);
        c.observe("kvm.home", now);
        now += Duration::from_millis(110);
        c.observe("k.mm", now);
        for gap in [2; 95].into_iter().chain([10, 10, 10, 10, 80]) {
            now += Duration::from_millis(gap);
            c.observe("k.mm", now);
        }
        assert_eq!(
            c.snapshot(now),
            MotionGaps {
                count: 100,
                p95_ms: 2,
                p99_ms: 10,
                max_ms: 80
            }
        );
        for _ in 0..600 {
            now += Duration::from_micros(1400);
            c.observe("k.mm", now);
        }
        assert_eq!(c.snapshot(now).count, 512);
        assert_eq!(c.snapshot(now).max_ms, 2);
        assert_eq!(
            c.snapshot(now + Duration::from_secs(60)),
            MotionGaps::default()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn congested_writer_survives_interruption_and_preserves_file_order() {
        use super::super::schedule::Writer;
        use serde_json::json;
        let (tx, rx) = flume::bounded(4);
        let traffic = Traffic::default();
        traffic.pressure.store(2, Relaxed);
        let mut writer = Writer::default();
        let part = |seq| json!({"t":"folder.chunk","seq":seq});
        // Put the slot well in the future so this assertion does not
        // depend on CI scheduling latency. Recovery below cancels it.
        writer.sent(&part(0), 65536, Instant::now() + Duration::from_secs(10), 2);
        tx.send(part(1)).unwrap();
        // Poll the bulk arm, then let a key release interrupt its wait.
        tokio::select! {
            biased;
            _ = writer.next(&rx, &traffic) => panic!("bulk bypassed pacing"),
            _ = std::future::ready(()) => {}
        }
        assert!(rx.is_empty());
        assert!(!writer.ready(&rx, &traffic));
        tx.send(part(2)).unwrap();
        let text = json!({"t":"clip","text":"hello"});
        tx.send(text.clone()).unwrap();
        assert_eq!(writer.next(&rx, &traffic).await.unwrap(), text);
        traffic.pressure.store(0, Relaxed);
        assert_eq!(writer.next(&rx, &traffic).await.unwrap(), part(1));
        assert_eq!(writer.next(&rx, &traffic).await.unwrap(), part(2));
    }

    #[test]
    fn input_backlog_limits_bulk_before_the_next_sample_and_recovers_on_replies() {
        let mut s = Sampler::new();
        let traffic = Traffic::default();
        let beat = Heartbeat::default();
        let (events, rx) = flume::bounded(1);
        // Count one handoff at each stage, never add both depths together.
        s.input_queue(&traffic, 10);
        s.input_queue(&traffic, 10);
        assert_eq!(traffic.pressure(), 0);
        s.input_queue(&traffic, 11);
        assert_eq!(traffic.pressure(), 1);
        s.input_queue(&traffic, 30);
        assert_eq!(traffic.pressure(), 1);
        s.input_queue(&traffic, 31);
        assert_eq!(traffic.pressure(), 2);
        s.input_queue(&traffic, 64);
        s.input_queue(&traffic, 0);
        assert_eq!(s.input_peak, 64);
        assert_eq!(traffic.pressure(), 2);
        assert!(rx.is_empty());
        s.publish(&events, &traffic, &beat, None, None);
        let Event::Stats(first) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!((first.input_peak, first.pressure), (64, 2));
        assert_eq!(first.sampled_at, Some(s.last.into_std()));
        // A weaker burst cannot override the preceding congestion level.
        s.input_queue(&traffic, 11);
        assert_eq!(traffic.pressure(), 2);
        s.publish(&events, &traffic, &beat, None, None);
        assert_eq!(traffic.pressure(), 2);
        let now = Instant::now();
        for (i, expected) in [2, 2, 1, 1, 1, 0].into_iter().enumerate() {
            beat.latest
                .set(Some((now + Duration::from_millis(i as u64), 1)));
            s.publish(&events, &traffic, &beat, None, None);
            assert_eq!(traffic.pressure(), expected);
        }
    }

    #[test]
    fn samples_distinguish_local_pressure_from_heartbeat_and_recovery() {
        let mut sampler = Sampler::new();
        let traffic = Traffic::default();
        let beat = Heartbeat::default();
        let (events, rx) = flume::bounded(1);
        let mut observe = |waiting, rtt| {
            sampler.input_queue(&traffic, waiting);
            beat.latest.set(Some((Instant::now(), rtt)));
            sampler.publish(&events, &traffic, &beat, None, None);
            let Event::Stats(s) = rx.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(traffic.pressure(), s.pressure);
            (s.pressure, s.heartbeat_pressure, s.input_pressure())
        };
        assert_eq!(observe(11, 4), (1, 0, 1));
        assert_eq!(observe(31, 4), (2, 0, 2));
        assert_eq!(observe(0, 4), (2, 0, 0));
        assert_eq!(observe(0, 500), (2, 2, 0));
        assert_eq!(observe(31, 500), (2, 2, 2));
    }

    #[test]
    fn pressure_tracks_fresh_replies_not_repeated_samples_or_old_peaks() {
        let mut pressure = Pressure::default();
        let beat = Heartbeat::default();
        let sample = Duration::from_secs(1);
        let mut instant = Instant::now();
        let mut reply = |ms| {
            instant += Duration::from_millis(10);
            beat.latest.set(Some((instant, ms)));
            beat.history.borrow_mut().push_back((instant, ms));
        };
        reply(8);
        pressure.sample(&beat, 0, 0, sample);
        assert_eq!(pressure.level, 0);
        reply(85);
        pressure.sample(&beat, 0, 0, sample);
        assert_eq!(pressure.level, 1);
        pressure.sample(&beat, 1900, 0, sample);
        assert_eq!(pressure.level, 2);
        for _ in 0..4 {
            pressure.sample(&beat, 0, 0, sample);
        }
        assert_eq!(pressure.level, 2);
        for expected in [2, 2, 1, 1, 1, 0] {
            reply(8);
            pressure.sample(&beat, 0, 0, sample);
            assert_eq!(pressure.level, expected);
        }
        assert_eq!(pressure.limited.as_secs(), 11);
        pressure.sample(&beat, 0, 36, sample);
        assert_eq!(pressure.level, 2);
    }

    #[test]
    fn invalid_heartbeat_cannot_change_pressure_and_busy_ui_cannot_block_it() {
        let mut sampler = Sampler::new();
        let (events, _rx) = flume::bounded(1);
        events.try_send(Event::Status("busy".into())).unwrap();
        let traffic = Traffic::default();
        let beat = Heartbeat::default();
        let now = Instant::now();
        beat.pending
            .borrow_mut()
            .push_back((12, now - Duration::from_secs(2)));
        beat.pong(99);
        assert_eq!(beat.rtt(), None);
        sampler.publish(&events, &traffic, &beat, None, None);
        assert_eq!(traffic.pressure(), 2);
        beat.pong(12);
        beat.ping(13);
        beat.pong(13);
        assert!(beat.jitter.get().unwrap() >= 1900);
        assert!(beat.pending.borrow().is_empty());
    }

    #[test]
    fn percentile_uses_valid_fresh_samples_only() {
        let beat = Heartbeat::default();
        let now = Instant::now();
        let mut history = beat.history.borrow_mut();
        history.push_back((now - Duration::from_secs(60), 9999));
        for ms in (1..=20).rev() {
            history.push_back((now, ms));
        }
        drop(history);
        assert_eq!(beat.percentiles(now), (Some(10), Some(19), 20));
        assert_eq!(
            beat.percentiles(now + Duration::from_secs(60)),
            (None, None, 0)
        );
    }

    #[test]
    fn queue_peak_survives_skipped_updates_and_expires() {
        let mut sampler = Sampler::new();
        let (events, rx) = flume::bounded(1);
        let sample = |sampler: &mut Sampler, peak| {
            sampler.input_peak = peak;
            sampler.publish(
                &events,
                &Traffic::default(),
                &Heartbeat::default(),
                None,
                None,
            );
        };
        events.try_send(Event::Status("busy".into())).unwrap();
        sample(&mut sampler, 61);
        assert!(matches!(rx.try_recv(), Ok(Event::Status(_))));
        sample(&mut sampler, 3);
        let Event::Stats(s) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!((s.input_peak, s.input_peak_60s), (3, 61));
        sampler.peaks.front_mut().unwrap().0 -= Duration::from_secs(60);
        sample(&mut sampler, 0);
        let Event::Stats(s) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!((s.input_peak, s.input_peak_60s), (0, 3));
    }

    #[test]
    fn stale_or_unsolicited_pongs_do_not_create_latency_samples() {
        let beat = Heartbeat::default();
        beat.ping(42);
        beat.pong(43);
        assert_eq!(beat.rtt(), None);
        beat.ping(44);
        beat.pong(44);
        let matched = beat.latest.get().unwrap();
        beat.pong(42);
        beat.pong(44);
        assert_eq!(beat.latest.get(), Some(matched));
        beat.latest.set(Some((Instant::now() - SILENCE, 20)));
        assert_eq!(beat.rtt(), None);
    }

    #[test]
    fn samples_skip_busy_ui_and_track_real_rates_and_fallback() {
        let traffic = Traffic::default();
        let beat = Heartbeat::default();
        let mut sampler = Sampler::new();
        let (events, rx) = flume::bounded(1);
        let mut sample = || {
            sampler.last = Instant::now() - Duration::from_secs(2);
            sampler.publish(&events, &traffic, &beat, None, Some("fx2"));
        };
        events.try_send(Event::Status("busy".into())).unwrap();
        traffic.https(true, 4096, true);
        sample();
        assert!(matches!(rx.try_recv(), Ok(Event::Status(_))));
        traffic.wss(false, 2000, "file.chunk");
        sample();
        let Event::Stats(s) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!((s.tx_bytes, s.rx_bytes, s.tx_bps), (4096, 2000, 0));
        assert!((990..=1000).contains(&s.rx_bps));
        assert_eq!(s.file_channel, Some("wss"));
        assert!(s.file_fallback);
        traffic.https(true, 1000, false);
        sample();
        let Event::Stats(s) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(s.file_channel, Some("fx"));
        assert!(s.file_fallback);
        assert_eq!(s.rx_bps, 0);
    }
}
