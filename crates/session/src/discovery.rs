//! IPv4 discovery on a dedicated socket. Advertisements are never credentials.
use if_addrs::IfAddr;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io,
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
    time::{Duration, Instant},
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

fn interfaces() -> (BTreeSet<Ipv4Addr>, BTreeMap<Ipv4Addr, String>) {
    let mut broadcasts = BTreeSet::from([Ipv4Addr::BROADCAST]);
    let mut local = BTreeMap::new();
    for nic in if_addrs::get_if_addrs().unwrap_or_default() {
        if let IfAddr::V4(v4) = nic.addr
            && !v4.ip.is_loopback()
            && !v4.ip.is_unspecified()
        {
            local.insert(v4.ip, nic.name);
            // Some direct adapters report no broadcast even with a /16.
            if v4.ip.is_link_local() && v4.prefixlen == 16 {
                broadcasts.insert(Ipv4Addr::new(169, 254, 255, 255));
            }
            if let Some(ip) = v4.broadcast
                && ip != v4.ip
            {
                broadcasts.insert(ip);
            }
        }
    }
    (broadcasts, local)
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
    let mut addresses = BTreeMap::new();
    let mut next = Instant::now();
    let mut repeat_probe = None;
    let mut announcement = 0u32;
    let mut buf = [0; 65536];
    let mut replies = 0;
    while !refresh.is_disconnected() {
        let request = refresh.try_recv().ok();
        let requested = matches!(request, Some(Request::Refresh));
        let mut network_changed = false;
        let now = Instant::now();
        if requested || now >= next {
            if requested {
                seen.retain(|_, d| d.invited.is_some());
                repeat_probe = Some(now + Duration::from_millis(500));
            }
            let (targets, local) = interfaces();
            if addresses != local {
                network_changed = true;
                addresses = local;
                seen.clear();
                // Publish route removal before recv_from: the first reply
                // on a new interface can have exactly the previous address.
                if !previous.is_empty() {
                    previous.clear();
                    changed(Vec::new(), &addresses);
                    network_changed = false;
                }
            }
            for ip in targets {
                let _ = socket.send_to(&beacon, (ip, port));
                if requested || announcement.is_multiple_of(5) {
                    let _ = socket.send_to(&probe, (ip, port));
                }
            }
            announcement = announcement.wrapping_add(1);
            replies = 0;
            next = now + INTERVAL;
        } else if repeat_probe.is_some_and(|at| now >= at) {
            repeat_probe = None;
            for ip in interfaces().0 {
                let _ = socket.send_to(&probe, (ip, port));
            }
        }
        let mut dirty = requested || network_changed;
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
        let packet = socket.recv_from(&mut buf);
        let now = Instant::now();
        match packet {
            Ok((n, source)) => {
                let std::net::IpAddr::V4(ip) = source.ip() else {
                    continue;
                };
                if n <= 4096
                    && let Ok(msg) = serde_json::from_slice::<Beacon>(&buf[..n])
                    && msg.v == 1
                    && crate::valid_id(&msg.id)
                    && msg.id != primary.id
                {
                    if msg.t == "probe" && replies < 64 {
                        let _ = socket.send_to(&beacon, source);
                        replies += 1;
                    } else if matches!(msg.t.as_str(), "beacon" | "invite") {
                        dirty |= record(&mut seen, ip, msg, now);
                    }
                }
            }
            Err(e)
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
            Err(e)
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
            Err(e) => return Err(e),
        }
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
        if !dirty {
            continue;
        }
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
            changed(result, &addresses);
        }
    }
    Ok(())
}
