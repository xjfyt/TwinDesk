//! One monotonically increasing event sequence per direction, move totals per crossing.
use super::super::wire::kind;
use super::MAX_BURST;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

pub(super) fn event(t: &str) -> bool {
    matches!(
        t,
        "k.md" | "k.mu" | "k.kd" | "k.ku" | "k.wh" | "k.ge" | "k.mod"
    )
}

pub(super) fn number(field: &Value) -> Option<u32> {
    field.as_u64()?.try_into().ok()
}

#[derive(Default, Clone, Copy)]
pub(super) struct Move {
    pub route: u32,
    pub mn: u32,
    pub es: u32,
    pub x: f64,
    pub y: f64,
}

impl Move {
    pub fn bytes(self) -> [u8; 28] {
        let mut b = [0; 28];
        b[..4].copy_from_slice(&self.route.to_le_bytes());
        b[4..8].copy_from_slice(&self.mn.to_le_bytes());
        b[8..12].copy_from_slice(&self.es.to_le_bytes());
        b[12..20].copy_from_slice(&self.x.to_le_bytes());
        b[20..].copy_from_slice(&self.y.to_le_bytes());
        b
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != 28 {
            return None;
        }
        let x = f64::from_le_bytes(b[12..20].try_into().ok()?);
        let y = f64::from_le_bytes(b[20..].try_into().ok()?);
        (x.is_finite() && y.is_finite()).then_some(Self {
            route: u32::from_le_bytes(b[..4].try_into().ok()?),
            mn: u32::from_le_bytes(b[4..8].try_into().ok()?),
            es: u32::from_le_bytes(b[8..12].try_into().ok()?),
            x,
            y,
        })
    }

    fn fence(msg: &Value) -> Option<Self> {
        Some(Self {
            route: number(&msg["route"])?,
            mn: number(&msg["mn"])?,
            es: 0,
            x: msg["mc"][0].as_f64()?,
            y: msg["mc"][1].as_f64()?,
        })
    }

    pub fn stamp(self, msg: &mut Value) {
        msg["mn"] = self.mn.into();
        msg["mc"] = json!([self.x, self.y]);
        msg["route"] = self.route.into();
    }
}

// Only reorder authenticated totals that were already in the socket in
// this read. Once Order consumes a later total it cannot recover a corner
// from a lower sequence without replaying movement.
#[derive(Default)]
pub(super) struct Burst {
    moves: [Move; MAX_BURST],
    len: usize,
}

impl Burst {
    pub fn push(&mut self, m: Move) {
        self.moves[self.len] = m;
        self.len += 1;
    }

    pub fn flush(&mut self, order: &mut Order, out: &mut Vec<Value>) -> u64 {
        let moves = &mut self.moves[..std::mem::take(&mut self.len)];
        moves.sort_unstable_by_key(|m| (m.route, m.mn, m.es));
        let mut pending = None;
        let mut merged = 0;
        for &m in moves.iter() {
            if let Some(step) = order.accept(m) {
                merged += step.append(&mut pending, out);
            }
        }
        if let Some(step) = pending {
            step.emit(out);
        }
        merged
    }
}

// Only combine already received, nearly straight steps. Keep corners,
// reversals and large jumps distinct so a drag can still hit an edge.
struct Step {
    route: u32,
    dx: f64,
    dy: f64,
}

impl Step {
    fn append(self, pending: &mut Option<Self>, out: &mut Vec<Value>) -> u64 {
        if pending.as_mut().is_some_and(|step| step.merge(&self)) {
            return 1;
        }
        if let Some(step) = pending.replace(self) {
            step.emit(out);
        }
        0
    }

    fn merge(&mut self, next: &Self) -> bool {
        let (dx, dy) = (self.dx + next.dx, self.dy + next.dy);
        let dot = self.dx * next.dx + self.dy * next.dy;
        let cross = self.dx * next.dy - self.dy * next.dx;
        if self.route != next.route
            || self.dx * next.dx < 0.
            || self.dy * next.dy < 0.
            || cross.abs() > dot * 0.5
            || dx.abs().max(dy.abs()) > 128.
        {
            return false;
        }
        self.dx = dx;
        self.dy = dy;
        true
    }

