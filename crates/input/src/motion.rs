//! A single relative displacement per route. Send immediately when the
//! source drains; even a continuously busy input queue gets a turn every ms.
use serde_json::Value;
use std::time::{Duration, Instant};

const BURST: Duration = Duration::from_millis(1);
const RETRY: Duration = Duration::from_millis(2);
const MAX_HOLD: Duration = Duration::from_millis(16);
const LIMIT: f64 = 65536.;

pub(super) fn delta(m: &Value) -> Option<[f64; 2]> {
    let axis = |k: &str| m[k].as_f64().filter(|v| v.abs() <= LIMIT);
    Some([axis("dx")?, axis("dy")?])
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

    pub fn deadline(&self) -> Option<Instant> {
        self.retry.or_else(|| self.first.map(|t| t + BURST))
    }

    // A GATT connection sends in intervals. Schedule one wake per batch,
    // rather than polling the normal network queue every two milliseconds.
    pub fn batch_for_bluetooth(&mut self) {
        self.retry = self.first.map(|t| t + MAX_HOLD);
    }

    pub fn due(&mut self, now: Instant, busy: bool, congested: bool) -> bool {
        let Some(first) = self.first else {
            return false;
        };
        if self.retry.is_some_and(|t| now < t) || (busy && now < first + BURST) {
            return false;
        }
        // Only defer moves, never the click/key following them. Retrying
        // must not slide the deadline or block heartbeats and disconnection.
        if congested && now < first + MAX_HOLD {
            self.retry = Some((now + RETRY).min(first + MAX_HOLD));
            return false;
        }
        true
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
    fn first_idle_turn_or_bounded_burst() {
        let now = Instant::now();
        let mut moves = Motion::default();
        moves.add([0.25, 1.], now);
        assert!(moves.due(now, false, false));
        for i in 1..8 {
            let t = now + Duration::from_micros(i * 125);
            moves.add([0.25, -1.], t);
            assert!(!moves.due(t, true, false));
        }
        assert!(moves.due(now + BURST, true, false));
        assert_eq!(moves.take(), Some([2., -6.]));
        assert!(moves.deadline().is_none());
    }

    #[test]
    fn congestion_deadline_never_slides_and_a_fence_can_flush_early() {
        let now = Instant::now();
        let mut moves = Motion::default();
        for i in 0..16 {
            let t = now + Duration::from_millis(i);
            moves.add([1., -1.], t);
            assert!(!moves.due(t, false, true));
        }
        assert!(moves.due(now + MAX_HOLD, true, true));
        assert_eq!(moves.take(), Some([16., -16.]));
        moves.add([2., 0.], now);
        assert!(!moves.due(now, false, true));
        assert_eq!(moves.take(), Some([2., 0.]));
        assert!(moves.take().is_none());
        assert!(delta(&json!({"dx":0, "dy":65537})).is_none());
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
            assert!(!moves.due(t, false, false));
        }
        assert_eq!(moves.take(), Some([10., 0.]));
        assert_eq!(moves.deadline(), None);
    }
}
