//! One attempt per locally opened tablet connection. Wait only for the
//! primary helper's initial readiness, never retry a rejected control grant.
use super::*;

pub(super) struct Restore {
    key: [[u8; 32]; 2],
    session: u64,
    sides: (Side, Side),
    until: Option<Instant>,
}

impl Restore {
    pub(super) fn new(main: &View) -> Option<Self> {
        Some(Self {
            key: main.settings.tablet_edge?,
            session: main.session,
            sides: (main.settings.side, main.settings.companion_side),
            until: None,
        })
    }

    pub(super) fn poll(
        slot: &mut Option<Self>,
        main: &View,
        peer: &View,
        now: Instant,
        saving: bool,
    ) -> bool {
        let Some(mut pending) = slot.take() else {
            return false;
        };
        if !peer.tablet
            || main.session != pending.session
            || main.settings.tablet_edge != Some(pending.key)
            || pending.sides != (main.settings.side, main.settings.companion_side)
            || main.edge_enabled
            || main.alternate_input
            || peer.alternate_input
            || main.via_service
            || !main.settings.multi_device
            || main.presentation_until.is_some()
            || peer.mode != Mode::Home
            || switch_blocker(main).is_some()
            || main.controls.bluetooth != Bluetooth::Off
            || main.controls.edges.iter().any(Option::is_some)
        {
            return false;
        }
        if peer.peer.is_none() || !peer.tablet_ready {
            // Once ready, a new denial or disconnect is final.
            if pending.until.is_none() {
                *slot = Some(pending);
            }
            return false;
        }
        if !saved_tablet_matches(main, peer) {
            return false;
        }
        if now >= *pending.until.get_or_insert(now + Duration::from_secs(10)) {
            return false;
        }
        if saving || edge_blocker(main).is_some() {
            *slot = Some(pending);
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, Duration, Instant, Restore, View};
    fn connected() -> (View, View) {
        let pair = |id: u8| twindesk_session::link::Paired {
            binding: [id; 32],
            id: id.to_string(),
            name: "peer".into(),
            address: None,
        };
        let mut main = View {
            peer: Some("main".into()),
            tablet_active: true,
            paired: Some(pair(1)),
            tablet_paired: Some(pair(2)),
            ..Default::default()
        };
        let key = main.tablet_edge_binding();
        Arc::make_mut(&mut main.settings).tablet_edge = key;
        let peer = View {
            peer: Some("tablet".into()),
            tablet: true,
            tablet_ready: true,
            paired: Some(pair(2)),
            ..Default::default()
        };
        (main, peer)
    }
    #[test]
    fn delayed_helper_can_restore_exactly_once() {
        let (mut main, peer) = connected();
        let now = Instant::now();
        let mut slot = Restore::new(&main);
        assert!(!Restore::poll(&mut slot, &main, &peer, now, false));
        main.controls.can_take = true;
        main.controls.extra_available = true;
        assert!(!Restore::poll(&mut slot, &main, &peer, now, true));
        assert!(Restore::poll(
            &mut slot,
            &main,
            &peer,
            now + Duration::from_secs(1),
            false
        ));
        assert!(!Restore::poll(
            &mut slot,
            &main,
            &peer,
            now + Duration::from_secs(2),
            false
        ));
    }
    #[test]
    fn expired_or_revoked_choice_never_rearms_on_a_status_event() {
        let (main, peer) = connected();
        let now = Instant::now();
        for change in [
            (|v: &mut View| v.edge_enabled = true) as fn(&mut View),
            |v| v.session += 1,
            |v| v.controls.emergency = true,
            |v| Arc::make_mut(&mut v.settings).tablet_edge = None,
            |v| v.tablet_paired.as_mut().unwrap().binding = [8; 32],
        ] {
            let mut slot = Restore::new(&main);
            assert!(!Restore::poll(&mut slot, &main, &peer, now, false));
            let mut other = main.clone();
            change(&mut other);
            assert!(!Restore::poll(&mut slot, &other, &peer, now, false));
            assert!(slot.is_none());
        }
        let mut slot = Restore::new(&main);
        assert!(!Restore::poll(&mut slot, &main, &peer, now, false));
        assert!(!Restore::poll(
            &mut slot,
            &main,
            &peer,
            now + Duration::from_secs(10),
            false
        ));
        assert!(slot.is_none());
    }
}