    fn emit(self, out: &mut Vec<Value>) {
        out.push(json!({"t":"k.mm","route":self.route,"dx":self.dx,"dy":self.dy}));
    }
}

#[derive(Default)]
pub(super) struct Order {
    current: Move,
    latest_route: u32,
    done: u32,
    held: BTreeMap<u32, Value>,
    waiting: VecDeque<Move>,
    early: Option<Move>,
}

impl Order {
    pub fn active(&self) -> bool {
        self.current.route != 0
    }

    // The authenticated bundle lists the sequence before the JSON body.
    // Repeated tail packets and the overlapping four-event window normally
    // contain mostly events we have already applied or buffered.
    pub fn needs_udp_event(&self, es: u32) -> bool {
        self.active() && es > self.done && es - self.done <= 512 && !self.held.contains_key(&es)
    }

    pub fn stop(&mut self, route: u32) {
        if route >= self.current.route {
            self.current = Move::default();
            self.waiting.clear();
        }
        self.latest_route = self.latest_route.max(route);
    }

    fn step(&mut self, m: Move) -> Option<Step> {
        if !self.active() || m.route != self.current.route || m.mn <= self.current.mn {
            return None;
        }
        let (dx, dy) = (m.x - self.current.x, m.y - self.current.y);
        // Ignore an uninjectable jump, but consume its sequence and rebase
        // the running total. Otherwise subsequent small steps can remain
        // frozen until the pointer moves an entire screenful in reverse.
        self.current = m;
        if dx.abs() > 65536. || dy.abs() > 65536. {
            return None;
        }
        (dx != 0. || dy != 0.).then_some(Step {
            route: m.route,
            dx,
            dy,
        })
    }

    fn apply(&mut self, m: Move, out: &mut Vec<Value>) {
        if let Some(step) = self.step(m) {
            step.emit(out);
        }
    }

    fn accept(&mut self, m: Move) -> Option<Step> {
        if m.route > self.latest_route {
            if self.early.is_none_or(|e| e.route != m.route || e.mn < m.mn) {
                self.early = Some(m);
            }
        } else if m.route == self.current.route && m.es > self.done {
            // Keep at most one burst across all missing events. Dropping
            // older totals still preserves the net movement at each fence.
            if let Err(mut i) = self
                .waiting
                .binary_search_by_key(&(m.es, m.mn), |w| (w.es, w.mn))
            {
                if self.waiting.len() == MAX_BURST {
                    if i == 0 {
                        return None;
                    }
                    self.waiting.pop_front();
                    i -= 1;
                }
                self.waiting.insert(i, m);
            }
        } else {
            return self.step(m);
        }
        None
    }

    pub fn movement(&mut self, m: Move, out: &mut Vec<Value>) {
        if let Some(step) = self.accept(m) {
            step.emit(out);
        }
    }

