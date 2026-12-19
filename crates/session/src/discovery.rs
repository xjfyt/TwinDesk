//! IPv4 discovery on a dedicated socket. Advertisements are never credentials.
use if_addrs::IfAddr;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io,
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
    time::{Duration, Instant, SystemTime},
};

const DISCOVERY_PORT: u16 = 47801;
const SESSION_PORT: u16 = 47800;
const INTERVAL: Duration = Duration::from_secs(2);
const STALE: Duration = Duration::from_secs(10);
const MAX_DEVICES: usize = 128;
const MAX_ROUTES: usize = 256;
const MAX_PER_DEVICE: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub enum Platform {
    #[serde(rename = "mac")]
    Mac,
    #[serde(rename = "win")]
    Windows,
    #[serde(rename = "linux")]
    Linux,
    #[serde(rename = "android")]
    Android,
    #[serde(rename = "ios")]
    Ios,
}

impl Platform {
    pub fn mobile(&self) -> bool {
        matches!(self, Self::Android | Self::Ios)
    }
}

pub enum Request {
    Refresh,
    ProbeMobile(Ipv4Addr),
    InviteMobile(String, SocketAddrV4),
    InvitePhone(String, SocketAddrV4, Endpoint, flume::Sender<bool>),
}

/// A local listener, supplied by the runtime. Only the primary endpoint is
/// broadcast. The phone listener is disclosed in a directed invitation.
#[derive(Clone)]
pub struct Endpoint {
    pub id: String,
    pub name: String,
    pub fp: String,
    pub port: u16,
}

impl Endpoint {
    fn packet(&self, kind: &str) -> io::Result<Vec<u8>> {
        Ok(serde_json::to_vec(&serde_json::json!({
            "t":kind, "role":"host", "v":1, "id":self.id,
            "name":crate::display_name(&self.name, "TwinDesk"),
            "fp":self.fp, "port":self.port, "os":crate::OS
        }))?)
    }

    fn invitation<'a>(&'a self, request: &'a Request) -> Option<(&'a str, SocketAddrV4, &'a Self)> {
        match request {
            Request::InviteMobile(id, addr) => Some((id, *addr, self)),
            Request::InvitePhone(id, addr, endpoint, result)
                if !result.is_disconnected()
                    && endpoint.id != self.id
                    && endpoint.fp != self.fp
                    && endpoint.port != self.port
                    && endpoint.port != 0
                    && crate::valid_id(&endpoint.id)
                    && endpoint.fp.len() == 64
                    && endpoint.fp.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                Some((id, *addr, endpoint))
            }
            _ => None,
        }
    }
}

pub(crate) fn phone_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit())
}

/// Untrusted discovery metadata; never use it to authorize a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nearby {
    pub id: String,
    pub name: String,
    pub platform: Platform,
    pub invited: bool,
    pub invitation_sent: bool,
    pub addresses: BTreeSet<SocketAddrV4>,
}

#[derive(Deserialize)]
struct Beacon {
    t: String,
    v: u8,
    id: String,
    name: Option<String>,
    os: Option<Platform>,
    role: Option<String>,
    port: Option<u16>,
}

struct Sighting {
    name: String,
    platform: Platform,
    invited: Option<Instant>,
    sent: Option<Instant>,
    routes: BTreeMap<Ipv4Addr, (u16, Instant)>,
}

