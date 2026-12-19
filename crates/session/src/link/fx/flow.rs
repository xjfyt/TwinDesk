//! Keep all HTTPS range writers on one session budget. Reserve a short
//! timeslot without holding a lock across network I/O or an async wait.
use super::*;
use std::sync::Mutex;
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    time::{Instant, sleep_until},
};

#[derive(Default)]
struct Clock {
    next: Option<Instant>,
    congested: Option<Instant>,
}

impl Clock {
    // Never build up credit while the socket is blocked. A slow write
    // already consumed its timeslot, so its successor can proceed immediately.
    fn reserve(&mut self, now: Instant, pressure: u8, len: usize) -> (Instant, usize) {
        let rate = if pressure == 1 {
            self.congested = None;
            8 * MIB
        } else {
            if self
                .next
                .is_none_or(|next| now.saturating_duration_since(next) >= Duration::from_secs(1))
            {
                self.congested = None;
            }
            match (now - *self.congested.get_or_insert(now)).as_secs() {
                0 => 2 * MIB,
                1..=2 => MIB,
                _ => MIB / 2,
            }
        };
        let len = len.min(16 * 1024);
        let at = self.next.unwrap_or(now).max(now);
        self.next = Some(at + Duration::from_nanos(len as u64 * 1_000_000_000 / rate));
        (at, len)
    }
}

pub(super) struct Flow {
    traffic: Arc<Traffic>,
    clock: Mutex<Clock>,
}

impl Flow {
    pub fn new(traffic: Arc<Traffic>) -> Self {
        Self {
            traffic,
            clock: Mutex::default(),
        }
    }

    pub async fn write(
        &self,
        stream: &mut (impl AsyncWrite + Unpin),
        mut data: &[u8],
        v2: bool,
        hold: Option<&watch::Receiver<bool>>,
        progress: Option<&Progress>,
    ) -> Result<()> {
        while !data.is_empty() {
            let pressure = self.traffic.pressure();
            let len = if pressure == 0 {
                data.len()
            } else {
                let (at, n) =
                    self.clock
                        .lock()
                        .unwrap()
                        .reserve(Instant::now(), pressure, data.len());
                if at > Instant::now() {
                    sleep_until(at).await;
                }
                n
            };
            let mut part = &data[..len];
            while !part.is_empty() {
                let n = gated_io(hold.cloned(), progress, stream.write(part)).await??;
                ensure!(n > 0, "文件连接已关闭");
                if let Some(progress) = progress {
                    progress.advance();
                }
                self.traffic.https(true, n, v2);
                part = &part[n..];
            }
            data = &data[len..];
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[test]
    fn writers_share_slots_and_never_catch_up_after_a_stall() {
        let mut clock = Clock::default();
        let now = Instant::now();
        for i in 0..4 {
            let (at, n) = clock.reserve(now, 2, CHUNK);
            assert_eq!(n, 16 * 1024);
            assert_eq!(at - now, Duration::from_nanos(i * 7_812_500));
        }
        // A slow socket consumed its slot. Sustained congestion reduces
        // the rate at one and three seconds, and recovery resets the ramp.
        for i in 1..=6 {
            let t = now + Duration::from_millis(i * 500);
            assert_eq!(clock.reserve(t, 2, CHUNK).0, t);
            let nanos = match i {
                1 => 7_812_500,
                2..=5 => 15_625_000,
                _ => 31_250_000,
            };
            assert_eq!(clock.next.unwrap() - t, Duration::from_nanos(nanos));
        }
        let fresh = now + Duration::from_secs(5);
        assert_eq!(clock.reserve(fresh, 1, CHUNK).0, fresh);
        assert_eq!(clock.next.unwrap() - fresh, Duration::from_nanos(1_953_125));
        assert!(clock.congested.is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn paused_range_writer_restarts_without_repeating_short_writes() {
        let flow = Flow::new(Arc::default());
        let (mut sender, mut receiver) = tokio::io::duplex(2);
        let (tx, gate) = watch::channel(true);
        let mut write = std::pin::pin!(flow.write(&mut sender, b"abcdef", true, Some(&gate), None));
        assert!(futures_util::poll!(&mut write).is_pending());
        let mut buf = [0; 6];
        assert!(futures_util::poll!(std::pin::pin!(receiver.read(&mut buf))).is_pending());
        tx.send(false).unwrap();
        let (sent, received) = tokio::join!(&mut write, receiver.read_exact(&mut buf));
        sent.unwrap();
        received.unwrap();
        assert_eq!(&buf, b"abcdef");
    }
}
