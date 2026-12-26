//! Session-only controls. A connection change discards monitor selections and
//! the local lock. The UI never supplies a native display identifier.
use super::{Event, Side, Worker};
use anyhow::Result;
use serde_json::{Value, json};
use twindesk_core::crossing::Display;

/// A declaration from this session, never an authorization to take control.
/// Older peers can omit the policy. Their compatibility defaults are not reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReportedInput {
    #[default]
    Unknown,
    Unavailable,
    Mouse,
    Keyboard,
    Both,
}

impl ReportedInput {
    pub(super) fn policy(m: &Value) -> Self {
        match (
            m["driven"].as_bool(),
            m["mouse"].as_bool(),
            m["keyboard"].as_bool(),
        ) {
            (Some(false), _, _) | (Some(true), Some(false), Some(false)) => Self::Unavailable,
            (Some(true), Some(true), Some(true)) => Self::Both,
            (Some(true), Some(true), Some(false)) => Self::Mouse,
            (Some(true), Some(false), Some(true)) => Self::Keyboard,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Controls {
    pub reported_input: ReportedInput,
    /// Confirmed by the current helper's configuration reply. This is
    /// independent of service installation and network connectivity.
    pub helper_ready: bool,
    pub service_ready: bool,
    /// A fixed local diagnostic only. Never include service output or peer data.
    pub service_failure: Option<&'static str>,
    pub emergency: bool,
    pub direct: super::DirectPad,
    pub pad_token: u128,
    pub pad_peer: bool,
    pub pad_feedback: bool,
    pub feedback_requested: bool,
    pub feedback_enabled: bool,
    pub bluetooth: super::Bluetooth,
    pub bluetooth_available: bool,
    pub locked: bool,
    pub can_take: bool,
    pub displays_available: bool,
    pub extra_available: bool,
    pub generation: u64,
    pub local: Vec<Display>,
    pub remote: Vec<Display>,
    /// One optional outbound edge and destination per local monitor.
    pub edges: Vec<Option<(Side, usize)>>,
    pub(super) local_epoch: u64,
    pub(super) remote_epoch: u64,
}

#[derive(Clone, Copy, Debug)]
pub enum InputAction {
    SendPad,
    SendPadWithFeedback,
    PadFeedback {
        token: u128,
        enabled: bool,
    },
    ApprovePad {
        token: u128,
        ds4: bool,
    },
    StopPad(u128),
    Bluetooth(bool),
    #[cfg(windows)]
    Gamepad,
    Lock(bool),
    Take,
    Jump {
        generation: u64,
        target: usize,
    },
    Map {
        generation: u64,
        source: usize,
        edge: Option<(Side, usize)>,
    },
}

impl Worker {
    pub(super) fn using_gamepad(&self) -> bool {
        #[cfg(windows)]
        {
            self.gamepad.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
    pub(super) fn publish_controls(&self) {
        if self.path.is_some() {
            let mut view = self.controls.clone();
            if !self.peer.linked {
                view.reported_input = ReportedInput::Unavailable;
            }
            view.emergency = self.emergency;
            view.helper_ready = !self.emergency && self.helper.as_ref().is_some_and(|h| h.ready);
            #[cfg(windows)]
            {
                view.service_ready =
                    view.helper_ready && self.helper.as_ref().is_some_and(|h| h.via_service);
            }
            view.bluetooth_available =
                self.can_bluetooth() && self.peer.ble_available && self.peer.linked;
            view.pad_peer = self.peer.direct_pad && self.ordinary_desktop();
            view.pad_feedback = cfg!(windows) && self.peer.pad_feedback;
            view.can_take = self.ready()
                && !self.visiting
                && !view.direct.exclusive()
                && !view.locked
                && self.settings.drive
                && self.settings.enabled
                && self.peer.mouse
                && self.peer.driven
                && self.peer.linked;
            view.extra_available = self.target_available();
            view.displays_available = self.portal_capable
                && self.peer.portals
                && self.controls.remote_epoch > 0
                && !view.local.is_empty()
                && !view.remote.is_empty();
            self.notify(Event::Controls(view));
        }
    }

    pub(super) fn reset_layout(&mut self) -> Result<()> {
        // The same index may now name a different physical display.
        if self
            .route
            .as_ref()
            .is_some_and(|r| self.visiting || r.portal.is_some())
        {
            self.home(true, None)?;
        }
        self.controls.generation += 1;
        self.controls.local.clone_from(&self.monitors.local);
        self.controls.remote.clone_from(&self.monitors.remote);
        self.controls.edges = vec![None; self.monitors.local.len()];
        self.publish_controls();
        Ok(())
    }

    pub(super) fn custom_layout(&self) -> bool {
        self.portal_capable && self.peer.portals && self.controls.edges.iter().any(Option::is_some)
    }

    pub(super) fn portal_rules(&self) -> Vec<Value> {
        if !self.portal_capable || !self.peer.portals || self.controls.locked {
            return Vec::new();
        }
        let mods = match self.settings.crossing_modifier {
            "" => vec![],
            key => vec![key],
        };
        self.controls
            .edges
            .iter()
            .enumerate()
            .filter_map(|(index, edge)| {
                let (side, _) = (*edge)?;
                let source = self
                    .monitors
                    .portal(index, side, self.settings.corner_percent)?;
                let id = format!("{}:{index}", self.controls.generation);
                Some(json!({"id":id, "source":source, "key":"", "modifiers":mods}))
            })
            .collect()
    }

    pub(super) fn local_action(&mut self, action: InputAction) -> Result<()> {
        if self.path.is_none()
            || ((self.visiting || self.pending_edge.is_some())
                && !matches!(action, InputAction::Lock(_)))
        {
            return Ok(());
        }
        match action {
            InputAction::SendPad => self.request_direct(false),
            InputAction::SendPadWithFeedback => self.request_direct(true),
            InputAction::PadFeedback { token, enabled } => {
                if self.controls.direct == super::DirectPad::Incoming
                    && self.controls.pad_token == token
                    && self.controls.feedback_requested
                    && self.pad_authorized()
                {
                    self.controls.feedback_enabled = enabled;
                    self.publish_controls();
                }
                Ok(())
            }
            InputAction::ApprovePad { token, ds4 } => self.approve_direct(token, ds4),
            InputAction::StopPad(token) if token == self.controls.pad_token => {
                self.close_direct(true)
            }
            InputAction::StopPad(_) => Ok(()),
            InputAction::Bluetooth(on) => self.bluetooth(on),
            #[cfg(windows)]
            InputAction::Gamepad => {
                if !self.can_drive()
                    || !self.settings.enabled
                    || !self.peer.mouse
                    || !self.ordinary_desktop()
                {
                    return Ok(());
                }
                let Some(pad) = crate::gamepad::Pad::connect() else {
                    self.status("未找到空闲的 XInput 手柄，请连接手柄并松开按键后重试");
                    return Ok(());
                };
                self.gamepad = Some(pad);
                self.configure()?;
                self.start_drive(true, None, None)
            }
            InputAction::Lock(locked) => {
                if self.controls.locked == locked {
                    return Ok(());
                }
                self.controls.locked = locked;
                if locked {
                    self.close_direct(true)?;
                }
                if self.route.is_some() {
                    self.home(true, None)?;
                    self.configure()?;
                } else {
                    self.bring_home()?;
                }
                self.policy()
            }
            InputAction::Map {
                generation,
                source,
                edge,
            } => {
                if self.route.is_some()
                    || !self.portal_capable
                    || !self.peer.portals
                    || self.controls.generation != generation
                    || source >= self.controls.edges.len()
                    || edge.is_some_and(|(_, target)| target >= self.controls.remote.len())
                {
                    return Ok(());
                }
                self.controls.edges[source] = edge;
                self.controls.generation += 1;
                self.publish_controls();
                self.configure()
            }
            InputAction::Take | InputAction::Jump { .. } => {
                if !self.can_drive() || !self.settings.enabled || !self.peer.mouse {
                    self.status("暂时无法接管，请检查双方的鼠标共享、控制权限及本机锁定状态");
                    return Ok(());
                }
                let target = match action {
                    InputAction::Jump { generation, target }
                        if self.controls.generation == generation
                            && self.portal_capable
                            && self.peer.portals
                            && self.controls.remote_epoch > 0
                            && target < self.controls.remote.len() =>
                    {
                        Some((self.settings.side, target))
                    }
                    InputAction::Take => None,
                    _ => return Ok(()),
                };
                self.start_drive(true, None, target)
            }
        }
    }
}