fn record(
    seen: &mut HashMap<String, Sighting>,
    source: Ipv4Addr,
    msg: Beacon,
    now: Instant,
) -> bool {
    let old = seen.get(&msg.id);
    let platform = msg.os.unwrap_or(Platform::Mac);
    if platform.mobile()
        && (msg.t != "beacon"
            || msg.role.as_deref() != Some("guest")
            || !phone_id(&msg.id)
            || !(source.is_private() || source.is_link_local()))
    {
        return false;
    }
    // Never reuse a guest sighting as a dialable host (or vice versa).
    if old.is_some_and(|s| s.platform.mobile() != platform.mobile()) {
        return false;
    }
    if old.is_none() && seen.len() >= MAX_DEVICES {
        return false;
    }
    let route = old.and_then(|d| d.routes.get(&source));
    if route.is_none()
        && (old.is_some_and(|d| d.routes.len() >= MAX_PER_DEVICE)
            || seen.values().map(|d| d.routes.len()).sum::<usize>() >= MAX_ROUTES)
    {
        return false;
    }
    let fallback = match platform {
        Platform::Mac => "Mac",
        Platform::Windows => "PC",
        Platform::Linux => "Linux",
        Platform::Android => "Android",
        Platform::Ios => "iPhone / iPad",
    };
    let name = crate::display_name(msg.name.as_deref().unwrap_or_default(), fallback);
    let port = msg.port.filter(|p| *p != 0).unwrap_or(SESSION_PORT);
    // Name, platform and invitation belong to the device, not whichever
    // interface happened to be visited first in a hash table.
    let invite = msg.t == "invite";
    let changed = route.is_none_or(|(p, _)| *p != port)
        || old.is_none_or(|d| {
            d.name != name || d.platform != platform || (invite && d.invited.is_none())
        });
    let device = seen.entry(msg.id).or_insert_with(|| Sighting {
        name: String::new(),
        platform: platform.clone(),
        invited: None,
        sent: None,
        routes: BTreeMap::new(),
    });
    device.name = name;
    device.platform = platform;
    if invite {
        device.invited = Some(now);
    }
    device.routes.insert(source, (port, now));
    changed
}

fn invite_mobile(
    seen: &mut HashMap<String, Sighting>,
    id: &str,
    address: SocketAddrV4,
    now: Instant,
    send: impl FnOnce(Ipv4Addr) -> io::Result<usize>,
) -> bool {
    let Some(s) = seen.get_mut(id) else {
        return false;
    };
    if !s.platform.mobile()
        || s.sent.is_some_and(|at| now.duration_since(at) < INTERVAL)
        || !s
            .routes
            .get(address.ip())
            .is_some_and(|&(port, at)| address.port() == port && now.duration_since(at) <= STALE)
        || send(*address.ip()).is_err()
    {
        return false;
    }
    s.sent = Some(now);
    true
}

#[derive(Default)]
struct Broadcasts {
    shared: BTreeSet<Ipv4Addr>,
    // Do not collapse two different adapters with the same /16 broadcast.
    direct: BTreeMap<Ipv4Addr, Ipv4Addr>,
}

impl Broadcasts {
    fn add(&mut self, local: Ipv4Addr, prefix: u8, broadcast: Option<Ipv4Addr>) {
        let dest = broadcast.filter(|ip| *ip != local && !ip.is_unspecified());
        if local.is_link_local() {
            let dest = if prefix == 16 {
                Ipv4Addr::new(169, 254, 255, 255)
            } else {
                dest.unwrap_or(Ipv4Addr::BROADCAST)
            };
            self.direct.insert(local, dest);
        } else if let Some(ip) = dest {
            self.shared.insert(ip);
        }
    }

    fn send(
        &self,
        shared: &UdpSocket,
        links: &mut BTreeMap<Ipv4Addr, UdpSocket>,
        port: u16,
        packet: &[u8],
    ) {
        for &ip in &self.shared {
            let _ = shared.send_to(packet, (ip, port));
        }
        for (&local, &dest) in &self.direct {
            if let std::collections::btree_map::Entry::Vacant(entry) = links.entry(local) {
                let Ok(s) = crate::direct::broadcast_socket(local) else {
                    continue;
                };
                entry.insert(s);
            }
            if links[&local].send_to(packet, (dest, port)).is_err() {
                links.remove(&local);
            }
        }
    }
}

fn interfaces() -> (Broadcasts, BTreeMap<Ipv4Addr, String>) {
    let mut broadcasts = Broadcasts::default();
    broadcasts.shared.insert(Ipv4Addr::BROADCAST);
    let mut local = BTreeMap::new();
    for nic in crate::direct::interfaces().unwrap_or_default() {
        if let IfAddr::V4(v4) = nic.addr
            && !v4.ip.is_loopback()
            && !v4.ip.is_unspecified()
        {
            local.insert(v4.ip, nic.name);
            broadcasts.add(v4.ip, v4.prefixlen, v4.broadcast);
        }
    }
    (broadcasts, local)
}

