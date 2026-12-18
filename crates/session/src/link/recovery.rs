//! One dialler per lost session. A discovery snapshot may change the route,
//! never the peer, credentials, stop decision or remaining retry budget.
use super::{local_network, store::Store, wire};
use crate::discovery::Nearby;
use std::{net::SocketAddrV4, time::Duration};
use tokio::time::Instant;

const RETRIES: usize = 5;
const COOLDOWN: Duration = Duration::from_secs(90);
// Leave room for a long sleep or network outage after timed retries run out.
const LIMIT: usize = RETRIES + 2;

#[derive(Clone, Copy)]
enum Plan {
    Stopped,
    Dialling {
        rediscovered: bool,
    },
    At(Instant),
    Cooling(Instant),
    Discovery {
        invite_only: bool,
        at: Option<Instant>,
    },
}

impl Plan {
    fn wait(invite_only: bool) -> Self {
        Self::Discovery {
            invite_only,
            at: None,
        }
    }
}

pub(super) struct Recovery {
    enabled: bool,
    plan: Plan,
    attempts: usize,
    routes: Vec<SocketAddrV4>,
    invited: bool,
    tried: Vec<SocketAddrV4>,
}

impl Recovery {
    pub fn new(store: &Store, enabled: bool) -> Self {
        // If both roles have been paired, elect just one at startup. After
        // login only the actual guest is responsible for the next redial.
        let pin = store
            .peer()
            .filter(|p| {
                !store.is_machine() && (p.token_hash.is_none() || store.id() < p.id.as_str())
            })
            .and_then(|p| p.pin.as_ref());
        Self {
            enabled,
            plan: match pin {
                Some(pin) if pin.address.is_some() => {
                    Plan::At(Instant::now() + Duration::from_secs(1))
                }
                Some(_) => Plan::wait(false),
                None => Plan::Stopped,
            },
            attempts: 0,
            routes: vec![],
            invited: false,
            tried: vec![],
        }
    }

