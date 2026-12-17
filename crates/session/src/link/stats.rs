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
    pub rtt_ms: Option<u64>,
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
}

impl Traffic {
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
    latest: std::cell::Cell<Option<(Instant, u64)>>,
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
        let mut pending = self.pending.borrow_mut();
        if let Some(i) = pending.iter().position(|(sent, _)| *sent == ts) {
            let now = Instant::now();
            let elapsed = now - pending[i].1;
            pending.drain(..=i);
            if elapsed < SILENCE {
                self.latest.set(Some((now, elapsed.as_millis() as u64)));
            }
        }
    }

    fn rtt(&self) -> Option<u64> {
        self.latest
            .get()
            .filter(|(t, _)| t.elapsed() < SILENCE)
            .map(|(_, ms)| ms)
    }
}

pub(super) struct Sampler {
    last: Instant,
    tx: u64,
    rx: u64,
}

impl Sampler {
    pub fn new() -> Self {
        Self {
            last: Instant::now(),
            tx: 0,
            rx: 0,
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
        let secs = (now - self.last).as_secs_f64();
        self.last = now;
        let (udp_tx, udp_rx, input_udp) = lane.map(Lane::stats).unwrap_or_default();
        let tx_bytes = traffic.tx.load(Relaxed) + udp_tx;
        let rx_bytes = traffic.rx.load(Relaxed) + udp_rx;
        let tx_bps = ((tx_bytes - self.tx) as f64 / secs).round() as u64;
        let rx_bps = ((rx_bytes - self.rx) as f64 / secs).round() as u64;
        self.tx = tx_bytes;
        self.rx = rx_bytes;
        // Never accumulate obsolete samples behind connection or pairing events.
        if events.is_empty() {
            let path = traffic.file.load(Relaxed);
            let file_channel = match path {
                WSS | FOLDER_WSS => Some("wss"),
                FX => Some("fx"),
                FX2 => Some("fx2"),
                _ => None,
            };
            let _ = events.try_send(Event::Stats(Stats {
                rtt_ms: beat.rtt(),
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