// A v1 peer replies to the probe's source port. Scoped sockets use ephemeral
// ports to keep the fixed listener exclusive. Accept only peer announcements
// here, with bounded work per adapter even under continuous traffic.
fn direct_replies(
    links: &BTreeMap<Ipv4Addr, UdpSocket>,
    own_id: &str,
    seen: &mut HashMap<String, Sighting>,
    buf: &mut [u8],
) -> bool {
    let mut dirty = false;
    for s in links.values() {
        for _ in 0..8 {
            let Ok((n, std::net::SocketAddr::V4(source))) = s.recv_from(buf) else {
                break;
            };
            if n <= 4096
                && source.ip().is_link_local()
                && let Ok(msg) = serde_json::from_slice::<Beacon>(&buf[..n])
                && msg.v == 1
                && msg.t == "beacon"
                && crate::valid_id(&msg.id)
                && msg.id != own_id
            {
                dirty |= record(seen, *source.ip(), msg, Instant::now());
            }
        }
    }
    dirty
}

#[test]
fn usb4_broadcast_is_scoped_per_adapter_even_with_wifi() {
    let mut routes = Broadcasts::default();
    let wifi = Ipv4Addr::new(192, 168, 0, 255);
    let direct = Ipv4Addr::new(169, 254, 255, 255);
    let a = Ipv4Addr::new(169, 254, 10, 1);
    let b = Ipv4Addr::new(169, 254, 20, 1);
    routes.add(Ipv4Addr::new(192, 168, 0, 1), 24, Some(wifi));
    routes.add(a, 16, None);
    routes.add(b, 16, Some(direct));
    assert_eq!(routes.shared, [wifi].into());
    assert_eq!(routes.direct, [(a, direct), (b, direct)].into());
}

#[test]
fn phone_invite_advertises_only_the_independent_listener() {
    let primary = Endpoint {
        id: "desktop".into(),
        name: "Desktop".into(),
        fp: "ab".repeat(32),
        port: SESSION_PORT,
    };
    let guest = "f1".repeat(16);
    let addr = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 88), SESSION_PORT);
    let (report, _rx) = flume::bounded(1);
    let request = Request::InvitePhone(
        guest.clone(),
        addr,
        Endpoint {
            id: "independent".into(),
            name: "Desktop · Phone".into(),
            fp: "cd".repeat(32),
            port: 55000,
        },
        report.clone(),
    );
    let (target, route, endpoint) = primary.invitation(&request).unwrap();
    assert_eq!((target, route), (guest.as_str(), addr));
    let message: serde_json::Value =
        serde_json::from_slice(&endpoint.packet("invite").unwrap()).unwrap();
    assert_eq!(message["id"], "independent");
    assert_eq!(message["port"], 55000);
    assert_eq!(message["fp"], "cd".repeat(32));
    assert_eq!(message["role"], "host");
    assert!(
        primary
            .invitation(&Request::InvitePhone(guest, addr, primary.clone(), report))
            .is_none()
    );
}

#[test]
fn mobile_beacons_are_invitation_only_and_expire() {
    let ip = Ipv4Addr::new(192, 168, 1, 88);
    let now = Instant::now();
    for os in ["android", "ios"] {
        let id = "94".repeat(16);
        let addr = SocketAddrV4::new(ip, SESSION_PORT);
        let mut seen = HashMap::new();
        let frame = |kind: &str, role: &str| {
            serde_json::from_value(serde_json::json!({
                "t":kind,"v":1,"role":role,"os":os,"id":id,"name":"Phone","fp":"",
                "port":SESSION_PORT,"ap":1,"phost":12345
            }))
            .unwrap()
        };
        assert!(!record(&mut seen, ip, frame("invite", "guest"), now));
        assert!(!record(&mut seen, ip, frame("beacon", "host"), now));
        assert!(!record(
            &mut seen,
            Ipv4Addr::BROADCAST,
            frame("beacon", "guest"),
            now
        ));
        assert!(record(&mut seen, ip, frame("beacon", "guest"), now));
        assert!(seen[&id].platform.mobile());
        assert!(!invite_mobile(
            &mut seen,
            &id,
            SocketAddrV4::new(ip, 12345),
            now,
            |_| unreachable!()
        ));
        assert!(!invite_mobile(
            &mut seen,
            "other",
            addr,
            now,
            |_| unreachable!()
        ));
        assert!(invite_mobile(&mut seen, &id, addr, now, |target| {
            assert_eq!(target, ip);
            Ok(10)
        }));
        assert!(!invite_mobile(
            &mut seen,
            &id,
            addr,
            now,
            |_| unreachable!()
        ));
        assert!(!invite_mobile(
            &mut seen,
            &id,
            addr,
            now + STALE + INTERVAL,
            |_| unreachable!()
        ));
    }
}

