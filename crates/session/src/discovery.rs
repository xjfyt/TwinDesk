//! IPv4 discovery on a dedicated socket. Advertisements are never credentials.
use if_addrs::IfAddr;
use serde::Deserialize;
use std::{
    collections::{BTreeSet, HashMap},
    io,
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
    time::{Duration, Instant},
};

const DISCOVERY_PORT: u16 = 47801;
const SESSION_PORT: u16 = 47800;
const INTERVAL: Duration = Duration::from_secs(2);
const STALE: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub enum Platform {
    #[serde(rename = "mac")]
    Mac,
    #[serde(rename = "win")]
    Windows,
}

/// Untrusted discovery metadata; never use it to authorize a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nearby {
    pub id: String,
    pub name: String,
    pub platform: Platform,
    pub invited: bool,
    pub addresses: BTreeSet<SocketAddrV4>,
}

#[derive(Deserialize)]
struct Beacon {
    t: String,
    v: u8,
    id: String,
    name: Option<String>,
    os: Option<Platform>,
    port: Option<u16>,
}

struct Sighting {
    last: Instant,
    invited: Option<Instant>,
    beacon: Beacon,
}

fn record(devices: &mut HashMap<String, Nearby>, source: Ipv4Addr, seen: &Sighting) {
    let b = &seen.beacon;
    let platform = b.os.clone().unwrap_or(Platform::Mac);
    let port = b.port.filter(|p| *p != 0).unwrap_or(SESSION_PORT);
    if devices.len() >= 128 && !devices.contains_key(&b.id) {
        return;
    }
    let device = devices.entry(b.id.clone()).or_insert_with(|| {
        let fallback = match platform {
            Platform::Mac => "Mac",
            Platform::Windows => "PC",
        };
        let name = b
            .name
            .as_deref()
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .take(100)
            .collect::<String>();
        Nearby {
            id: b.id.clone(),
            name: if name.trim().is_empty() {
                fallback.into()
            } else {
                name
            },
            platform,
            invited: false,
            addresses: BTreeSet::new(),
        }
    });
    device.invited |= seen.invited.is_some();
    if device.addresses.len() < 16 {
        device.addresses.insert(SocketAddrV4::new(source, port));
    }
}

fn interfaces() -> (BTreeSet<Ipv4Addr>, BTreeSet<Ipv4Addr>) {
    let mut broadcasts = BTreeSet::from([Ipv4Addr::BROADCAST]);
    let mut local = BTreeSet::new();
    for nic in if_addrs::get_if_addrs().unwrap_or_default() {
        if let IfAddr::V4(v4) = nic.addr
            && !v4.ip.is_loopback()
            && !v4.ip.is_unspecified()
        {
            local.insert(v4.ip);
            if let Some(ip) = v4.broadcast
                && ip != v4.ip
            {
                broadcasts.insert(ip);
            }
        }
    }
    (broadcasts, local)
}

/// The refresh channel is owned by the supervisor. Dropping it closes the socket.
pub fn watch(
    id: String,
    name: String,
    fp: String,
    session_port: u16,
    refresh: flume::Receiver<()>,
    mut changed: impl FnMut(Vec<Nearby>, Vec<Ipv4Addr>),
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
    let beacon = serde_json::to_vec(&serde_json::json!({
        "t":"beacon","role":"host","v":1,"id":id,"name":name,"fp":fp,
        "port":session_port,"os":if cfg!(windows) { "win" } else { "mac" }
    }))?;
    let mut seen = HashMap::<_, Sighting>::new();
    let mut previous = Vec::new();
    let mut addresses = BTreeSet::new();
    let mut next = Instant::now();
    let mut announcement = 0u32;
    let mut buf = [0; 65536];
    let mut replies = 0;
    while !refresh.is_disconnected() {
        let requested = refresh.try_recv().is_ok();
        let mut network_changed = false;
        let now = Instant::now();
        if requested || now >= next {
            if requested {
                seen.clear();
            }
            let (targets, local) = interfaces();
            if addresses != local {
                network_changed = true;
                addresses = local;
                seen.clear();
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
        }
        let mut dirty = requested || network_changed;
        match socket.recv_from(&mut buf) {
            Ok((n, source)) => {
                let std::net::IpAddr::V4(ip) = source.ip() else {
                    continue;
                };
                if n <= 4096
                    && let Ok(msg) = serde_json::from_slice::<Beacon>(&buf[..n])
                    && msg.v == 1
                    && (1..=256).contains(&msg.id.len())
                    && msg.id != id
                {
                    if msg.t == "probe" && replies < 64 {
                        let _ = socket.send_to(&beacon, source);
                        replies += 1;
                    } else if matches!(msg.t.as_str(), "beacon" | "invite") && source.port() == port
                    {
                        let key = (msg.id.clone(), ip);
                        if seen.len() < 256 || seen.contains_key(&key) {
                            let invited = if msg.t == "invite" {
                                Some(now)
                            } else {
                                seen.get(&key).and_then(|s| s.invited)
                            };
                            seen.insert(
                                key,
                                Sighting {
                                    last: now,
                                    invited,
                                    beacon: msg,
                                },
                            );
                            dirty = true;
                        }
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                // Expire silently departed computers even if the network is quiet.
            }
            Err(e) => return Err(e),
        }
        let before = seen.len();
        seen.retain(|_, s| {
            if s.invited.is_some_and(|t| now.duration_since(t) > STALE) {
                s.invited = None;
                dirty = true;
            }
            now.duration_since(s.last) <= STALE
        });
        if !dirty && before == seen.len() {
            continue;
        }
        let mut devices = HashMap::new();
        for ((_, ip), sighting) in &seen {
            record(&mut devices, *ip, sighting);
        }
        let mut result: Vec<_> = devices.into_values().collect();
        result.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        if previous != result || network_changed {
            previous = result.clone();
            changed(result, addresses.iter().copied().collect());
        }
    }
    Ok(())
}