    // Return the number of buffered UDP moves combined at event boundaries.
    pub fn process(&mut self, msg: Value, udp: bool, out: &mut Vec<Value>) -> Result<u64> {
        let mut merged = 0;
        let route = number(&msg["route"]).unwrap_or(0);
        let t = kind(&msg);
        if udp && (!event(t) || !self.active() || route != self.current.route) {
            return Ok(0);
        }
        match t {
            "kvm.take" if route > self.latest_route => {
                self.stop(route);
                self.current.route = route;
                out.push(msg);
                if let Some(m) = self.early.take().filter(|m| m.route == route) {
                    self.movement(m, out);
                }
            }
            "kvm.release" => {
                self.stop(route);
                out.push(msg);
            }
            "kvm.keepalive" => {
                // WSS is ordered after all earlier event copies. A checkpoint
                // only repairs the current route, never an upcoming one.
                if let Some(m) = Move::fence(&msg) {
                    self.apply(m, out);
                }
                out.push(msg);
            }
            "k.mm" if msg.get("mn").is_some() => {
                if let Some(m) = Move::fence(&msg) {
                    self.movement(m, out);
                }
            }
            _ if event(t) && msg.get("es").is_some() => {
                let Some(es) = number(&msg["es"]).filter(|n| *n > self.done) else {
                    return Ok(0);
                };
                // Never skip a key-up. Every numbered event must have an ordered WSS copy.
                if udp && !self.needs_udp_event(es) {
                    return Ok(0);
                }
                ensure!(udp || es == self.done + 1, "键鼠通道事件序号中断");
                self.held.entry(es).or_insert(msg);
                while let Some(next) = self.done.checked_add(1)
                    && let Some(mut msg) = self.held.remove(&next)
                {
                    self.done = next;
                    if !self.active() || number(&msg["route"]) != Some(self.current.route) {
                        continue;
                    }
                    if let Some(m) = Move::fence(&msg) {
                        self.apply(m, out);
                    }
                    if let Some(fields) = msg.as_object_mut() {
                        for k in ["es", "mn", "mc"] {
                            fields.remove(k);
                        }
                    }
                    out.push(msg);
                    // A later buffered release can have the same final
                    // position as the press. Emit the intervening drag
                    // before its sequence is consumed by that fence.
                    let mut pending = None;
                    while let Some(m) = self.waiting.pop_front_if(|m| m.es <= self.done) {
                        if let Some(step) = self.step(m) {
                            merged += step.append(&mut pending, out);
                        }
                    }
                    if let Some(step) = pending {
                        step.emit(out);
                    }
                }
            }
            _ if !udp => out.push(msg),
            _ => {}
        }
        Ok(merged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_move_never_holds_a_burst_or_rewinds_a_later_crossing() {
        let mut order = Order::default();
        let mut burst = Burst::default();
        let mut out = vec![];
        let sample = |route, mn, x| Move {
            route,
            mn,
            x,
            ..Move::default()
        };
        order
            .process(json!({"t":"kvm.take","route":1}), false, &mut out)
            .unwrap();
        burst.push(sample(1, 3, 5.));
        burst.flush(&mut order, &mut out);
        assert_eq!(out[1]["dx"], 5.);
        // A late turn from a previous read must not move back to x=8.
        burst.push(sample(1, 2, 8.));
        burst.push(sample(1, 4, 2.));
        burst.flush(&mut order, &mut out);
        assert_eq!(out[2]["dx"], -3.);
        order
            .process(json!({"t":"kvm.release","route":1}), false, &mut out)
            .unwrap();
        order
            .process(json!({"t":"kvm.take","route":2}), false, &mut out)
            .unwrap();
        burst.push(sample(2, 1, 7.));
        burst.push(sample(1, 5, 42.));
        burst.flush(&mut order, &mut out);
        assert_eq!(out.len(), 6);
        assert_eq!(out[5], json!({"t":"k.mm","route":2,"dx":7.,"dy":0.}));
    }

    #[test]
    fn delayed_press_replays_drag_turn_before_buffered_release() {
        let mut order = Order::default();
        let mut out = vec![];
        order
            .process(json!({"t":"kvm.take","route":1}), false, &mut out)
            .unwrap();
        let down = json!({"t":"k.md","route":1,"es":1,"mn":0,"mc":[0,0],"b":0});
        let up = json!({"t":"k.mu","route":1,"es":2,"mn":4,"mc":[2,0],"b":0});
        // The press is missing from UDP. Motion and the release overtake
        // its reliable copy. Include an out-of-order and a duplicate total.
        for (mn, x) in [(1, 3.), (3, 5.), (2, 8.), (2, 8.), (4, 2.)] {
            order.movement(
                Move {
                    route: 1,
                    es: 1,
                    mn,
                    x,
                    y: 0.,
                },
                &mut out,
            );
        }
        order.process(up.clone(), true, &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(order.process(down, false, &mut out).unwrap(), 2);
        order.process(up, false, &mut out).unwrap();
        assert_eq!(
            out.iter().map(kind).collect::<Vec<_>>(),
            ["kvm.take", "k.md", "k.mm", "k.mm", "k.mu"]
        );
        assert_eq!(out[2]["dx"], 8.);
        assert_eq!(out[3]["dx"], -6.);
    }

    #[test]
    fn stalled_event_keeps_only_one_burst_and_release_discards_it() {
        let mut order = Order::default();
        let mut out = vec![];
        order
            .process(json!({"t":"kvm.take","route":1}), false, &mut out)
            .unwrap();
        let sample = |mn| Move {
            route: 1,
            es: 1,
            mn,
            x: f64::from(mn),
            y: 0.,
        };
        for mn in 1..=500 {
            order.movement(sample(mn), &mut out);
            assert!(order.waiting.len() <= MAX_BURST);
        }
        order.movement(sample(1), &mut out);
        assert_eq!(order.waiting.len(), MAX_BURST);
        assert_eq!(order.waiting.back().unwrap().mn, 500);
        assert_eq!(out.len(), 1);
        order
            .process(json!({"t":"kvm.release","route":1}), false, &mut out)
            .unwrap();
        assert!(order.waiting.is_empty());
        order
            .process(json!({"t":"kvm.take","route":2}), false, &mut out)
            .unwrap();
        let stale = json!({"t":"k.md","route":1,"es":1,"mn":0,"mc":[0,0],"b":0});
        order.process(stale, false, &mut out).unwrap();
        assert_eq!(
            out.iter().map(kind).collect::<Vec<_>>(),
            ["kvm.take", "kvm.release", "kvm.take"]
        );
    }

    #[test]
    fn oversized_delta_rebases_without_a_jump_and_keeps_releases() {
        let mut order = Order::default();
        let mut out = vec![];
        order
            .process(json!({"t":"kvm.take","route":4}), false, &mut out)
            .unwrap();
        let down = json!({"t":"k.md","route":4,"es":1,"b":0,"mn":1,"mc":[0,0]});
        let up = json!({"t":"k.mu","route":4,"es":2,"b":0,"mn":20,"mc":[80000,0]});
        assert!(order.needs_udp_event(2));
        order.process(up, true, &mut out).unwrap();
        assert!(!order.needs_udp_event(2));
        assert!(!order.needs_udp_event(513));
        order.process(down, false, &mut out).unwrap();
        assert!(!order.needs_udp_event(1));
        let movement = Move {
            route: 4,
            mn: 21,
            x: 80003.,
            y: -5.,
            es: 2,
        };
        order.movement(
            Move {
                mn: 19,
                x: 100.,
                ..movement
            },
            &mut out,
        );
        order.movement(movement, &mut out);
        assert_eq!(
            out.iter().map(kind).collect::<Vec<_>>(),
            ["kvm.take", "k.md", "k.mu", "k.mm"]
        );
        assert_eq!(out[3], json!({"t":"k.mm","route":4,"dx":3.,"dy":-5.}));
    }

    #[test]
    fn loss_reordering_crossing_and_wss_fallback() {
        let mut order = Order::default();
        let mut out = vec![];
        let m = Move {
            route: 1,
            mn: 4,
            es: 2,
            x: 13.,
            y: 0.,
        };
        order.movement(m, &mut out);
        order
            .process(json!({"t":"kvm.take","route":1}), false, &mut out)
            .unwrap();
        let down = json!({"t":"k.md","route":1,"es":1,"mn":1,"mc":[3,0],"b":0});
        let up = json!({"t":"k.mu","route":1,"es":2,"mn":3,"mc":[8,0],"b":0});
        order.process(up.clone(), true, &mut out).unwrap();
        assert_eq!(out.len(), 1);
        order.process(down.clone(), false, &mut out).unwrap();
        order.process(up, false, &mut out).unwrap();
        order.process(down, true, &mut out).unwrap();
        order
            .process(
                json!({"t":"k.mm","route":1,"mn":4,"mc":[13,0]}),
                false,
                &mut out,
            )
            .unwrap();
        assert_eq!(
            out.iter().map(kind).collect::<Vec<_>>(),
            ["kvm.take", "k.mm", "k.md", "k.mm", "k.mu", "k.mm"]
        );
        assert_eq!(
            (
                out[1]["dx"].as_f64(),
                out[3]["dx"].as_f64(),
                out[5]["dx"].as_f64()
            ),
            (Some(3.), Some(5.), Some(5.))
        );
        order.stop(1);
        order.movement(Move { mn: 5, x: 20., ..m }, &mut out);
        order
            .process(json!({"t":"file.offer","route":1,"es":3}), true, &mut out)
            .unwrap();
        assert_eq!(out.len(), 6);
    }
}
