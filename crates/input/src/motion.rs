//! A single relative displacement per route. Send immediately when the
//! source drains; even a continuously busy input queue gets a turn every ms.
use super::Side;
use serde_json::Value;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const BURST: Duration = Duration::from_millis(1);
const RETRY: Duration = Duration::from_millis(2);
const MAX_HOLD: Duration = Duration::from_millis(16);
const LIMIT: f64 = 65536.;
const MOVE_BACKLOG: usize = 8;
const CONTROL_RESERVE: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Pressure {
    Ready,
    Merge,
    Reserved,
}

impl Pressure {
    pub fn on(queue: &flume::Sender<Value>) -> Self {
        let depth = queue.len();
        if depth < MOVE_BACKLOG {
            Self::Ready
        } else if queue
            .capacity()
            .is_some_and(|cap| cap.saturating_sub(depth) <= CONTROL_RESERVE)
        {
            Self::Reserved
        } else {
            Self::Merge
        }
    }
}

pub(super) fn delta(m: &Value) -> Option<[f64; 2]> {
    let axis = |k: &str| m[k].as_f64().filter(|v| v.abs() <= LIMIT);
    Some([axis("dx")?, axis("dy")?])
}

// Only the local capture stream feeds this detector. Bucket samples to
// keep even high-polling-rate mice bounded to eight entries per route.
#[derive(Default)]
pub(super) struct FastPush {
    buckets: VecDeque<(Instant, f64, u8)>,
}

impl FastPush {
    const WINDOW: Duration = Duration::from_millis(120);
    const BUCKET: Duration = Duration::from_millis(16);

    pub fn reset(&mut self) {
        self.buckets.clear();
    }

    pub fn observe(&mut self, side: Side, [dx, dy]: [f64; 2], now: Instant) {
        let (forward, across) = match side {
            Side::Left => (dx, dy),
            Side::Right => (-dx, dy),
            Side::Top => (dy, dx),
            Side::Bottom => (-dy, dx),
        };
        if forward <= 0. || forward < across.abs() {
            self.reset();
            return;
        }
        while self
            .buckets
            .front()
            .is_some_and(|(at, ..)| now.duration_since(*at) > Self::WINDOW)
        {
            self.buckets.pop_front();
        }
        if let Some((at, distance, samples)) = self.buckets.back_mut()
            && now.duration_since(*at) < Self::BUCKET
        {
            *distance += forward;
            *samples = samples.saturating_add(1);
        } else {
            self.buckets.push_back((now, forward, 1));
        }
    }

    pub fn qualifies(&self, now: Instant) -> bool {
        let mut distance = 0.;
        let mut samples = 0u16;
        for &(at, delta, count) in &self.buckets {
            if now.duration_since(at) <= Self::WINDOW {
                distance += delta;
                samples += u16::from(count);
            }
        }
        samples >= 2 && distance >= 120.
    }
}

#[derive(Default)]
pub(super) struct Motion {
    sum: [f64; 2],
    first: Option<Instant>,
    retry: Option<Instant>,
}

impl Motion {
    pub fn add(&mut self, delta: [f64; 2], now: Instant) {
        self.first.get_or_insert(now);
        for (total, step) in self.sum.iter_mut().zip(delta) {
            *total = (*total + step).clamp(-LIMIT, LIMIT);
        }
    }

    // A loaded receiver can see several moves in one worker turn. Do not
    // cancel a quick reversal or straighten a corner before native injection.
    pub fn turns(&self, [dx, dy]: [f64; 2]) -> bool {
        let [x, y] = self.sum;
        x * dx < 0. || y * dy < 0. || (x * dy - y * dx).abs() > (x * dx + y * dy) * 0.5
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.retry.or_else(|| self.first.map(|t| t + BURST))
    }

    // A GATT connection sends in intervals. Schedule one wake per batch,
    // rather than polling the normal network queue every two milliseconds.
    pub fn batch_for_bluetooth(&mut self) {
        self.retry = self.first.map(|t| t + MAX_HOLD);
    }

    // Both queries acquire queue locks. During a high-rate burst we only
    // need to inspect the output at a candidate flush, and neither queue
    // needs polling before a scheduled retry.
    pub fn due(
        &mut self,
        now: Instant,
        busy: impl FnOnce() -> bool,
        pressure: impl FnOnce() -> Pressure,
    ) -> bool {
        let Some(first) = self.first else {
            return false;
        };
        if self.retry.is_some_and(|t| now < t) || (now < first + BURST && busy()) {
            return false;
        }
        // Only defer moves, never the click/key following them. Keep the
        // last FIFO slots available for heartbeats and release events even
        // after the usual coalescing limit, at either end of the route.
        match pressure() {
            Pressure::Ready => return true,
            Pressure::Reserved => self.retry = Some(now + RETRY),
            Pressure::Merge if now >= first + MAX_HOLD => return true,
            Pressure::Merge => self.retry = Some((now + RETRY).min(first + MAX_HOLD)),
        }
        false
    }