#[test]
fn linux_beacon_and_invitation_share_one_device() {
    let mut seen = HashMap::new();
    let ip = Ipv4Addr::new(192, 168, 1, 42);
    for kind in ["beacon", "invite"] {
        let beacon = serde_json::from_value(serde_json::json!({
            "v":1, "t":kind, "id":"workstation", "os":"linux", "port":48000
        }))
        .unwrap();
        assert!(record(&mut seen, ip, beacon, Instant::now()));
    }
    let device = &seen["workstation"];
    assert_eq!(device.platform, Platform::Linux);
    assert_eq!(device.name, "Linux");
    assert_eq!(device.routes[&ip].0, 48000);
    assert!(device.invited.is_some());
}

/// Probe only the single LAN address entered locally. As with a broadcast,
/// a response is just a sighting; the user must still invite a device.
pub fn mobile_target(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local()
}

#[test]
fn tablet_probe_is_limited_to_private_or_link_local_addresses() {
    assert!(mobile_target(Ipv4Addr::new(192, 168, 1, 10)));
    assert!(mobile_target(Ipv4Addr::new(169, 254, 12, 3)));
    for ip in [
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::BROADCAST,
        Ipv4Addr::UNSPECIFIED,
        Ipv4Addr::new(224, 0, 0, 1),
        Ipv4Addr::new(203, 0, 113, 5),
    ] {
        assert!(!mobile_target(ip));
    }
}

fn expire(seen: &mut HashMap<String, Sighting>, now: Instant) -> bool {
    let mut dirty = false;
    seen.retain(|_, s| {
        if s.sent.is_some_and(|t| now.duration_since(t) > STALE) {
            s.sent = None;
            dirty = true;
        }
        if s.invited.is_some_and(|t| now.duration_since(t) > STALE) {
            s.invited = None;
            dirty = true;
        }
        let before = s.routes.len();
        s.routes
            .retain(|_, (_, last)| now.duration_since(*last) <= STALE);
        dirty |= before != s.routes.len();
        !s.routes.is_empty()
    });
    dirty
}

// On some platforms the monotonic clock stops during suspend. Use wall
// time only to invalidate sightings. Cooldowns use the monotonic clock.
fn interrupted_poll(last: (Instant, SystemTime), now: (Instant, SystemTime)) -> bool {
    now.0.duration_since(last.0) > STALE
        || now
            .1
            .duration_since(last.1)
            .is_ok_and(|elapsed| elapsed > STALE)
}

#[test]
fn stale_poll_detects_wake_even_when_only_one_clock_advances() {
    let (mono, wall) = (Instant::now(), SystemTime::now());
    let later = STALE + INTERVAL;
    assert!(interrupted_poll((mono, wall), (mono, wall + later)));
    assert!(interrupted_poll((mono, wall + later), (mono + later, wall)));
    assert!(!interrupted_poll(
        (mono, wall + later),
        (mono + INTERVAL, wall)
    ));
    assert!(!interrupted_poll(
        (mono, wall),
        (mono + STALE, wall + STALE)
    ));
}

#[test]
fn expiry_precedes_same_address_reappearance_and_renewed_invite() {
    let ip = Ipv4Addr::new(192, 168, 1, 42);
    let mut seen = HashMap::new();
    let packet = |kind: &str| {
        serde_json::from_value(serde_json::json!({
            "t":kind, "v":1, "id":"workstation", "os":"linux"
        }))
        .unwrap()
    };
    let start = Instant::now();
    assert!(record(&mut seen, ip, packet("invite"), start));
    assert!(!record(&mut seen, ip, packet("beacon"), start + INTERVAL));
    assert!(!expire(&mut seen, start + STALE));
    let renewed = start + STALE + INTERVAL;
    assert!(expire(&mut seen, renewed));
    assert!(seen["workstation"].invited.is_none());
    assert!(record(&mut seen, ip, packet("invite"), renewed));
    let back = renewed + STALE + INTERVAL;
    assert!(expire(&mut seen, back));
    assert!(seen.is_empty());
    assert!(record(&mut seen, ip, packet("beacon"), back));
    assert!(seen["workstation"].invited.is_none());
}

