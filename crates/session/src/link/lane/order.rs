//! One monotonically increasing event sequence per direction, move totals per crossing.
use super::super::wire::kind;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;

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

// Only combine already received, nearly straight steps. Keep corners,
// reversals and large jumps distinct so a drag can still hit an edge.
pub(super) struct Step {
    route: u32,
    dx: f64,
    dy: f64,
}

impl Step {
    pub fn merge(&mut self, next: &Self) -> bool {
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

    pub fn emit(self, out: &mut Vec<Value>) {
        out.push(json!({"t":"k.mm","route":self.route,"dx":self.dx,"dy":self.dy}));
    }
}

#[derive(Default)]
pub(super) struct Order {
    current: Move,
    latest_route: u32,
    done: u32,
    held: BTreeMap<u32, Value>,
    waiting: Option<Move>,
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
            self.waiting = None;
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

    pub fn accept(&mut self, m: Move) -> Option<Step> {
        if m.route > self.latest_route {
            if self.early.is_none_or(|e| e.route != m.route || e.mn < m.mn) {
                self.early = Some(m);
            }
        } else if m.route == self.current.route && m.es > self.done {
            if self.waiting.is_none_or(|w| w.mn < m.mn) {
                self.waiting = Some(m);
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

    pub fn process(&mut self, msg: Value, udp: bool, out: &mut Vec<Value>) -> Result<()> {
        let route = number(&msg["route"]).unwrap_or(0);
        let t = kind(&msg);
        if udp && (!event(t) || !self.active() || route != self.current.route) {
            return Ok(());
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
                    return Ok(());
                };
                // Never skip a key-up. Every numbered event must have an ordered WSS copy.
                if udp && !self.needs_udp_event(es) {
                    return Ok(());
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
                }
                if self.waiting.is_some_and(|m| m.es <= self.done)
                    && let Some(m) = self.waiting.take()
                {
                    self.apply(m, out);
                }
            }
            _ if !udp => out.push(msg),
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
