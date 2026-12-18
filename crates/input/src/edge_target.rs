//! One extra, locally armed edge. The desktop router owns authorization.
//! Only a plain, idle user-session helper may cross between paired workers.
use super::{Bluetooth, Event, Helper, Side, Worker};
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy)]
pub struct EdgeHit {
    pub token: u64,
    generation: u64,
    pub(super) side: Side,
    flags: u64,
    offset: f64,
    shortcut_allowed: bool,
    shortcut: bool,
    at: Instant,
}

impl EdgeHit {
    pub fn fresh(self) -> bool {
        !self.remaining().is_zero()
    }

    pub(super) fn remaining(self) -> Duration {
        Duration::from_millis(700).saturating_sub(self.at.elapsed())
    }
}

struct Parked {
    helper: Helper,
    topology: Value,
    // Only the visiting local helper may request an immediate return.
    switch_back: Option<Instant>,
}

/// One in-process slot. The former owner stops consuming events before the
/// new owner can acquire the input lease. No handle appears on the wire.
#[derive(Clone)]
pub struct Handoff {
    pub hit: EdgeHit,
    revoked: Arc<AtomicBool>,
    slot: Arc<Mutex<Option<Parked>>>,
}

impl std::fmt::Debug for Handoff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Handoff")
    }
}

impl Handoff {
    pub fn new(hit: EdgeHit) -> Self {
        Self {
            hit,
            revoked: Default::default(),
            slot: Default::default(),
        }
    }
    pub fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
    }
    pub(super) fn valid(&self) -> bool {
        !self.revoked.load(Ordering::Acquire) && self.hit.fresh()
    }
    pub(super) fn park(&self, worker: &mut Worker) -> Result<()> {
        if worker.reusable() {
            // Disable native crossings while neither worker is consuming
            // the helper's events. Keep the configured emergency shortcut.
            let visiting = std::mem::replace(&mut worker.visiting, true);
            let released = worker.bring_home();
            worker.visiting = visiting;
            released?;
            *self.slot.lock().unwrap() = worker.helper.take().map(|helper| Parked {
                helper,
                topology: worker.monitors.advertised.take(),
                switch_back: worker
                    .switch_back
                    .take()
                    .filter(|_| visiting && worker.switch_enabled),
            });
        }
        Ok(())
    }
    pub(super) fn resume(&self, worker: &mut Worker, visit: bool) -> Result<bool> {
        let Some(Parked {
            mut helper,
            topology,
            switch_back,
        }) = self.slot.lock().unwrap().take()
        else {
            return Ok(false);
        };
        // The new config acknowledgement fences pending native events.
        helper.ready = false;
        worker.helper = Some(helper);
        worker.next_display_check = Instant::now();
        worker.native(json!({"cmd":"portalCapabilities","id":"portals"}))?;
        worker.send(
            json!({"t":"kvm.layout","pcSide":worker.settings.side,"along":worker.settings.along}),
        )?;
        if visit {
            worker.monitors.clear_local();
            worker.visiting = true;
            worker.switch_enabled = self.hit.shortcut_allowed;
            worker.pending_edge = Some((self.clone(), topology));
        } else if let Some(at) = switch_back
            && self.hit.shortcut_allowed
            && worker.switch_enabled
            && worker.extra_edge == Some((self.hit.token, self.hit.side))
        {
            let mut back = self.clone();
            back.hit.at = at;
            back.hit.shortcut = true;
            back.hit.side = worker.settings.side;
            if back.valid() {
                worker.monitors.clear_local();
                worker.pending_edge = Some((back, topology));
            }
        }
        Ok(true)
    }
}

impl Worker {
    pub(super) fn reusable(&self) -> bool {
        self.ready()
            && self.ordinary_desktop()
            && self.path.is_some()
            && self.route.is_none()
            && self.incoming_drag.is_none()
            && !self.using_gamepad()
            && self.direct.is_none()
            && self.controls.bluetooth == Bluetooth::Off
    }

    pub(super) fn target_available(&self) -> bool {
        self.portal_capable
            && self.ordinary_desktop()
            && !self.visiting
            && !self.monitors.local.is_empty()
            && self.controls.edges.iter().all(Option::is_none)
            && self.controls.bluetooth == Bluetooth::Off
            && self.direct.is_none()
            && !self.using_gamepad()
    }

    pub(super) fn target_rules(&self) -> Vec<Value> {
        let Some((token, side)) = self.extra_edge else {
            return Vec::new();
        };
        if self.settings.side == side || self.controls.locked || !self.target_available() {
            return Vec::new();
        }
        let key = self.settings.crossing_modifier;
        let modifiers: Vec<_> = (!key.is_empty()).then_some(key).into_iter().collect();
        self.monitors
            .outer_spans(side, self.settings.corner_percent)
            .into_iter()
            .enumerate()
            .filter_map(|(i, span)| {
                let mut source = self.monitors.portal(span.index, side, 0)?;
                source["from"] = json!(span.from);
                source["to"] = json!(span.to);
                Some(
                    json!({"id":format!("peer-{token}-{}-{i}", self.controls.generation),
                    "source":source,"key":"","modifiers":modifiers}),
                )
            })
            .collect()
    }