/// The refresh channel is owned by the supervisor. Dropping it closes the socket.
pub fn watch(
    id: String,
    name: String,
    fp: String,
    session_port: u16,
    refresh: flume::Receiver<Request>,
    mut changed: impl FnMut(Vec<Nearby>, &BTreeMap<Ipv4Addr, String>),
) -> io::Result<()> {
    let port = std::env::var("TWINDESK_DISCOVERY_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|p| *p != 0)
        .unwrap_or(DISCOVERY_PORT);
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))?;
    socket.set_broadcast(true)?;
    socket.set_read_timeout(Some(Duration::from_millis(300)))?;
    let probe = serde_json::to_vec(&serde_json::json!({"t":"probe","v":1,"id":id}))?;
    let primary = Endpoint {
        id,
        name,
        fp,
        port: session_port,
    };
    let beacon = primary.packet("beacon")?;
    let mut seen = HashMap::<String, Sighting>::new();
    let mut previous = Vec::new();
    let mut publish = |seen: &HashMap<String, Sighting>,
                       addresses: &BTreeMap<Ipv4Addr, String>,
                       network_changed: bool| {
        let mut result: Vec<_> = seen
            .iter()
            .map(|(id, d)| Nearby {
                id: id.clone(),
                name: d.name.clone(),
                platform: d.platform.clone(),
                invited: d.invited.is_some(),
                invitation_sent: d.sent.is_some(),
                addresses: d
                    .routes
                    .iter()
                    .map(|(&ip, &(port, _))| SocketAddrV4::new(ip, port))
                    .collect(),
            })
            .collect();
        result.sort_by(|a, b| {
            b.invited
                .cmp(&a.invited)
                .then(a.name.cmp(&b.name))
                .then(a.id.cmp(&b.id))
        });
        if previous != result || network_changed {
            previous = result.clone();
            changed(result, addresses);
        }
    };
    let mut addresses = BTreeMap::new();
    let mut links = BTreeMap::new();
    let mut next = Instant::now();
    let mut repeat_probe = None;
    let mut announcement = 0u32;
    let mut buf = [0; 65536];
    let mut replies = 0;
    let mut packet: Option<io::Result<_>> = None;
    let mut last_poll = (Instant::now(), SystemTime::now());
    while !refresh.is_disconnected() {
        let request = refresh.try_recv().ok();
        let requested = matches!(request, Some(Request::Refresh));
        let now = Instant::now();
        let poll = (now, SystemTime::now());
        let resumed = interrupted_poll(last_poll, poll);
        last_poll = poll;
        if requested || resumed || now >= next {
            let (targets, local) = interfaces();
            let network_changed = addresses != local;
            let refresh_now = requested || resumed || network_changed;
            if refresh_now {
                links.clear();
                repeat_probe = Some(now + Duration::from_millis(500));
            }
            if resumed || network_changed {
                addresses = local;
                seen.clear();
                publish(&seen, &addresses, network_changed);
            } else if requested {
                seen.retain(|_, d| d.invited.is_some());
            }
            targets.send(&socket, &mut links, port, &beacon);
            if refresh_now || announcement.is_multiple_of(5) {
                targets.send(&socket, &mut links, port, &probe);
            }
            announcement = announcement.wrapping_add(1);
            replies = 0;
            next = now + INTERVAL;
        } else if repeat_probe.is_some_and(|at| now >= at) {
            repeat_probe = None;
            interfaces().0.send(&socket, &mut links, port, &probe);
        }
        // A fresh beacon or invite from the same address must not overwrite
        // an expired sighting before its removal reaches the dialler.
        if expire(&mut seen, now) {
            publish(&seen, &addresses, false);
        }
        if let Some(Request::ProbeMobile(ip)) = &request
            && mobile_target(*ip)
            && !addresses.contains_key(ip)
        {
            let outbound = if ip.is_link_local() && links.len() == 1 {
                links.values().next().unwrap()
            } else {
                &socket
            };
            let _ = outbound.send_to(&probe, (*ip, port));
        }
        let mut dirty = requested;
        let sent = request
            .as_ref()
            .and_then(|r| primary.invitation(r))
            .is_some_and(|(id, addr, endpoint)| {
                // Phones initiate WSS. The invitation always goes to the fixed
                // discovery port, never a guest-supplied service or phone port.
                invite_mobile(&mut seen, id, addr, now, |ip| {
                    socket.send_to(&endpoint.packet("invite")?, (ip, port))
                })
            });
        dirty |= sent;
        if let Some(Request::InvitePhone(_, _, _, result)) = request {
            let _ = result.try_send(sent);
        }
        match packet {
            None | Some(Ok((_, std::net::SocketAddr::V6(_)))) => {}
            Some(Ok((n, std::net::SocketAddr::V4(source)))) => {
                let ip = *source.ip();
                if n <= 4096
                    && let Ok(msg) = serde_json::from_slice::<Beacon>(&buf[..n])
                    && msg.v == 1
                    && crate::valid_id(&msg.id)
                    && msg.id != primary.id
                {
                    if msg.t == "probe" && replies < 64 {
                        let reply = if ip.is_link_local() && links.len() == 1 {
                            links.values().next().unwrap()
                        } else {
                            &socket
                        };
                        let _ = reply.send_to(&beacon, source);
                        replies += 1;
                    } else if matches!(msg.t.as_str(), "beacon" | "invite") {
                        dirty |= record(&mut seen, ip, msg, now);
                    }
                }
            }
            Some(Err(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                        // Windows can report a failed unicast UDP reply here.
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionRefused
                ) =>
            {
                // Expire silently departed computers even if the network is quiet.
            }
            Some(Err(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::NetworkDown
                        | io::ErrorKind::NetworkUnreachable
                        | io::ErrorKind::HostUnreachable
                        | io::ErrorKind::AddrNotAvailable
                ) =>
            {
                // A disappearing interface can fail recv_from immediately.
                // Keep aging routes and re-enumerating interfaces after wake.
                std::thread::sleep(Duration::from_millis(300));
            }
            Some(Err(e)) => return Err(e),
        }
        dirty |= direct_replies(&links, &primary.id, &mut seen, &mut buf);
        if dirty {
            publish(&seen, &addresses, false);
        }
        // Process this packet after checking the clocks on the next turn.
        // Sleep may have started in recv_from, even with a short timeout.
        packet = Some(socket.recv_from(&mut buf));
    }
    Ok(())
}

#[test]
#[ignore = "requires an active IPv4 link-local network adapter"]
fn live_link_local_discovery_and_unicast_reply() {
    let (routes, local) = interfaces();
    let (&ip, &dest) = routes
        .direct
        .first_key_value()
        .expect("connect a direct adapter");
    assert!(local.contains_key(&ip));
    let socket = crate::direct::broadcast_socket(ip).unwrap();
    assert_eq!(socket.local_addr().unwrap().ip(), ip);
    // UDP connect only requests route selection. Send no test data to peers.
    socket.connect((dest, DISCOVERY_PORT)).unwrap();
    assert_eq!(socket.local_addr().unwrap().ip(), ip);
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        let mut index = 0u32;
        let mut length = std::mem::size_of_val(&index) as libc::socklen_t;
        // SAFETY: both output buffers are live and the length matches a u32.
        let result = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_BOUND_IF,
                (&raw mut index).cast(),
                &mut length,
            )
        };
        assert_eq!(result, 0);
        assert_ne!(index, 0);
        assert!(
            crate::direct::interfaces()
                .unwrap()
                .iter()
                .any(|n| n.ip() == ip && n.index == Some(index))
        );
    }
    // Simulate a v1 unicast response to the probe's ephemeral source port.
    let rx = UdpSocket::bind((ip, 0)).unwrap();
    rx.set_nonblocking(true).unwrap();
    let tx = UdpSocket::bind((ip, 0)).unwrap();
    let beacon = Endpoint {
        id: "test-peer".into(),
        name: "test".into(),
        fp: "".into(),
        port: SESSION_PORT,
    };
    tx.send_to(&beacon.packet("beacon").unwrap(), rx.local_addr().unwrap())
        .unwrap();
    let links = BTreeMap::from([(ip, rx)]);
    let mut seen = HashMap::new();
    let until = Instant::now() + Duration::from_secs(1);
    while !direct_replies(&links, "here", &mut seen, &mut [0; 4096]) {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(seen["test-peer"].routes[&ip].0, SESSION_PORT);
}
