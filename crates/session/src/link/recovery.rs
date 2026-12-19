//! One dialler per lost session. A discovery snapshot may change the route,
//! never the peer, credentials, stop decision or remaining retry budget.
use super::{local_network, store::Store, wire};
use crate::discovery::Nearby;
use std::{net::SocketAddrV4, time::Duration};
use tokio::time::Instant;

const RETRIES: usize = 5;
const ROUTE_DELAY: Duration = Duration::from_millis(300);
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
    Discovery(Option<Instant>),
    Sleeping {
        wake: Option<Instant>,
        cool_until: Option<Instant>,
    },
}

pub(super) struct Recovery {
    enabled: bool,
    pub direct_only: bool,
    plan: Plan,
    attempts: usize,
    routes: Vec<SocketAddrV4>,
    invited: bool,
    tried: Vec<SocketAddrV4>,
    maintenance: Option<flume::Receiver<()>>,
    restart_until: Option<Instant>,
}

impl Recovery {
    pub fn new(store: &Store, enabled: bool) -> Self {
        // Keep the last authenticated dialler across upgrades. Otherwise a
        // dual-role guest with a larger ID would wait forever on restart.
        let pin = store
            .peer()
            .filter(|p| {
                !store.is_machine()
                    && !p.last_usb
                    && p.last_guest
                        .unwrap_or_else(|| p.token_hash.is_none() || store.id() < p.id.as_str())
            })
            .and_then(|p| p.pin.as_ref());
        Self {
            enabled,
            direct_only: false,
            plan: match pin {
                Some(pin) if pin.address.is_some() => {
                    Plan::At(Instant::now() + Duration::from_secs(1))
                }
                Some(_) => Plan::Discovery(None),
                None => Plan::Stopped,
            },
            attempts: 0,
            routes: vec![],
            invited: false,
            tried: vec![],
            maintenance: None,
            restart_until: None,
        }
    }

    pub fn switch_route(&mut self, direct_only: bool) {
        self.stop();
        self.direct_only = direct_only;
        self.routes.clear();
        self.invited = false;
    }