    pub fn enable(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn stop(&mut self) {
        self.plan = Plan::Stopped;
        self.attempts = 0;
        self.tried.clear();
    }

    pub fn discovered(&mut self, id: Option<&str>, devices: Vec<Nearby>) {
        let device = devices
            .into_iter()
            .find(|d| !d.platform.mobile() && Some(d.id.as_str()) == id);
        let invited = device.as_ref().is_some_and(|d| d.invited);
        let mut routes: Vec<_> = device
            .into_iter()
            .flat_map(|d| d.addresses)
            .filter(|a| a.port() != 0 && local_network(*a.ip()))
            .take(16)
            .collect();
        let invite = invited && !self.invited;
        let fresh = routes.iter().any(|a| !self.routes.contains(a));
        // Discovery may keep an old DHCP lease for another ten seconds.
        routes.sort_by_key(|a| self.routes.iter().position(|old| old == a));
        self.invited = invited;
        self.routes = routes;
        if let Plan::Dialling { rediscovered } = &mut self.plan {
            *rediscovered = !self.routes.is_empty() && (*rediscovered || fresh || invite);
        }
        if let Plan::Discovery { invite_only, at } = &mut self.plan {
            if *invite_only && (!invited || self.routes.is_empty()) {
                *at = None;
            } else if !self.routes.is_empty() && (invite || (!*invite_only && fresh)) {
                self.tried.clear();
                *at = Some(Instant::now() + Duration::from_millis(300));
            }
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        match self.plan {
            Plan::At(at) | Plan::Cooling(at) if self.enabled => Some(at),
            Plan::Discovery { at, .. } if self.enabled => at,
            _ => None,
        }
    }

    pub fn dial(&mut self, store: &Store) -> Option<SocketAddrV4> {
        let deadline = self.deadline()?;
        // A changed beacon never shortens this interval. Only one probe per
        // interval until the link is stable, even if the network flaps.
        if matches!(self.plan, Plan::Cooling(_)) {
            if Instant::now() < deadline {
                return None;
            }
            self.attempts = LIMIT - 1;
        }
        self.plan = Plan::Stopped;
        if store.is_machine() || self.attempts >= LIMIT {
            return None;
        }
        let saved = store.peer()?.pin.as_ref()?.address;
        if saved.is_none() && self.routes.is_empty() {
            self.plan = Plan::wait(false);
            return None;
        }
        // Prefer a live route. Include the proven address even if absent
        // from discovery and rotate through alternatives after failures.
        let addr = self
            .routes
            .iter()
            .copied()
            .chain(saved)
            .find(|a| !self.tried.contains(a))
            .or_else(|| {
                self.tried.clear();
                self.routes.first().copied().or(saved)
            })?;
        self.tried.push(addr);
        self.attempts += 1;
        self.plan = Plan::Dialling {
            rediscovered: false,
        };
        Some(addr)
    }

    pub fn lost(&mut self, err: anyhow::Error, eligible: bool, stable: bool) -> String {
        if stable {
            self.stop();
        }
        if eligible && self.enabled {
            if err.is::<wire::Asleep>() {
                self.attempts = self.attempts.min(LIMIT - 1);
                self.plan = Plan::wait(true);
                return format!("{err}，等待唤醒邀请");
            }
            if err.is::<wire::Interrupted>() {
                if self.attempts >= LIMIT {
                    self.plan = Plan::Cooling(Instant::now() + COOLDOWN);
                    return format!("{err}，90 秒后重试");
                }
                if self.attempts >= RETRIES {
                    // Discovery only publishes changes. A new IP can arrive
                    // during the very last timeout on the old address.
                    if matches!(self.plan, Plan::Dialling { rediscovered: true }) {
                        self.tried.clear();
                        self.plan = Plan::Discovery {
                            invite_only: false,
                            at: Some(Instant::now() + Duration::from_secs(1)),
                        };
                        return format!("{err}，准备尝试重新发现的设备");
                    }
                    self.plan = Plan::Discovery {
                        invite_only: false,
                        at: Some(Instant::now() + COOLDOWN),
                    };
                    return format!("{err}，等待重新发现设备或延时重试");
                }
                let delay = Duration::from_secs((self.attempts + 1).min(3) as u64);
                self.plan = Plan::At(Instant::now() + delay);
                return format!("{err}，准备重连（{}/{RETRIES}）", self.attempts + 1);
            }
        }
        self.stop();
        err.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{discovery::Platform, link::store::Pin};
    use std::net::Ipv4Addr;

    const SAVED: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 2), 47800);
    const MOVED: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 5), 47802);

    fn paired() -> Store {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        store
            .remember("host", |p| {
                p.pin = Some(Pin {
                    fp: [1; 32],
                    token: "ab".repeat(32),
                    address: Some(SAVED),
                });
            })
            .unwrap();
        store
    }

    fn sighting(id: &str, address: SocketAddrV4, invited: bool) -> Nearby {
        Nearby {
            id: id.into(),
            name: "untrusted".into(),
            platform: Platform::Mac,
            invitation_sent: false,
            invited,
            addresses: [address].into(),
        }
    }

    #[test]
    fn discovery_changes_only_the_candidate_not_the_saved_pair() {
        let store = paired();
        let mut r = Recovery::new(&store, false);
        r.discovered(
            Some("host"),
            vec![
                sighting("other", MOVED, true),
                sighting("host", "203.0.113.2:47800".parse().unwrap(), true),
            ],
        );
        assert!(r.dial(&store).is_none());
        r.enable(true);
        assert_eq!(r.dial(&store), Some(SAVED));
        r.lost(wire::Interrupted.into(), true, false);
        r.discovered(Some("host"), vec![sighting("host", MOVED, false)]);
        assert_eq!(r.dial(&store), Some(MOVED));
        let peer = store.peer().unwrap();
        assert_eq!(peer.pin.as_ref().unwrap().address, Some(SAVED));
        assert_ne!(peer.name, "untrusted");
        r.lost(anyhow::anyhow!("identity mismatch"), true, false);
        r.discovered(Some("host"), vec![sighting("host", SAVED, true)]);
        assert!(r.deadline().is_none());
    }

    #[test]
    fn explicit_sleep_needs_a_new_invite_and_stop_overrides_it() {
        let store = paired();
        let mut r = Recovery::new(&store, true);
        let seen = |invite| vec![sighting("host", MOVED, invite)];
        r.discovered(Some("host"), seen(true));
        r.lost(wire::Asleep.into(), true, true);
        r.discovered(Some("host"), seen(true));
        assert!(r.deadline().is_none());
        r.discovered(Some("host"), seen(false));
        assert!(r.deadline().is_none());
        r.discovered(Some("host"), seen(true));
        assert!(r.deadline().is_some());
        r.discovered(Some("host"), vec![]);
        assert!(r.deadline().is_none());
        r.discovered(Some("host"), seen(true));
        assert_eq!(r.dial(&store), Some(MOVED));
        r.lost(wire::Interrupted.into(), true, false);
        r.stop();
        r.enable(false);
        r.enable(true);
        r.discovered(Some("host"), vec![]);
        r.discovered(Some("host"), seen(true));
        assert!(r.deadline().is_none());
    }

    #[test]
    fn flapping_links_and_repeated_beacons_cannot_reset_the_budget() {
        let store = paired();
        let mut r = Recovery::new(&store, true);
        for _ in 0..RETRIES {
            assert_eq!(r.dial(&store), Some(SAVED));
            r.lost(wire::Interrupted.into(), true, false);
        }
        let seen = || vec![sighting("host", MOVED, false)];
        for _ in RETRIES..LIMIT {
            assert!(r.deadline().unwrap() > Instant::now() + Duration::from_secs(80));
            r.discovered(Some("host"), vec![]);
            r.discovered(Some("host"), seen());
            assert_eq!(r.dial(&store), Some(MOVED));
            r.lost(wire::Interrupted.into(), true, false);
            r.discovered(Some("host"), seen());
            assert!(r.deadline().unwrap() > Instant::now() + Duration::from_secs(80));
        }
        r.discovered(Some("host"), vec![]);
        r.discovered(Some("host"), seen());
        assert!(r.dial(&store).is_none());
        r.plan = Plan::Cooling(Instant::now());
        assert_eq!(r.dial(&store), Some(SAVED));
        r.lost(wire::Interrupted.into(), true, false);
        assert!(r.dial(&store).is_none());
        r.stop();
        assert!(r.deadline().is_none());
    }

    #[test]
    fn new_route_during_last_timeout_is_not_lost() {
        let store = paired();
        let mut r = Recovery::new(&store, true);
        for _ in 1..RETRIES {
            assert_eq!(r.dial(&store), Some(SAVED));
            r.lost(wire::Interrupted.into(), true, false);
        }
        assert_eq!(r.dial(&store), Some(SAVED));
        r.discovered(Some("host"), vec![sighting("host", MOVED, false)]);
        r.lost(wire::Interrupted.into(), true, false);
        assert_eq!(r.dial(&store), Some(MOVED));
        r.lost(wire::Interrupted.into(), true, false);
        assert!(r.deadline().unwrap() > Instant::now() + Duration::from_secs(80));
    }

    #[test]
    fn no_automatic_pairing_or_reverse_dial() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let mut r = Recovery::new(&store, true);
        r.discovered(None, vec![sighting("host", MOVED, true)]);
        assert!(r.dial(&store).is_none());
        store
            .remember("host", |p| p.token_hash = Some([0; 32]))
            .unwrap();
        let mut r = Recovery::new(&store, true);
        r.discovered(Some("host"), vec![sighting("host", MOVED, true)]);
        assert!(r.dial(&store).is_none());
    }
}
