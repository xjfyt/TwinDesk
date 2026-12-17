//! tdv2 input lane. Only the authenticated WSS session creates and owns it.
mod order;
mod packet;

use super::wire::kind;
use anyhow::{Context, Result};
use order::{Move, Order, event, number};
use packet::{Codec, MAX, ROOM};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    time::{Instant, sleep_until},
};

const PING: u8 = 1;
const PONG: u8 = 2;
const MOVE: u8 = 3;
const EVENTS: u8 = 4;
const MS: Duration = Duration::from_millis(1);

pub(super) async fn bind() -> Option<(UdpSocket, u16)> {
    let bind = if cfg!(test) {
        Ipv4Addr::LOCALHOST
    } else {
        Ipv4Addr::UNSPECIFIED
    };
    let s = UdpSocket::bind((bind, 0)).await.ok()?;
    let port = s.local_addr().ok()?.port();
    Some((s, port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::time::timeout;

    #[tokio::test(flavor = "current_thread")]
    async fn udp_move_and_key_precede_their_reliable_copy_without_repeating() {
        let (a, ap) = bind().await.unwrap();
        let (b, bp) = bind().await.unwrap();
        let mut host = Lane::new(a, Ipv4Addr::LOCALHOST, bp, &[42; 32], true).unwrap();
        let mut guest = Lane::new(b, Ipv4Addr::LOCALHOST, ap, &[42; 32], false).unwrap();
        let mut sent = vec![];
        let mut received = vec![];
        timeout(Duration::from_secs(5), async {
            while host.pong.is_none() || guest.pong.is_none() {
                tokio::select! {
                    result = host.next(&mut sent) => { result.unwrap(); }
                    result = guest.next(&mut received) => { result.unwrap(); }
                }
            }
            let mut take = json!({"t":"kvm.take","route":1});
            assert!(host.outgoing(&mut take).unwrap());
            guest.incoming(take, &mut received).unwrap();
            let mut motion = json!({"t":"k.mm","route":1,"dx":3,"dy":-5});
            assert!(!host.outgoing(&mut motion).unwrap());
            let mut down = json!({"t":"k.md","route":1,"button":0});
            assert!(host.outgoing(&mut down).unwrap());
            while received.len() < 3 {
                tokio::select! {
                    result = host.next(&mut sent) => { result.unwrap(); }
                    result = guest.next(&mut received) => { result.unwrap(); }
                }
            }
            guest.incoming(down, &mut received).unwrap();
            assert_eq!(received.len(), 3);
            assert_eq!(received[1]["dx"].as_f64(), Some(3.));
            assert_eq!(received[1]["dy"].as_f64(), Some(-5.));
            assert_eq!(received[2]["t"], "k.md");
        })
        .await
        .unwrap();
    }
}

pub(super) fn port(il: &Value) -> Option<u16> {
    (il["v"] == 1).then_some(())?;
    u16::try_from(il["port"].as_u64()?).ok().filter(|p| *p != 0)
}

#[derive(Default)]
struct Tail {
    due: Option<Instant>,
    once: bool,
}

impl Tail {
    fn arm(&mut self, now: Instant) {
        self.once = false;
        self.due = Some(now + 8 * MS);
    }

    fn ready(&mut self, now: Instant) -> bool {
        if self.due.is_none_or(|at| at > now) {
            return false;
        }
        self.due = (!self.once).then_some(now + 16 * MS);
        self.once = true;
        true
    }
}

pub(super) struct Lane {
    socket: UdpSocket,
    peer: SocketAddr,
    codec: Codec,
    order: Order,
    totals: Move,
    start: Instant,
    ping: Instant,
    pong: Option<Instant>,
    tx_bytes: u64,
    rx_bytes: u64,
    last_move: Option<Instant>,
    pending: Option<Instant>,
    moves: Tail,
    events: Tail,
    history: VecDeque<Vec<u8>>,
    bundle: Vec<u8>,
}

impl Lane {
    pub fn new(
        socket: UdpSocket,
        ip: Ipv4Addr,
        port: u16,
        secret: &[u8; 32],
        host: bool,
    ) -> Option<Self> {
        let start = Instant::now();
        Some(Self {
            socket,
            peer: SocketAddrV4::new(ip, port).into(),
            codec: Codec::new(secret, host)?,
            order: Order::default(),
            totals: Move::default(),
            start,
            ping: start,
            pong: None,
            tx_bytes: 0,
            rx_bytes: 0,
            last_move: None,
            pending: None,
            moves: Tail::default(),
            events: Tail::default(),
            history: VecDeque::new(),
            bundle: Vec::new(),
        })
    }

    pub(super) fn stats(&self) -> (u64, u64, bool) {
        (self.tx_bytes, self.rx_bytes, self.pong.is_some())
    }

    fn interval(&self) -> Duration {
        if self.pong.is_none() {
            100 * MS
        } else if self.order.active() || self.totals.route != 0 {
            250 * MS
        } else {
            1000 * MS
        }
    }

    fn send(&mut self, ty: u8, b: &[u8]) {
        let mut buf = [0; MAX];
        if let Some(len) = self.codec.seal(ty, b, &mut buf) {
            // This copy is expendable: a newer total or the WSS copy covers it.
            if let Ok(n) = self.socket.try_send_to(&buf[..len], self.peer) {
                self.tx_bytes += n as u64;
            }
        }
    }

    fn reset(&mut self, route: u32) {
        self.totals = Move {
            route,
            es: self.totals.es,
            ..Move::default()
        };
        self.pending = None;
        self.last_move = None;
        self.moves = Tail::default();
        self.events = Tail::default();
        self.history.clear();
        self.ping = Instant::now();
    }

    fn flush_move(&mut self, now: Instant) {
        self.pending = None;
        self.last_move = Some(now);
        self.send(MOVE, &self.totals.bytes());
        self.moves.arm(now);
    }

    fn send_events(&mut self) {
        let body = std::mem::take(&mut self.bundle);
        self.send(EVENTS, &body);
        self.bundle = body;
    }

    fn remember(&mut self, msg: &Value) -> Result<()> {
        let mut e = Vec::from(self.totals.es.to_le_bytes());
        e.extend([0, 0]);
        serde_json::to_writer(&mut e, msg)?;
        if e.len() >= ROOM {
            return Ok(());
        }
        let len = (e.len() - 6) as u16;
        e[4..6].copy_from_slice(&len.to_le_bytes());
        self.history.push_back(e);
        while self.history.len() > 4 || self.history.iter().map(Vec::len).sum::<usize>() >= ROOM {
            self.history.pop_front();
        }
        self.bundle.clear();
        self.bundle.push(self.history.len() as u8);
        for e in &self.history {
            self.bundle.extend(e);
        }
        self.send_events();
        self.events.arm(Instant::now());
        Ok(())
    }

    /// False only for moves sent as UDP totals. Discrete events always have a WSS copy.
    pub fn outgoing(&mut self, msg: &mut Value) -> Result<bool> {
        let route = number(&msg["route"]).unwrap_or(0);
        match kind(msg) {
            "kvm.take" => self.reset(route),
            "kvm.release" if route >= self.totals.route => self.reset(0),
            "kvm.home" | "kvm.refuse" => self.order.stop(route),
            _ if self.totals.route == 0 || self.totals.route != route => {}
            "k.mm" => {
                self.totals.mn = self.totals.mn.checked_add(1).context("移动序号已用尽")?;
                self.totals.x += msg["dx"].as_f64().context("无效横向位移")?;
                self.totals.y += msg["dy"].as_f64().context("无效纵向位移")?;
                if self.pong.is_some() {
                    let now = Instant::now();
                    if let Some(last) = self.last_move.filter(|t| *t + 2 * MS > now) {
                        self.pending = Some(last + 2 * MS);
                    } else {
                        self.flush_move(now);
                    }
                    return Ok(false);
                }
                self.totals.stamp(msg);
            }
            t if event(t) => {
                self.totals.es = self.totals.es.checked_add(1).context("键鼠序号已用尽")?;
                self.totals.stamp(msg);
                if self.pong.is_some() {
                    self.remember(msg)?;
                }
                msg["es"] = self.totals.es.into();
            }
            _ => {}
        }
        Ok(true)
    }

    pub fn incoming(&mut self, msg: Value, out: &mut Vec<Value>) -> Result<()> {
        if matches!(kind(&msg), "kvm.home" | "kvm.refuse")
            && number(&msg["route"]) == Some(self.totals.route)
        {
            self.reset(0);
        }
        if kind(&msg) == "kvm.take" {
            self.ping = Instant::now();
        }
        self.order.process(msg, false, out)
    }

    fn tick(&mut self) -> Option<Value> {
        let now = Instant::now();
        let mut fallback = None;
        if now >= self.ping {
            if self
                .pong
                .is_some_and(|last| now - last >= self.interval() * 3 + 50 * MS)
            {
                self.pong = None;
                self.pending = None;
                self.moves = Tail::default();
                self.events = Tail::default();
                if self.totals.mn != 0 {
                    let mut msg = json!({"t":"k.mm","dx":0,"dy":0});
                    self.totals.stamp(&mut msg);
                    fallback = Some(msg);
                }
            }
            self.ping = now + self.interval();
            self.send(
                PING,
                &(self.start.elapsed().as_micros() as u64).to_le_bytes(),
            );
            if self.pong.is_some() && self.last_move.is_some_and(|t| now - t < MS * 3000) {
                self.send(MOVE, &self.totals.bytes());
            }
        }
        if self.pending.is_some_and(|t| t <= now) {
            self.flush_move(now);
        }
        if self.moves.ready(now) {
            self.send(MOVE, &self.totals.bytes());
        }
        if self.events.ready(now) {
            self.send_events();
        }
        fallback
    }

    /// Cancel-safe: no state is committed until a timer fires or a datagram is read.
    pub async fn next(&mut self, out: &mut Vec<Value>) -> Result<Option<Value>> {
        let deadline = [self.pending, self.moves.due, self.events.due]
            .into_iter()
            .flatten()
            .fold(self.ping, Instant::min);
        let mut buf = [0; MAX + 1];
        let received = tokio::select! {
            biased;
            _ = sleep_until(deadline) => {
                // Register initial writable readiness without stalling WSS on a full UDP buffer.
                let _ = tokio::time::timeout(Duration::ZERO, self.socket.writable()).await;
                return Ok(self.tick());
            }
            r = self.socket.recv_from(&mut buf) => r,
        };
        let Ok((len, addr)) = received else {
            tokio::time::sleep(10 * MS).await;
            return Ok(None);
        };
        if let Some((ty, body)) = self.codec.open(&mut buf[..len]) {
            self.rx_bytes += len as u64;
            self.peer = addr;
            match ty {
                PING if body.len() == 8 => self.send(PONG, body),
                PONG if body.len() == 8 => {
                    self.pong = Some(Instant::now());
                }
                MOVE => {
                    if let Some(m) = Move::decode(body) {
                        self.order.movement(m, out);
                    }
                }
                EVENTS if !body.is_empty() && body[0] <= 4 => {
                    let mut rest = &body[1..];
                    for _ in 0..body[0] {
                        if rest.len() < 6 {
                            break;
                        }
                        let es = u32::from_le_bytes(rest[..4].try_into()?);
                        let len = u16::from_le_bytes(rest[4..6].try_into()?) as usize;
                        let Some(data) = rest.get(6..6 + len) else {
                            break;
                        };
                        if let Ok(mut msg @ Value::Object(_)) = serde_json::from_slice(data) {
                            msg["es"] = es.into();
                            self.order.process(msg, true, out)?;
                        }
                        rest = &rest[6 + len..];
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    }
}
