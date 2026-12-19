//! tdv2 input lane. Only the authenticated WSS session creates and owns it.
mod order;
mod packet;

use super::{stats::Heartbeat, wire::kind};
use anyhow::{Context, Result};
use order::{Move, Order, Step, event, number};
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
const MAX_BURST: usize = 12;
const EVENTS: u8 = 4;
const MS: Duration = Duration::from_millis(1);
const ACTIVE_PING: Duration = Duration::from_millis(250);
const IDLE_PING: Duration = Duration::from_millis(1000);

#[cfg(test)]
async fn bind() -> Option<(UdpSocket, u16)> {
    bind_on(None).await
}

pub(super) async fn bind_on(local: Option<Ipv4Addr>) -> Option<(UdpSocket, u16)> {
    let bind = if cfg!(test) {
        Ipv4Addr::LOCALHOST
    } else {
        Ipv4Addr::UNSPECIFIED
    };
    let s = UdpSocket::bind((local.unwrap_or(bind), 0)).await.ok()?;
    #[cfg(target_os = "macos")]
    {
        if let Some(ip) = local {
            crate::direct::pin(&s, ip).ok()?;
        }
        use std::os::fd::AsRawFd;
        // Darwin sys/socket.h: responsive screen sharing. Advisory only,
        // restricted to the input socket, never the bulk/file connections.
        const SO_NET_SERVICE_TYPE: libc::c_int = 0x1116;
        const NET_SERVICE_TYPE_RV: libc::c_int = 5;
        let service = NET_SERVICE_TYPE_RV;
        // SAFETY: s owns the live descriptor and service is an initialized
        // c_int that remains in scope for this synchronous call.
        unsafe {
            libc::setsockopt(
                s.as_raw_fd(),
                libc::SOL_SOCKET,
                SO_NET_SERVICE_TYPE,
                (&raw const service).cast(),
                std::mem::size_of_val(&service) as libc::socklen_t,
            );
        }
    }
    let port = s.local_addr().ok()?.port();
    Some((s, port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::time::timeout;

    #[tokio::test(flavor = "current_thread")]
    async fn link_local_input_pins_the_peer_ip_and_keeps_port_updates() {
        let (socket, port) = bind_on(Some(Ipv4Addr::LOCALHOST)).await.unwrap();
        assert_eq!(socket.local_addr().unwrap().ip(), Ipv4Addr::LOCALHOST);
        let peer = Ipv4Addr::new(169, 254, 6, 7);
        let mut lane = Lane::new(socket, peer, port, &[23; 32], true).unwrap();
        let mut sender = Codec::new(&[23; 32], false).unwrap();
        let mut packet = [0; MAX];
        let len = sender
            .seal(MOVE, &Move::default().bytes(), &mut packet)
            .unwrap();
        let mut out = Vec::new();
        let ordinary = SocketAddrV4::new(Ipv4Addr::new(192, 168, 0, 4), 48000).into();
        let new_port = SocketAddrV4::new(peer, 48001).into();
        assert!(
            !lane
                .receive(&mut packet[..len], ordinary, &mut None, &mut out)
                .unwrap()
        );
        assert_eq!(lane.peer.ip(), peer);
        assert!(
            lane.receive(&mut packet[..len], new_port, &mut None, &mut out)
                .unwrap()
        );
        assert_eq!(lane.peer, new_port);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn queued_moves_merge_before_release_without_losing_a_reversal() {
        let (a, ap) = bind().await.unwrap();
        let (b, bp) = bind().await.unwrap();
        let mut host = Lane::new(a, Ipv4Addr::LOCALHOST, bp, &[42; 32], true).unwrap();
        let mut guest = Lane::new(b, Ipv4Addr::LOCALHOST, ap, &[42; 32], false).unwrap();
        let mut out = vec![];
        let mut take = json!({"t":"kvm.take","route":1});
        host.outgoing(&mut take).unwrap();
        guest.incoming(take, &mut out).unwrap();
        let mut down = json!({"t":"k.md","route":1,"b":0});
        host.outgoing(&mut down).unwrap();
        guest.incoming(down, &mut out).unwrap();

        let mut pending = None;
        let mut packet = [0; MAX];
        let addr = host.socket.local_addr().unwrap();
        for mn in 1..=MAX_BURST as u32 {
            host.totals.mn = mn;
            host.totals.x = f64::from(mn) * 2.;
            let len = host
                .codec
                .seal(MOVE, &host.totals.bytes(), &mut packet)
                .unwrap();
            assert!(
                guest
                    .receive(&mut packet[..len], addr, &mut pending, &mut out)
                    .unwrap()
            );
        }
        assert_eq!(guest.merged, MAX_BURST as u64 - 1);
        let end = host.totals.x;
        host.totals.mn += 1;
        host.totals.x -= 3.;
        let len = host
            .codec
            .seal(MOVE, &host.totals.bytes(), &mut packet)
            .unwrap();
        assert!(
            guest
                .receive(&mut packet[..len], addr, &mut pending, &mut out)
                .unwrap()
        );
        host.pong = Some(Instant::now());
        let mut up = json!({"t":"k.mu","route":1,"b":0});
        host.outgoing(&mut up).unwrap();
        let len = host.codec.seal(EVENTS, &host.bundle, &mut packet).unwrap();
        assert!(
            !guest
                .receive(&mut packet[..len], addr, &mut pending, &mut out)
                .unwrap()
        );
        guest.incoming(up, &mut out).unwrap();
        assert!(pending.is_none());
        assert_eq!(
            out.iter().map(kind).collect::<Vec<_>>(),
            ["kvm.take", "k.md", "k.mm", "k.mm", "k.mu"]
        );
        assert_eq!(out[2]["dx"], end);
        assert_eq!(out[3]["dx"], -3.);
    }

    #[test]
    fn reordered_udp_probes_count_once_and_expire() {
        let probes = Heartbeat::default();
        probes.ping(1);
        probes.ping(2);
        for ts in [2, 1, 2, 3] {
            probes.udp_pong(ts);
        }
        let now = Instant::now();
        assert_eq!(probes.percentiles(now).2, 2);
        assert_eq!(
            probes.percentiles(now + Duration::from_secs(60)),
            (None, None, 0)
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn heartbeat_repairs_a_lost_udp_tail_without_repeating_the_move_or_key_up() {
        let (socket, _) = bind().await.unwrap();
        // Drop every UDP datagram, but keep the lane marked healthy.
        let (_sink, port) = bind().await.unwrap();
        let mut lane = Lane::new(socket, Ipv4Addr::LOCALHOST, port, &[19; 32], true).unwrap();
        let mut order = Order::default();
        let mut output = vec![];
        let mut take = json!({"t":"kvm.take","route":8});
        assert!(lane.outgoing(&mut take).unwrap());
        order.process(take, false, &mut output).unwrap();
        lane.pong = Some(Instant::now());
        let mut down = json!({"t":"k.kd","route":8,"code":"KeyA"});
        assert!(lane.outgoing(&mut down).unwrap());
        order.process(down, false, &mut output).unwrap();
        for dx in [3, 5] {
            let mut motion = json!({"t":"k.mm","route":8,"dx":dx,"dy":1});
            assert!(!lane.outgoing(&mut motion).unwrap());
        }
        let delayed = lane.totals;
        let mut beat = json!({"t":"kvm.keepalive","route":8});
        assert!(lane.outgoing(&mut beat).unwrap());
        assert!(beat.get("es").is_none());
        order.process(beat, false, &mut output).unwrap();
        assert_eq!(output[2], json!({"t":"k.mm","route":8,"dx":8.,"dy":2.}));
        order.movement(delayed, &mut output);
        let mut up = json!({"t":"k.ku","route":8,"code":"KeyA"});
        assert!(lane.outgoing(&mut up).unwrap());
        order.process(up.clone(), true, &mut output).unwrap();
        order.process(up, false, &mut output).unwrap();
        assert_eq!(
            output.iter().map(kind).collect::<Vec<_>>(),
            ["kvm.take", "k.kd", "k.mm", "kvm.keepalive", "k.ku"]
        );
        let mut idle = json!({"t":"kvm.keepalive","route":8});
        assert!(lane.outgoing(&mut idle).unwrap());
        assert!(idle.get("mn").is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn timeout_repairs_legacy_heartbeat_only_but_skips_a_reliable_fence() {
        let (socket, _) = bind().await.unwrap();
        let (_sink, port) = bind().await.unwrap();
        let mut lane = Lane::new(socket, Ipv4Addr::LOCALHOST, port, &[25; 32], true).unwrap();
        lane.reset(3);
        for event in [false, true] {
            lane.pong = Some(Instant::now());
            let mut motion = json!({"t":"k.mm","route":3,"dx":1,"dy":1});
            assert!(!lane.outgoing(&mut motion).unwrap());
            let mut beat = json!({"t":"kvm.keepalive","route":3});
            assert!(lane.outgoing(&mut beat).unwrap());
            assert!(beat.get("mn").is_some());
            if event {
                let mut up = json!({"t":"k.mu","route":3,"b":0});
                assert!(lane.outgoing(&mut up).unwrap());
            }
            lane.ping = Instant::now();
            lane.pong = Some(lane.ping - Duration::from_secs(1));
            let fallback = lane.tick();
            if event {
                assert!(fallback.is_none());
            } else {
                let fallback = fallback.unwrap();
                assert_eq!(fallback["t"], "k.mm");
                assert_eq!(fallback["mn"], beat["mn"]);
                assert_eq!(fallback["mc"], beat["mc"]);
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stalled_timer_falls_back_before_key_up_and_requires_two_new_probes() {
        let (socket, _) = bind().await.unwrap();
        let (_sink, port) = bind().await.unwrap();
        let mut lane = Lane::new(socket, Ipv4Addr::LOCALHOST, port, &[7; 32], true).unwrap();
        lane.reset(11);
        lane.start = Instant::now() - Duration::from_secs(3);
        lane.pong = Some(Instant::now());
        let mut down = json!({"t":"k.kd","route":11,"code":"KeyA"});
        assert!(lane.outgoing(&mut down).unwrap());
        let mut movement = json!({"t":"k.mm","route":11,"dx":6,"dy":2});
        assert!(!lane.outgoing(&mut movement).unwrap());
        lane.pong = Some(Instant::now() - Duration::from_secs(1));
        let mut up = json!({"t":"k.ku","route":11,"code":"KeyA"});
        assert!(lane.outgoing(&mut up).unwrap());
        assert_eq!(up["es"], 2);
        assert_eq!(up["mc"], json!([6., 2.]));
        assert!(lane.pong.is_none() && lane.pending.is_none());
        assert!(lane.history.is_empty() && lane.tick().is_none());
        assert!(lane.outgoing(&mut movement).unwrap());
        assert_eq!(movement["mc"], json!([12., 4.]));
        let since = lane.recovery.as_ref().unwrap().since_us;
        lane.observe_pong(since - 1);
        lane.observe_pong(since);
        lane.observe_pong(since);
        assert!(lane.pong.is_none());
        // Advance the synthetic clock by one successful probe interval.
        lane.start -= Duration::from_millis(100);
        lane.observe_pong(since + 100_000);
        assert!(lane.pong.is_some());
        assert!(!lane.outgoing(&mut movement).unwrap());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn delayed_timer_coalesces_due_probe_and_move_retransmission() {
        let (socket, _) = bind().await.unwrap();
        let (_sink, port) = bind().await.unwrap();
        socket.writable().await.unwrap();
        let mut lane = Lane::new(socket, Ipv4Addr::LOCALHOST, port, &[17; 32], true).unwrap();
        lane.reset(8);
        let now = Instant::now();
        lane.pong = Some(now);
        lane.last_move = Some(now);
        lane.moves.due = Some(now);
        lane.totals.mn = 5;
        lane.tick();
        // One 8-byte probe and one 28-byte MOVE, each with 28 bytes of framing.
        assert_eq!(lane.tx_bytes, 36 + 56);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn delayed_pong_cannot_reactivate_a_stale_lane() {
        let (socket, port) = bind().await.unwrap();
        let mut lane = Lane::new(socket, Ipv4Addr::LOCALHOST, port, &[37; 32], true).unwrap();
        lane.reset(4);
        lane.start = Instant::now() - Duration::from_secs(2);
        lane.observe_pong(1);
        lane.observe_pong(u64::MAX);
        assert!(lane.pong.is_none());
        let mut motion = json!({"t":"k.mm","route":4,"dx":1,"dy":-1});
        assert!(
            lane.outgoing(&mut motion).unwrap(),
            "keep WSS fallback active"
        );
        lane.observe_pong(lane.start.elapsed().as_micros() as u64);
        assert!(lane.pong.is_some());
        assert!(!lane.outgoing(&mut motion).unwrap());
    }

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
            assert!(host.probes.percentiles(Instant::now()).2 > 0);
            assert!(guest.probes.percentiles(Instant::now()).2 > 0);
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

// A heartbeat checkpoint is understood by newer desktops only. Keep the
// original WSS fallback for older peers until a move or event covers it.
#[derive(PartialEq, Eq)]
enum Coverage {
    Reliable,
    UdpOnly,
    Heartbeat,
}

struct Recovery {
    since_us: u64,
    first_us: Option<u64>,
}

pub(super) struct Lane {
    socket: UdpSocket,
    peer: SocketAddr,
    pinned_ip: bool,
    codec: Codec,
    order: Order,
    pub(super) probes: Heartbeat,
    pub(super) merged: u64,
    totals: Move,
    coverage: Coverage,
    start: Instant,
    ping: Instant,
    pong: Option<Instant>,
    recovery: Option<Recovery>,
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
            pinned_ip: ip.is_link_local(),
            codec: Codec::new(secret, host)?,
            order: Order::default(),
            probes: Heartbeat::default(),
            merged: 0,
            totals: Move::default(),
            coverage: Coverage::Reliable,
            start,
            ping: start,
            pong: None,
            recovery: None,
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

    fn healthy_interval(&self) -> Duration {
        if self.order.active() || self.totals.route != 0 {
            ACTIVE_PING
        } else {
            IDLE_PING
        }
    }

    fn pong_timeout(&self) -> Duration {
        self.healthy_interval() * 3 + 50 * MS
    }

    fn expired(&self, now: Instant) -> bool {
        self.pong
            .is_some_and(|last| now.duration_since(last) >= self.pong_timeout())
    }

    fn downgrade(&mut self, now: Instant) {
        self.pong = None;
        self.recovery = Some(Recovery {
            since_us: now.duration_since(self.start).as_micros() as u64,
            first_us: None,
        });
        self.pending = None;
        self.last_move = None;
        self.moves = Tail::default();
        self.events = Tail::default();
        self.history.clear();
        self.ping = now;
    }

    fn observe_pong(&mut self, sent_us: u64) {
        // An old probe can come back long after we have fallen back to WSS.
        // Its timestamp is the echo of our own monotonic microsecond clock.
        let now = Instant::now();
        if !self.expired(now)
            && now
                .duration_since(self.start)
                .checked_sub(Duration::from_micros(sent_us))
                .is_some_and(|age| age < self.pong_timeout())
        {
            self.probes.udp_pong(sent_us);
            // Startup still needs one probe. After an outage, require two
            // distinct, recent probes sent since fallback before resuming.
            if let Some(recovery) = &mut self.recovery {
                if sent_us < recovery.since_us
                    || recovery.first_us.is_some_and(|first| sent_us <= first)
                {
                    return;
                }
                if recovery
                    .first_us
                    .is_none_or(|first| sent_us - first > 500_000)
                {
                    recovery.first_us = Some(sent_us);
                    return;
                }
                self.recovery = None;
            }
            self.pong = Some(now);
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
        self.coverage = Coverage::Reliable;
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
        let ty = kind(msg);
        let now = Instant::now();
        // The timer may not have run yet after a stalled WSS send. This
        // very event carries the reliable move fence, so no extra WSS
        // fallback message needs to compete with the key release.
        if route != 0
            && route == self.totals.route
            && (ty == "k.mm" || event(ty))
            && self.expired(now)
        {
            self.downgrade(now);
        }
        match ty {
            "kvm.take" => self.reset(route),
            "kvm.release" if route >= self.totals.route => self.reset(0),
            "kvm.home" | "kvm.refuse" => self.order.stop(route),
            _ if self.totals.route == 0 || self.totals.route != route => {}
            "k.mm" => {
                self.totals.mn = self.totals.mn.checked_add(1).context("移动序号已用尽")?;
                self.totals.x += msg["dx"].as_f64().context("无效横向位移")?;
                self.totals.y += msg["dy"].as_f64().context("无效纵向位移")?;
                if self.pong.is_some() {
                    self.coverage = Coverage::UdpOnly;
                    if let Some(last) = self.last_move.filter(|t| *t + 2 * MS > now) {
                        self.pending = Some(last + 2 * MS);
                    } else {
                        self.flush_move(now);
                    }
                    return Ok(false);
                }
                self.totals.stamp(msg);
                self.coverage = Coverage::Reliable;
            }
            "kvm.keepalive" if self.coverage == Coverage::UdpOnly => {
                // UDP probes may still work while every copy of the last
                // MOVE is lost. Reuse an existing ordered route heartbeat.
                // No es: legacy clients interpret es as a discrete event.
                self.totals.stamp(msg);
                self.coverage = Coverage::Heartbeat;
            }
            t if event(t) => {
                self.totals.es = self.totals.es.checked_add(1).context("键鼠序号已用尽")?;
                self.totals.stamp(msg);
                self.coverage = Coverage::Reliable;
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
        let mut repeat_move = false;
        if now >= self.ping {
            if self.expired(now) {
                self.downgrade(now);
                if self.coverage != Coverage::Reliable {
                    let mut msg = json!({"t":"k.mm","dx":0,"dy":0});
                    self.totals.stamp(&mut msg);
                    self.coverage = Coverage::Reliable;
                    fallback = Some(msg);
                }
            }
            self.ping = now
                + if self.pong.is_some() {
                    self.healthy_interval()
                } else {
                    100 * MS
                };
            let stamp = self.start.elapsed().as_micros() as u64;
            self.probes.ping(stamp);
            self.send(PING, &stamp.to_le_bytes());
            repeat_move =
                self.pong.is_some() && self.last_move.is_some_and(|t| now - t < MS * 3000);
        }
        if self.pending.is_some_and(|t| t <= now) {
            self.flush_move(now);
        } else if (self.moves.ready(now) || repeat_move) && self.pending.is_none() {
            // After a scheduler stall several deadlines can coincide. One
            // fresh total covers them all, respecting the 2 ms move gap.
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
        let Ok((mut len, mut addr)) = received else {
            tokio::time::sleep(10 * MS).await;
            return Ok(None);
        };
        // Never wait to fill a batch. Stop after the first non-move,
        // and give WSS and timers another turn even under sustained input.
        let mut pending = None;
        for i in 0..MAX_BURST {
            if !self.receive(&mut buf[..len], addr, &mut pending, out)? || i + 1 == MAX_BURST {
                break;
            }
            let Ok(next) = self.socket.try_recv_from(&mut buf) else {
                break;
            };
            (len, addr) = next;
        }
        if let Some(step) = pending {
            step.emit(out);
        }
        Ok(None)
    }

    fn receive(
        &mut self,
        packet: &mut [u8],
        addr: SocketAddr,
        pending: &mut Option<Step>,
        out: &mut Vec<Value>,
    ) -> Result<bool> {
        if self.pinned_ip && addr.ip() != self.peer.ip() {
            return Ok(false);
        }
        let size = packet.len();
        if let Some((ty, body)) = self.codec.open(packet) {
            self.rx_bytes += size as u64;
            self.peer = addr;
            match ty {
                PING if body.len() == 8 => self.send(PONG, body),
                PONG if body.len() == 8 => {
                    self.observe_pong(u64::from_le_bytes(body.try_into()?));
                }
                MOVE => {
                    if let Some(m) = Move::decode(body) {
                        if let Some(next) = self.order.accept(m) {
                            if pending.as_mut().is_some_and(|step| step.merge(&next)) {
                                self.merged += 1;
                            } else if let Some(step) = pending.replace(next) {
                                step.emit(out);
                            }
                        }
                        return Ok(true);
                    }
                }
                EVENTS if !body.is_empty() && body[0] <= 4 => {
                    // Flush motion before the event's own position fence.
                    if let Some(step) = pending.take() {
                        step.emit(out);
                    }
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
                        if self.order.needs_udp_event(es)
                            && let Ok(mut msg @ Value::Object(_)) = serde_json::from_slice(data)
                        {
                            msg["es"] = es.into();
                            self.order.process(msg, true, out)?;
                        }
                        rest = &rest[6 + len..];
                    }
                }
                _ => {}
            }
        }
        Ok(false)
    }
}