    pub fn enable(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn pause(&mut self, until: flume::Receiver<()>) {
        self.maintenance = Some(until);
    }

    pub fn paused(&self) -> Option<&flume::Receiver<()>> {
        self.maintenance.as_ref().filter(|rx| !rx.is_disconnected())
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn stop(&mut self) {
        self.plan = Plan::Stopped;
        self.attempts = 0;
        self.tried.clear();
        self.restart_until = None;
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
            .filter(|a| !self.direct_only || a.ip().is_link_local())
            .take(16)
            .collect();
        let invite = invited && !self.invited;
        let mut fresh = routes
            .iter()
            .filter(|a| !self.routes.contains(a))
            .peekable();
        let changed = fresh.peek().is_some();
        let untried = fresh.any(|a| !self.tried.contains(a));
        // Discovery may keep an old DHCP lease for another ten seconds.
        routes.sort_by_key(|a| self.routes.iter().position(|old| old == a));
        self.invited = invited;
        self.routes = routes;
        // A DHCP change can arrive either during a failed dial or between
        // attempts. Bring the next attempt forward, never replenish it.
        let soon = Instant::now() + ROUTE_DELAY;
        if let Plan::At(at) = &mut self.plan
            && self.attempts > 0
            && self.restart_until.is_none()
            && untried
        {
            *at = (*at).min(soon);
        }
        if let Plan::Dialling { rediscovered } = &mut self.plan {
            let wake = if self.attempts >= RETRIES {
                changed || invite
            } else {
                untried
            };
            *rediscovered = !self.routes.is_empty() && (*rediscovered || wake);
        }
        match &mut self.plan {
            Plan::Sleeping { wake, .. } => {
                if !invited || self.routes.is_empty() {
                    *wake = None;
                } else if invite {
                    self.tried.clear();
                    *wake = Some(soon);
                }
            }
            Plan::Discovery(at) if !self.routes.is_empty() && (invite || changed) => {
                self.tried.clear();
                *at = Some(at.map_or(soon, |old| old.min(soon)));
            }
            _ => {}
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        if self.paused().is_some() {
            return None;
        }
        match self.plan {
            Plan::At(at) | Plan::Cooling(at) if self.enabled => Some(at),
            Plan::Discovery(at) | Plan::Sleeping { wake: at, .. } if self.enabled => at,
            _ => None,
        }
    }

    pub fn dial(&mut self, store: &Store) -> Option<SocketAddrV4> {
        self.deadline()?;
        // Once a fresh invitation survives the normal debounce, sleep has
        // ended. Keep the original cooldown even when the invitation expires.
        if let Plan::Cooling(until)
        | Plan::Sleeping {
            cool_until: Some(until),
            ..
        } = self.plan
        {
            if Instant::now() < until {
                self.plan = Plan::Cooling(until);
                return None;
            }
            self.attempts = LIMIT - 1;
        }
        self.plan = Plan::Stopped;
        if store.is_machine() || self.attempts >= LIMIT {
            return None;
        }
        let saved = store
            .peer()?
            .pin
            .as_ref()?
            .address
            .filter(|a| !self.direct_only || a.ip().is_link_local());
        if saved.is_none() && self.routes.is_empty() {
            self.plan = Plan::Discovery(None);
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
                self.plan = Plan::Sleeping {
                    wake: None,
                    cool_until: (self.attempts >= LIMIT).then(|| Instant::now() + COOLDOWN),
                };
                return format!("{err}，等待唤醒邀请");
            }
            if err.is::<wire::Interrupted>() {
                // A local UAC confirmation or installer can easily take longer
                // than five probes. Only an authenticated, online 1012 opens
                // this bounded window. Login replies cannot extend it.
                if err.is::<wire::Restarting>() && self.restart_until.is_none() {
                    self.restart_until = Some(Instant::now() + COOLDOWN);
                }
                if self.attempts >= RETRIES
                    && self.restart_until.is_some_and(|end| Instant::now() < end)
                {
                    self.attempts = RETRIES - 1;
                    self.plan = Plan::At(Instant::now() + Duration::from_secs(3));
                    return "等待对方重启或完成服务设置，3 秒后重试".into();
                }
                if self.attempts >= LIMIT {
                    self.plan = Plan::Cooling(Instant::now() + COOLDOWN);
                    return format!("{err}，90 秒后重试");
                }
                if self.attempts >= RETRIES {
                    // Discovery only publishes changes. A new IP can arrive
                    // during the very last timeout on the old address.
                    if matches!(self.plan, Plan::Dialling { rediscovered: true }) {
                        self.tried.clear();
                        self.plan = Plan::Discovery(Some(Instant::now() + Duration::from_secs(1)));
                        return format!("{err}，准备尝试重新发现的设备");
                    }
                    self.plan = Plan::Discovery(Some(Instant::now() + COOLDOWN));
                    return format!("{err}，等待重新发现设备或延时重试");
                }
                let delay = if matches!(self.plan, Plan::Dialling { rediscovered: true })
                    && self.restart_until.is_none()
                    && self.routes.iter().any(|a| !self.tried.contains(a))
                {
                    ROUTE_DELAY
                } else {
                    Duration::from_secs((self.attempts + 1).min(3) as u64)
                };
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

    #[test]
    fn maintenance_never_overrides_manual_stop_or_disabled_reconnect() {
        let store = paired();
        let mut r = Recovery::new(&store, true);
        for stop in [true, false] {
            let (guard, until) = flume::bounded(0);
            r.pause(until);
            r.lost(wire::Interrupted.into(), true, true);
            assert!(r.dial(&store).is_none());
            if stop {
                r.stop();
            } else {
                r.enable(false);
            }
            drop(guard);
            r.discovered(Some("host"), vec![sighting("host", MOVED, true)]);
            assert!(r.dial(&store).is_none());
        }
    }

    #[test]
    fn restart_window_is_bounded_and_respects_a_final_refusal() {
        let store = paired();
        let mut r = Recovery::new(&store, true);
        let restart = || anyhow::Error::new(wire::Interrupted).context(wire::Restarting);
        r.lost(restart(), true, true);
        let until = r.restart_until.unwrap();
        for _ in 0..LIMIT {
            assert_eq!(r.dial(&store), Some(SAVED));
            r.lost(wire::Interrupted.into(), true, false);
            assert!(r.deadline().unwrap() <= Instant::now() + Duration::from_secs(3));
            assert_eq!(r.restart_until, Some(until));
        }
        r.restart_until = Some(Instant::now());
        assert_eq!(r.dial(&store), Some(SAVED));
        r.lost(restart(), true, false);
        assert!(r.deadline().unwrap() > Instant::now() + Duration::from_secs(80));
        r.lost(anyhow::anyhow!("released"), true, false);
        assert!(r.dial(&store).is_none());
    }

    #[test]
    fn upgrade_keeps_the_authenticated_dialler_when_both_roles_are_paired() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        // This peer sorts first, so legacy profiles defer to that peer.
        for (guest, expected) in [(None, None), (Some(true), Some(SAVED)), (Some(false), None)] {
            store
                .remember("!", |p| {
                    p.token_hash = Some([2; 32]);
                    p.pin = Some(Pin {
                        fp: [1; 32],
                        token: "ab".repeat(32),
                        address: Some(SAVED),
                    });
                    p.last_guest = guest;
                })
                .unwrap();
            let reopened = Store::open(dir.path()).unwrap();
            assert_eq!(Recovery::new(&reopened, true).dial(&reopened), expected);
            assert!(Recovery::new(&reopened, false).dial(&reopened).is_none());
        }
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
    fn direct_recovery_ignores_saved_and_discovered_lan_addresses() {
        let store = paired();
        let mut r = Recovery::new(&store, true);
        r.direct_only = true;
        r.discovered(Some("host"), vec![sighting("host", MOVED, false)]);
        assert_eq!(r.dial(&store), None);
        let cable = SocketAddrV4::new(Ipv4Addr::new(169, 254, 12, 8), 47800);
        let mut device = sighting("host", MOVED, false);
        device.addresses.insert(cable);
        r.discovered(Some("host"), vec![device]);
        assert_eq!(r.dial(&store), Some(cable));
        r.lost(wire::Interrupted.into(), true, false);
        r.discovered(Some("host"), vec![sighting("host", MOVED, true)]);
        assert_eq!(r.dial(&store), None);
        r.switch_route(false);
        assert!(r.deadline().is_none());
        assert!(!r.direct_only);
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
    fn waking_after_seven_dials_cannot_reset_the_cooldown() {
        let store = paired();
        let mut r = Recovery::new(&store, true);
        let seen = |invite| vec![sighting("host", MOVED, invite)];
        r.attempts = LIMIT - 1;
        assert_eq!(r.dial(&store), Some(SAVED));
        let earliest = Instant::now() + COOLDOWN;
        r.lost(wire::Asleep.into(), true, false);
        r.discovered(Some("host"), seen(false));
        assert!(r.deadline().is_none());
        r.discovered(Some("host"), seen(true));
        r.discovered(Some("host"), vec![]);
        assert!(r.deadline().is_none());
        r.discovered(Some("host"), seen(true));
        assert!(r.dial(&store).is_none());
        let due = r.deadline().unwrap();
        assert!(due >= earliest);
        assert_eq!(r.attempts, LIMIT);
        r.discovered(Some("host"), seen(false));
        r.discovered(Some("host"), seen(true));
        assert_eq!(r.deadline(), Some(due));
        r.plan = Plan::Cooling(Instant::now());
        assert_eq!(r.dial(&store), Some(MOVED));
        r.lost(wire::Asleep.into(), true, false);
        r.discovered(Some("host"), seen(false));
        r.discovered(Some("host"), seen(true));
        assert!(r.dial(&store).is_none());
        r.stop();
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
    fn new_address_shortens_only_the_next_retry_even_during_a_dial() {
        let store = paired();
        for during in [true, false] {
            let mut r = Recovery::new(&store, true);
            assert_eq!(r.dial(&store), Some(SAVED));
            if during {
                r.discovered(Some("host"), vec![sighting("host", MOVED, false)]);
            }
            r.lost(wire::Interrupted.into(), true, false);
            if !during {
                let old = r.deadline();
                r.discovered(Some("host"), vec![sighting("host", SAVED, false)]);
                assert_eq!(r.deadline(), old);
                r.discovered(Some("host"), vec![sighting("host", MOVED, false)]);
            }
            assert!(r.deadline().unwrap() <= Instant::now() + ROUTE_DELAY);
            assert_eq!(r.dial(&store), Some(MOVED));
            assert_eq!(r.attempts, 2);
            r.lost(wire::Interrupted.into(), true, false);
            assert!(r.deadline().unwrap() > Instant::now() + Duration::from_secs(2));
        }
    }

    #[test]
    fn changing_beacons_cannot_postpone_a_scheduled_probe() {
        let store = paired();
        let mut r = Recovery::new(&store, true);
        r.attempts = RETRIES;
        r.lost(wire::Interrupted.into(), true, false);
        r.discovered(Some("host"), vec![sighting("host", MOVED, false)]);
        let deadline = r.deadline().unwrap();
        r.discovered(Some("host"), vec![sighting("host", SAVED, false)]);
        assert_eq!(r.deadline(), Some(deadline));
        assert_eq!(r.attempts, RETRIES);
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
