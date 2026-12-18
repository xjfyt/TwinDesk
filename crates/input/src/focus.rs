use super::{FocusChange, Handoff, Worker};
use anyhow::Result;
use std::sync::atomic::{AtomicBool, Ordering};

static IN_USE: AtomicBool = AtomicBool::new(false);
// The emergency shortcut stops the whole desktop, not only the session
// currently driving it. A companion can return its lease immediately after
// a stop. Independent workers (including the login node) never share this.
static STOPPED: AtomicBool = AtomicBool::new(false);

pub(super) struct Lease;

impl Drop for Lease {
    fn drop(&mut self) {
        IN_USE.store(false, Ordering::Release);
    }
}

pub(super) enum Focus {
    Independent,
    Standby,
    Owner(Lease),
}

impl Focus {
    pub fn initial(requested: bool) -> Self {
        if requested
            && IN_USE
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            Self::Owner(Lease)
        } else {
            Self::Standby
        }
    }

    pub fn active(&self) -> bool {
        !matches!(self, Self::Standby)
    }

    pub fn set_stopped(&self, stopped: bool) {
        if matches!(self, Self::Owner(_)) {
            STOPPED.store(stopped, Ordering::Release);
        }
    }

    pub fn stopped(&self) -> bool {
        matches!(self, Self::Owner(_)) && STOPPED.load(Ordering::Acquire)
    }
}

impl Worker {
    pub(super) fn set_focus(
        &mut self,
        change: FocusChange,
        handoff: Option<Handoff>,
    ) -> Result<bool> {
        // The router's snapshot may predate a remote take, secure desktop,
        // emergency stop or lock. Never lend based solely on that snapshot.
        if change == FocusChange::Lend
            && (!self.focus.active()
                || self.route.is_some()
                || self.secure_desktop
                || self.emergency
                || self.controls.locked
                || self.incoming_drag.is_some()
                || self.controls.direct.exclusive())
        {
            return Ok(false);
        }
        let visit = change == FocusChange::Visit;
        let active = change == FocusChange::Acquire || visit;
        if change == FocusChange::Lend
            && let Some(h) = &handoff
            && (!h.valid() || !self.may_lend(h.hit))
        {
            return Ok(false);
        }
        if matches!(self.focus, Focus::Independent) || self.focus.active() == active {
            return Ok(self.focus.active() == active);
        }
        if !active {
            self.restart_at = None;
            if let Some(h) = handoff {
                h.park(self)?;
            }
            self.stop();
            self.focus = Focus::Standby;
            self.policy()?;
            return Ok(true);
        }
        self.focus = Focus::initial(true);
        if !self.focus.active() {
            return Ok(false);
        }
        self.emergency = self.focus.stopped();
        if self.emergency && visit {
            self.focus = Focus::Standby;
            return Ok(false);
        }
        if let Some(h) = handoff.filter(|_| !self.emergency) {
            if visit
                && (!h.valid()
                    || self.settings.side != h.hit.side
                    || !self.settings.enabled
                    || self.settings.driven
                    || !self.settings.drive
                    || !self.peer.driven
                    || !self.peer.mouse
                    || !self.peer.linked)
            {
                self.focus = Focus::Standby;
                return Ok(false);
            }
            match h.resume(self, visit) {
                Ok(false) if visit => {
                    self.focus = Focus::Standby;
                    return Ok(false);
                }
                Err(error) => {
                    self.stop();
                    self.focus = Focus::Standby;
                    return Err(error);
                }
                _ => {}
            }
        } else if visit {
            self.focus = Focus::Standby;
            return Ok(false);
        }
        if let Err(e) = self.apply(self.settings.clone()) {
            self.stop();
            self.focus = Focus::Standby;
            return Err(e);
        }
        Ok(true)
    }
}

#[cfg(test)]
pub(crate) static TEST_LEASE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn handoff_is_exclusive_until_release() {
    let _guard = TEST_LEASE.lock().unwrap();
    let first = Focus::initial(true);
    assert!(first.active());
    assert!(!Focus::initial(true).active());
    assert!(!Focus::initial(false).active());
    drop(first);
    assert!(Focus::initial(true).active());
}