    pub fn take(&mut self) -> Option<[f64; 2]> {
        let sum = std::mem::take(self).sum;
        (sum != [0.; 2]).then_some(sum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fast_push_is_directional_bounded_and_expires() {
        let start = Instant::now();
        for (side, sign) in [(Side::Top, 1.), (Side::Bottom, -1.)] {
            let mut push = FastPush::default();
            for i in 0..200 {
                push.observe(side, [0., sign * 2.], start + Duration::from_millis(i));
                assert!(push.buckets.len() <= 8);
            }
            assert!(push.qualifies(start + Duration::from_millis(200)));
            assert!(!push.qualifies(start + Duration::from_millis(330)));
            push.observe(side, [0., -sign], start + Duration::from_millis(331));
            assert!(push.buckets.is_empty());
        }
    }

    #[test]
    fn first_idle_turn_or_bounded_burst() {
        let now = Instant::now();
        let mut moves = Motion::default();
        moves.add([0.25, 1.], now);
        assert!(moves.due(now, || false, || Pressure::Ready));
        for i in 1..8 {
            let t = now + Duration::from_micros(i * 125);
            moves.add([0.25, -1.], t);
            assert!(!moves.due(t, || true, || Pressure::Ready));
        }
        assert!(moves.due(now + BURST, || true, || Pressure::Ready));
        assert_eq!(moves.take(), Some([2., -6.]));
        assert!(moves.deadline().is_none());
    }

    #[test]
    fn high_rate_burst_polls_output_once_and_retries_without_polling() {
        let mut moves = Motion::default();
        let start = Instant::now();
        let mut checks = 0;
        for i in 0..24 {
            let now = start + Duration::from_micros(i * 125);
            moves.add([1., 0.], now);
            assert!(!moves.due(
                now,
                || {
                    assert!(i < 8);
                    true
                },
                || {
                    checks += 1;
                    Pressure::Merge
                }
            ));
        }
        assert_eq!(checks, 1);
        assert!(moves.due(start + BURST + RETRY, || panic!(), || Pressure::Ready));
        assert_eq!(moves.take(), Some([24., 0.]));
    }

    #[test]
    fn congestion_deadline_never_slides_and_a_fence_can_flush_early() {
        let now = Instant::now();
        let mut moves = Motion::default();
        for i in 0..16 {
            let t = now + Duration::from_millis(i);
            moves.add([1., -1.], t);
            assert!(!moves.due(t, || false, || Pressure::Merge));
        }
        assert!(moves.due(now + MAX_HOLD, || true, || Pressure::Merge));
        assert_eq!(moves.take(), Some([16., -16.]));
        moves.add([2., 0.], now);
        assert!(!moves.due(now, || false, || Pressure::Merge));
        assert_eq!(moves.take(), Some([2., 0.]));
        assert!(moves.take().is_none());
        assert!(delta(&json!({"dx":0, "dy":65537})).is_none());
    }

    #[test]
    fn pressure_retry_preserves_the_last_displacement_until_capacity_returns() {
        let mut moves = Motion::default();
        let start = Instant::now();
        moves.add([5., 2.], start);
        let full = start + MAX_HOLD;
        assert!(!moves.due(full, || true, || Pressure::Reserved));
        moves.add([-1., 3.], full + BURST);
        assert_eq!(moves.deadline(), Some(full + RETRY));
        assert!(moves.due(full + RETRY, || false, || Pressure::Ready));
        assert_eq!(moves.take(), Some([4., 5.]));
        assert!(moves.deadline().is_none());
    }

    #[test]
    fn bluetooth_batches_keep_the_first_deadline_and_allow_early_clicks() {
        let mut moves = Motion::default();
        let now = Instant::now();
        for n in 0..10 {
            let t = now + Duration::from_millis(n);
            moves.add([1., 0.], t);
            moves.batch_for_bluetooth();
            assert_eq!(moves.deadline(), Some(now + MAX_HOLD));
            assert!(!moves.due(t, || false, || Pressure::Ready));
        }
        assert_eq!(moves.take(), Some([10., 0.]));
        assert_eq!(moves.deadline(), None);
    }
}