    pub(super) fn may_lend(&self, hit: EdgeHit) -> bool {
        self.extra_edge == Some((hit.token, hit.side))
            && self.switch_enabled == hit.shortcut_allowed
            && (!hit.shortcut
                || (self.switch_enabled && self.settings.keyboard && self.peer.keyboard))
            && hit.generation == self.controls.generation
            && self.settings.side != hit.side
            && self.target_available()
            && self.can_drive()
            && self.reusable()
            && self.settings.enabled
            && self.peer.mouse
            && !self.excluded()
    }

    pub(super) fn hit_target(&self, m: &Value) -> Result<()> {
        // Both native helpers have already captured the mouse. Always
        // release it, including for a removed or reconfigured portal.
        self.native(json!({"cmd":"capture","on":false}))?;
        let Some((token, side)) = self.extra_edge else {
            return Ok(());
        };
        let Some(offset) = m["offset"].as_f64().filter(|v| (0.0..=1.0).contains(v)) else {
            return Ok(());
        };
        let generation = self.controls.generation;
        let Some(index) = m["id"]
            .as_str()
            .and_then(|id| id.strip_prefix(&format!("peer-{token}-{generation}-")))
            .and_then(|s| s.parse::<usize>().ok())
        else {
            return Ok(());
        };
        let Some(offset) = self
            .monitors
            .outer_spans(side, self.settings.corner_percent)
            .get(index)
            .and_then(|span| span.desktop_offset(offset))
        else {
            return Ok(());
        };
        let hit = EdgeHit {
            token,
            generation,
            side,
            offset,
            shortcut_allowed: self.switch_enabled,
            shortcut: false,
            flags: m["crossingFlags"]
                .as_u64()
                .filter(|n| *n <= 15)
                .unwrap_or(0),
            at: Instant::now(),
        };
        if m.get("drag").is_none() && self.may_lend(hit) {
            self.notify(Event::Cross(hit));
        }
        Ok(())
    }

    pub(super) fn shortcut_available(&self) -> bool {
        self.switch_enabled
            && self.ready()
            && self.ordinary_desktop()
            && self.path.is_some()
            && self.settings.keyboard
            && self.peer.keyboard
            && self.settings.drive
            && self.settings.enabled
            && self.peer.linked
            && self.peer.mouse
            && self.peer.driven
            && !self.controls.locked
            && !self.using_gamepad()
            && self.direct.is_none()
            && self.controls.bluetooth == Bluetooth::Off
            && self.incoming_drag.is_none()
            && self
                .helper
                .as_ref()
                .is_some_and(|h| h.configuring.is_none())
            && (self.visiting
                || (self.extra_edge.is_some_and(|e| e.1 != self.settings.side)
                    && self.target_available()))
            && !self.excluded()
    }

    // Invoked exclusively by the local helper's completed shortcut. Sending
    // Home first puts the old route's release ahead of the new local grant.
    pub(super) fn switch_remote(&mut self) -> Result<()> {
        if !self.shortcut_available() {
            return Ok(());
        }
        let at = Instant::now();
        if self.visiting {
            self.home(true, None)?;
            self.switch_back = Some(at);
        } else if let Some((token, side)) = self.extra_edge {
            self.home(true, None)?;
            self.notify(Event::Cross(EdgeHit {
                token,
                generation: self.controls.generation,
                side,
                flags: 0,
                offset: 0.5,
                shortcut_allowed: true,
                shortcut: true,
                at,
            }));
        }
        Ok(())
    }

    pub(super) fn enter_target(&mut self) -> Result<()> {
        let Some((transfer, expected)) = &self.pending_edge else {
            return Ok(());
        };
        if !transfer.valid()
            || self.settings.side != transfer.hit.side
            || (transfer.hit.shortcut
                && (!self.switch_enabled || !self.settings.keyboard || !self.peer.keyboard))
            || (!self.visiting && self.extra_edge.map(|e| e.0) != Some(transfer.hit.token))
            || (!self.monitors.advertised.is_null() && self.monitors.advertised != *expected)
        {
            transfer.revoke();
            self.pending_edge = None;
            return Ok(());
        }
        if self.monitors.local.is_empty()
            || !self.can_drive()
            || !self.peer.mouse
            || !self.settings.enabled
            || (self.visiting && self.settings.driven)
            || !self.reusable()
            || self.excluded()
        {
            return Ok(());
        }
        let hit = transfer.hit;
        self.pending_edge = None;
        if hit.shortcut {
            // Explicit switches follow normal manual Take placement (center).
            return self.start_drive(true, None, None);
        }
        self.native(json!({"cmd":"capture","on":true,"mouse":true,"keyboard":self.settings.keyboard && self.peer.keyboard}))?;
        self.start_drive(
            true,
            Some(&json!({"offset":hit.offset,"crossingFlags":hit.flags})),
            None,
        )
    }
}
