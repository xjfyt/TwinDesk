//! One extra, locally armed edge. The desktop router owns authorization.
//! Only a plain, idle user-session helper may cross between paired workers.
use super::{Bluetooth, Event, Helper, Worker};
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
    offset: f64,
    at: Instant,
}

impl EdgeHit {
    pub fn fresh(self) -> bool {
        self.at.elapsed() < Duration::from_millis(700)
    }
}

/// One in-process slot. The former owner stops consuming events before the
/// new owner can acquire the input lease. No handle appears on the wire.
#[derive(Clone)]
pub struct Handoff {
    pub hit: EdgeHit,
    revoked: Arc<AtomicBool>,
    slot: Arc<Mutex<Option<Helper>>>,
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
            worker.bring_home()?;
            *self.slot.lock().unwrap() = worker.helper.take();
        }
        Ok(())
    }
    pub(super) fn resume(&self, worker: &mut Worker, visit: bool) -> Result<bool> {
        let Some(mut helper) = self.slot.lock().unwrap().take() else {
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
            worker.pending_edge = Some(self.clone());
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

    pub(super) fn target_rule(&self) -> Option<Value> {
        let (token, side) = self.extra_edge?;
        if self.settings.side == side
            || self.monitors.local.len() != 1
            || self.custom_layout()
            || self.controls.locked
            || !self.portal_capable
            || !self.ordinary_desktop()
            || self.controls.bluetooth != Bluetooth::Off
            || self.direct.is_some()
            || self.using_gamepad()
        {
            return None;
        }
        let source = self
            .monitors
            .portal(0, side, self.settings.corner_percent)?;
        let key = self.settings.crossing_modifier;
        let modifiers: Vec<_> = (!key.is_empty()).then_some(key).into_iter().collect();
        Some(
            json!({"id":format!("peer-{token}-{}",self.controls.generation),"source":source,"key":"","modifiers":modifiers}),
        )
    }

    pub(super) fn hit_target(&self, m: &Value) -> Result<()> {
        // Both native helpers have already captured the mouse. Always
        // release it, including for a removed or reconfigured portal.
        self.native(json!({"cmd":"capture","on":false}))?;
        let Some((token, _)) = self.extra_edge else {
            return Ok(());
        };
        let Some(offset) = m["offset"].as_f64().filter(|v| (0.0..=1.0).contains(v)) else {
            return Ok(());
        };
        if self.can_drive()
            && self.reusable()
            && !self.excluded()
            && m.get("drag").is_none()
            && self.settings.enabled
            && self.peer.mouse
            && self.target_rule().is_some_and(|rule| rule["id"] == m["id"])
        {
            self.notify(Event::Cross(EdgeHit {
                token,
                offset,
                at: Instant::now(),
            }));
        }
        Ok(())
    }

    pub(super) fn enter_target(&mut self) -> Result<()> {
        let Some(transfer) = &self.pending_edge else {
            return Ok(());
        };
        if !transfer.valid() {
            self.pending_edge = None;
            return Ok(());
        }
        if !self.can_drive()
            || !self.peer.mouse
            || !self.settings.enabled
            || self.settings.driven
            || !self.reusable()
            || self.excluded()
        {
            return Ok(());
        }
        let hit = transfer.hit;
        self.pending_edge = None;
        self.native(json!({"cmd":"capture","on":true,"mouse":true,"keyboard":self.settings.keyboard && self.peer.keyboard}))?;
        self.start_drive(true, Some(&json!({"offset":hit.offset})), None)
    }
}
