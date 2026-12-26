//! Route ownership and the ordered relative-input stream. A native edge has
//! already captured locally. Buffer until the peer accepts, then send in order.
use super::{
    Command, Event, Mode, Peer, Side, Worker,
    drag::local_paths,
    geometry::Layout,
    gesture::{self, Gestures},
    keyboard::{self, Keys},
    motion::{self, Motion, Pressure},
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    time::{Duration, Instant},
};

const ACCEPT: Duration = Duration::from_secs(1);
const SILENCE: Duration = Duration::from_secs(2);
const BEAT: Duration = Duration::from_millis(400);
const REFRESH_LAYOUT: Duration = Duration::from_millis(400);
const WHEEL_BURST: Duration = Duration::from_millis(8);
const THROUGH_BAND: std::ops::RangeInclusive<f64> = 1.0 / 3.0..=2.0 / 3.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Trigger {
    F12,
    Middle,
}

impl Trigger {
    fn from_event(event: &Value) -> Option<Self> {
        match event["t"].as_str()? {
            "k.kd" | "k.ku" if event["code"] == "F12" => Some(Self::F12),
            "k.md" | "k.mu" if event["b"] == 2 => Some(Self::Middle),
            _ => None,
        }
    }
}

#[derive(Default)]
struct SwitchChord {
    buttons: u8,
    keys: BTreeSet<String>,
    consumed: Option<Trigger>,
    through: Option<motion::FastPush>,
    requested: bool,
    disabled: bool,
}

impl SwitchChord {
    fn disable(&mut self) {
        self.requested = false;
        self.disabled = true;
        self.through = None;
    }

    fn idle(&self) -> bool {
        !self.disabled
            && !self.requested
            && self.consumed.is_none()
            && self.buttons == 0
            && self.keys.is_empty()
    }

    // Only checked events from the local helper can request a switch.
    // After revocation, still eat the matching repeat/up of a consumed down.
    fn update(&mut self, event: &Value, allowed: bool) -> bool {
        if let Some(push) = &mut self.through
            && (event["t"] != "k.mod" || event["flags"] != 0)
        {
            push.reset();
        }
        let trigger = Trigger::from_event(event);
        let down = matches!(event["t"].as_str(), Some("k.kd" | "k.md"));
        if trigger.is_some() && trigger == self.consumed {
            if !down {
                self.consumed = None;
            }
            return true;
        }
        if self.disabled {
            return false;
        }
        if down {
            self.requested = false;
            if trigger.is_some() && self.idle() && allowed {
                self.consumed = trigger;
                self.requested = true;
                return true;
            }
        }
        match event["t"].as_str() {
            Some("k.md") => self.buttons |= 1 << event["b"].as_u64().unwrap(),
            Some("k.mu") => self.buttons &= !(1 << event["b"].as_u64().unwrap()),
            Some("k.kd" | "k.ku") => {
                let code = event["code"].as_str().unwrap();
                if !down {
                    self.keys.remove(code);
                } else if !keyboard::MODS.contains(&code) && !self.keys.contains(code) {
                    if self.keys.len() >= 128 {
                        self.disable();
                    } else {
                        self.keys.insert(code.to_owned());
                    }
                }
            }
            Some("k.wh" | "k.ge") => self.requested = false,
            _ => {}
        }
        false
    }
}

// Two paired workers may reuse one helper with overlapping route numbers.
// Never bind a delayed reply to a peer-supplied route ID. Linux echoes only
// numeric IDs, so reserve a range away from config and ping IDs.
fn next_keyboard_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1 << 40);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(super) struct Route {
    pub mode: Mode,
    id: u64,
    layout: Layout,
    pub(super) portal: Option<usize>,
    placement: Option<String>,
    pub(super) bluetooth: bool,
    mouse: bool,
    keyboard: bool,
    keys: Keys,
    layout_watch: keyboard::LayoutWatch,
    lock_feedback: keyboard::LockFeedback,
    keyboard_id: u64,
    refresh_at: Option<Instant>,
    layout_generation: u64,
    gestures: Option<Gestures>,
    locks_until: Option<Instant>,
    swap: bool,
    modifiers: bool,
    heartbeat: bool,
    pending: bool,
    last_rx: Instant,
    next_beat: Instant,
    motion: Motion,
    pending_wheel: Option<(Instant, Value)>,
    holding_drag: bool,
    queued: Vec<Value>,
    // Only an edge reported by our own helper can supply these paths.
    held_drag: Option<(String, Vec<PathBuf>)>,
    left_down: bool,
    switch: Option<SwitchChord>,
    drag_escape: bool,
    wheel: [f64; 2],
    wheel_lines: bool,
}

impl Route {
    fn fast_return(&self) -> bool {
        !self.pending
            && self.modifiers
            && self.mouse
            && self.keyboard
            && !self.bluetooth
            && self.portal.is_none()
            && !self.holding_drag
            && self.held_drag.is_none()
            && !self.left_down
            && self.keys.modifiers_up()
            && self
                .switch
                .as_ref()
                .filter(|chord| chord.idle())
                .and_then(|chord| chord.through.as_ref())
                .is_some_and(|push| push.qualifies(Instant::now()))
    }

    pub(super) fn sending_drag(&self) -> bool {
        self.held_drag.is_some()
    }

    fn new(mode: Mode, id: u64, layout: Layout, keyboard: bool) -> Self {
        let now = Instant::now();
        let keyboard_id = next_keyboard_id();
        Self {
            mode,
            id,
            layout,
            portal: None,
            placement: None,
            bluetooth: false,
            mouse: true,
            keyboard,
            keys: Keys::default(),
            layout_watch: keyboard::LayoutWatch::default(),
            lock_feedback: keyboard::LockFeedback::default(),
            keyboard_id,
            refresh_at: None,
            layout_generation: keyboard_id,
            gestures: None,
            swap: false,
            locks_until: keyboard.then_some(now + Duration::from_secs(3)),
            modifiers: false,
            heartbeat: false,
            pending: mode == Mode::Driving,
            last_rx: now,
            next_beat: now,
            motion: Motion::default(),
            pending_wheel: None,
            holding_drag: false,
            queued: Vec::new(),
            held_drag: None,
            left_down: false,
            switch: None,
            drag_escape: false,
            wheel: [0.; 2],
            wheel_lines: false,
        }
    }

    pub fn wait(&self) -> Duration {
        let now = Instant::now();
        let mut deadline = self.next_beat.min(self.last_rx + self.timeout());
        if let Some((due, _)) = &self.pending_wheel {
            deadline = deadline.min(*due);
        }
        if !self.pending
            && !self.holding_drag
            && let Some(flush) = self.motion.deadline()
        {
            deadline = deadline.min(flush);
        }
        if let Some(refresh) = self.refresh_at {
            deadline = deadline.min(refresh);
        }
        if let Some(end) = self.gestures.as_ref().and_then(Gestures::deadline) {
            deadline = deadline.min(end);
        }
        deadline.saturating_duration_since(now)
    }

    fn timeout(&self) -> Duration {
        if self.pending { ACCEPT } else { SILENCE }
    }

    #[cfg(target_os = "linux")]
    fn layout_request(&self) -> u64 {
        self.layout_generation
    }

    #[cfg(not(target_os = "linux"))]
    fn layout_request(&self) -> String {
        format!("layout:{}", self.layout_generation)
    }

    fn enqueue(&mut self, event: Value) -> Result<()> {
        // Only used while waiting for accept or for the native drag to arm.
        self.queue_motion()?;
        if let Some(last) = self.queued.last_mut()
            && merge_scroll(last, &event)
        {
            return Ok(());
        }
        ensure!(self.queued.len() < 128, "等待对端确认时键鼠输入过多");
        self.queued.push(event);
        Ok(())
    }

    fn queue_motion(&mut self) -> Result<()> {
        if let Some([dx, dy]) = self.motion.take() {
            ensure!(self.queued.len() < 128, "等待对端确认时键鼠输入过多");
            self.queued.push(json!({"t":"k.mm", "dx":dx, "dy":dy}));
        }
        Ok(())
    }

    pub(super) fn discard_drag_input(&mut self) {
        self.queued.clear();
        self.holding_drag = false;
        self.motion = Motion::default();
    }
}

impl Worker {
    fn route_features(&self, route: &mut Route) {
        route.keys.modifier_map = self.settings.modifier_map;
        if route.keyboard && self.ordinary_desktop() {
            route.keys.input_source = self.settings.input_source;
            route.lock_feedback.enabled = !cfg!(target_os = "linux") && !route.bluetooth;
            // A semantic gesture can become a key combination at the peer.
            if route.mouse && self.settings.gestures {
                route.gestures = Some(Gestures::default());
            }
        }
    }

    fn refresh_keyboard(&self) -> Result<()> {
        if let Some(route) = &self.route
            && route.keyboard
        {
            if route.mode == Mode::Driving && !cfg!(target_os = "linux") {
                self.native(json!({"cmd":"caps", "id":format!("caps:{}", route.keyboard_id)}))?;
            }
            self.native(json!({"cmd":"keyLayout", "id":route.layout_request()}))?;
        }
        Ok(())
    }

    pub(super) fn keyboard_reply(&mut self, message: &Value) -> Result<()> {
        let Some(route) = self
            .route
            .as_mut()
            .filter(|r| r.keyboard && message["ok"] == true)
        else {
            return Ok(());
        };
        if message["id"] == route.layout_request() {
            route.keys.set_layout(message);
        } else if route.mode == Mode::Driven
            && route.lock_feedback.enabled
            && message["id"] == route.lock_feedback.request_id(route.keyboard_id)
            && let Some(snapshot) = route.lock_feedback.snapshot(message, route.id)
        {
            self.send(snapshot)?;
        } else if route.mode == Mode::Driving
            && message["id"] == format!("caps:{}", route.keyboard_id)
            && route
                .locks_until
                .take()
                .is_some_and(|until| Instant::now() < until)
            && let Some(on) = message["on"].as_bool()
        {
            let mut locks = json!({"t":"kvm.caps", "on":on});
            if cfg!(target_os = "macos") {
                locks["num"] = json!(true);
            } else if let Some(num) = message["num"].as_bool() {
                locks["num"] = json!(num);
            }
            self.drive_event(locks)?;
        }
        Ok(())
    }

    fn locks(&mut self, m: &Value) -> Result<()> {
        if cfg!(target_os = "linux") {
            return Ok(());
        }
        let Some(r) = self
            .route
            .as_mut()
            .filter(|r| r.mode == Mode::Driven && r.keyboard)
        else {
            return Ok(());
        };
        if r.locks_until
            .take()
            .is_some_and(|until| Instant::now() < until)
        {
            let mut command = json!({"cmd":"caps"});
            if let Some(on) = m["on"].as_bool() {
                command["set"] = json!(on);
            }
            if let Some(num) = m["num"].as_bool() {
                command["num"] = json!(num);
            }
            self.native(command)?;
        }
        Ok(())
    }

    pub(super) fn mode(&self) -> Mode {
        self.route.as_ref().map_or(Mode::Home, |r| r.mode)
    }

    pub(super) fn expire_route(&mut self) -> Result<()> {
        if let Some(route) = &self.route
            && route.last_rx.elapsed() >= route.timeout()
        {
            let message = if route.pending {
                "对端未确认，已收回键鼠"
            } else {
                "对端响应超时，键鼠已回到本机"
            };
            if route.bluetooth {
                self.end_bluetooth(true)?;
            } else {
                self.home(true, None)?;
            }
            self.status(message);
        }
        Ok(())
    }

    pub(super) fn tick_route(&mut self, commands: &flume::Receiver<Command>) -> Result<()> {
        self.expire_route()?;
        #[cfg(windows)]
        if let Some(pad) = &mut self.gamepad {
            match pad.poll() {
                Some(events) => {
                    for event in events {
                        self.drive_event(event)?;
                    }
                }
                None => {
                    self.home(true, None)?;
                    self.status("手柄控制已结束");
                }
            }
        }
        let Some(route) = self.route.as_mut() else {
            return Ok(());
        };
        let now = Instant::now();
        if now >= route.next_beat {
            route.next_beat = now + BEAT;
            let driven = route.mode == Mode::Driven;
            let id = route.id;
            let beat = route.heartbeat;
            if let Some(helper) = &mut self.helper {
                helper.keepalive(driven)?;
            }
            if beat {
                self.routed_event(json!({"t":"kvm.keepalive", "route":id}))?;
            }
        }
        let Some(route) = self.route.as_mut() else {
            return Ok(());
        };
        if route
            .pending_wheel
            .as_ref()
            .is_some_and(|(due, _)| *due <= now)
        {
            self.flush_wheel()?;
        }
        let Some(route) = self.route.as_mut() else {
            return Ok(());
        };
        if !route.pending && !route.holding_drag && route.motion.deadline().is_some() {
            let driving = route.mode == Mode::Driving;
            let busy = || {
                if driving {
                    self.helper.as_ref().is_some_and(|h| !h.messages.is_empty())
                } else {
                    !commands.is_empty()
                }
            };
            // The receiver's helper pipe can stall even on a fast network.
            let pressure = || {
                if !driving {
                    self.helper
                        .as_ref()
                        .map_or(Pressure::Ready, |h| h.motion_pressure())
                } else if !route.bluetooth {
                    Pressure::on(&self.outgoing)
                } else {
                    Pressure::Ready
                }
            };
            if route.motion.due(now, busy, pressure) {
                self.flush_motion()?;
            }
        }
        if let Some(route) = &mut self.route
            && route.refresh_at.is_some_and(|t| now >= t)
        {
            route.refresh_at = None;
            route.layout_generation = next_keyboard_id();
            let id = route.layout_request();
            self.native(json!({"cmd":"keyLayout", "id":id}))?;
        }
        if let Some(gestures) = self.route.as_mut().and_then(|r| r.gestures.as_mut())
            && let Some(command) = gestures.expire(now)
        {
            self.native(command)?;
        }
        Ok(())
    }

    fn flush_wheel(&mut self) -> Result<()> {
        if let Some((_, event)) = self.route.as_mut().and_then(|r| r.pending_wheel.take()) {
            self.routed_event(event)?;
        }
        Ok(())
    }

    fn flush_motion(&mut self) -> Result<()> {
        self.flush_wheel()?;
        let Some(route) = &mut self.route else {
            return Ok(());
        };
        if !route.pending
            && !route.holding_drag
            && let Some([dx, dy]) = route.motion.take()
        {
            if route.mode == Mode::Driven {
                return self.inject_move(dx, dy);
            }
            let id = route.id;
            self.routed_event(json!({"t":"k.mm", "route":id, "dx":dx, "dy":dy}))?;
        }
        Ok(())
    }

    fn capture_move(&mut self, delta: [f64; 2]) -> Result<()> {
        let Some(route) = self.route.as_mut().filter(|r| r.mouse) else {
            return Ok(());
        };
        // A busy capture stream can contain both legs of a drag before the
        // next timer. Forward the corner while there is room, keeping any
        // earlier wheel event ahead of it. A pending route may not send yet.
        let turn = !route.pending
            && !route.bluetooth
            && route.motion.turns(delta)
            && Pressure::on(&self.outgoing) == Pressure::Ready;
        let previous = if turn { route.motion.take() } else { None };
        let now = Instant::now();
        route.motion.add(delta, now);
        if !route.pending
            && let Some(chord) = &mut route.switch
            && chord.through.is_some()
            && chord.idle()
            && route.keys.modifiers_up()
            && let Some(push) = &mut chord.through
        {
            push.observe(route.layout.side, delta, now);
        }
        if route.bluetooth {
            route.motion.batch_for_bluetooth();
        }
        if let Some([dx, dy]) = previous {
            let id = route.id;
            self.flush_wheel()?;
            self.routed_event(json!({"t":"k.mm", "route":id, "dx":dx, "dy":dy}))?;
        }
        Ok(())
    }

    fn drive_event(&mut self, mut event: Value) -> Result<()> {
        let Some(route) = &mut self.route else {
            return Ok(());
        };
        if route.pending {
            return route.enqueue(event);
        }
        event["route"] = json!(route.id);
        // Only coalesce a consecutive run, never scroll across a pointer
        // move, a modifier change, or an event that changes the target.
        if route.motion.deadline().is_none()
            && let Some((_, last)) = &mut route.pending_wheel
            && merge_scroll(last, &event)
        {
            return Ok(());
        }
        let batch = event["t"] == "k.wh"
            && !route.bluetooth
            && !route.left_down
            && Pressure::on(&self.outgoing) != Pressure::Ready;
        self.flush_motion()?;
        if batch && let Some(route) = &mut self.route {
            route.pending_wheel = Some((Instant::now() + WHEEL_BURST, event));
            return Ok(());
        }
        self.routed_event(event)
    }

    // Android's pointer position and edge are computed by the local adapter.
    // It uses session ping/pong, not the desktop's per-route heartbeat. Do
    // not relax the heartbeat requirement on network kvm.home frames.
    pub(super) fn tablet_return(&mut self, id: u64, point: f64) -> Result<()> {
        let Some(route) = self.route.as_ref().filter(|r| {
            self.focus.active() && r.mode == Mode::Driving && r.id == id && !r.heartbeat
        }) else {
            return Ok(());
        };
        if self.visiting
            && THROUGH_BAND.contains(&point)
            && self.incoming_drag.is_none()
            && route.fast_return()
        {
            return self.switch_remote(Some(point));
        }
        self.home(false, (0.0..=1.0).contains(&point).then_some(point))
    }

    pub(super) fn wire(&mut self, message: Value) -> Result<()> {
        self.wire_from(message, false)
    }

    pub(super) fn wire_from(&mut self, message: Value, bluetooth: bool) -> Result<()> {
        let m = &message;
        let Some(kind) = m["t"].as_str() else {
            return Ok(());
        };
        if !self.focus.active()
            && !matches!(
                kind,
                "kvm.policy"
                    | "kvm.link"
                    | "kvm.layout"
                    | "kvm.displays"
                    | "kvm.take"
                    | "kvm.release"
            )
        {
            return Ok(());
        }
        let id = m["route"]
            .as_u64()
            .filter(|n| (1..=9_007_199_254_740_991).contains(n));
        let current = self.route.as_ref().is_some_and(|r| Some(r.id) == id);
        if (kind.starts_with("k.") || matches!(kind, "kvm.caps" | "kvm.keepalive"))
            && self
                .route
                .as_ref()
                .is_none_or(|r| r.bluetooth != bluetooth || r.pending)
        {
            return Ok(());
        }
        let legacy = m.get("route").is_none() && self.route.as_ref().is_some_and(|r| !r.heartbeat);
        match kind {
            "kvm.ble" => self.ble_offer(m)?,
            "kvm.pad" => self.pad_wire(m)?,
            "kvm.layout" => {
                if let Some(layout) = Layout::from_wire(&m["pcSide"], &m["along"]) {
                    self.monitors.incoming = Some(layout.reverse());
                    if let Some(route) = &mut self.route
                        && route.mode == Mode::Driven
                        && route.portal.is_none()
                    {
                        route.layout = layout.reverse();
                        self.arm_return()?;
                    }
                }
            }
            "kvm.displays" => {
                let epoch = m["displayEpoch"].as_u64().unwrap_or(0);
                if let Some(changed) = self.monitors.update_remote(&m["displays"])
                    && (changed || self.controls.remote_epoch != epoch)
                {
                    self.controls.remote_epoch = epoch;
                    self.reset_layout()?;
                    self.configure()?;
                    self.arm_return()?;
                }
            }
            "kvm.policy" | "kvm.link" => self.peer_policy(m)?,
            "kvm.caps" if current && self.mode() == Mode::Driving => {
                if let Some(r) = &mut self.route {
                    r.lock_feedback.confirm(m);
                }
            }
            "kvm.caps"
                if (current || legacy)
                    && self.mode() == Mode::Driven
                    && m.get("lockRevision").is_none() =>
            {
                self.flush_motion()?;
                self.locks(m)?;
            }
            "kvm.take" => {
                if let Some(id) = id {
                    self.take(id, m)?;
                }
            }
            "kvm.accept" if current && self.mode() == Mode::Driving => {
                self.accept(m)?;
            }
            "kvm.refuse" if current && self.mode() == Mode::Driving => {
                self.home(false, None)?;
                self.status(if m["why"] == "busy" {
                    "对端正在使用键鼠"
                } else {
                    "对端拒绝了键鼠控制"
                });
            }
            "kvm.home" if current && self.mode() == Mode::Driving => {
                if self.route.as_ref().is_some_and(|r| !r.mouse) {
                    return self.home(false, None);
                }
                // A remote return supplies only the landing coordinate. It
                // cannot select a target or substitute for a local gesture.
                if let Some(point) = offset(m).filter(|p| THROUGH_BAND.contains(p))
                    && m.get("drag").is_none()
                    && self.incoming_drag.is_none()
                    && self
                        .route
                        .as_ref()
                        .is_some_and(|r| r.heartbeat && r.fast_return())
                {
                    return self.switch_remote(Some(point));
                }
                let returning = offset(m).is_some()
                    && self
                        .route
                        .as_ref()
                        .is_some_and(|r| !r.pending && r.left_down);
                let back = self
                    .route
                    .as_mut()
                    .filter(|r| !r.pending)
                    .and_then(|r| r.held_drag.take())
                    .filter(|(id, _)| self.drag_files && m["drag"]["back"] == *id);
                self.home(false, offset(m))?;
                if let Some((tag, paths)) = back {
                    // XDND still owns the original local drag until button-up.
                    if cfg!(target_os = "linux") {
                        return Ok(());
                    }
                    self.native(json!({"cmd":"dragLocal", "drag":tag, "paths":paths}))?;
                } else if returning {
                    self.expect_drag(m)?;
                }
            }
            "kvm.release" => {
                if let Some(id) = id {
                    self.peer_route = self.peer_route.max(id);
                    if self
                        .route
                        .as_ref()
                        .is_some_and(|r| r.mode == Mode::Driven && id >= r.id)
                    {
                        self.home(false, None)?;
                    }
                }
            }
            "kvm.keepalive" if current => {
                if let Some(r) = &mut self.route
                    && !r.pending
                {
                    r.last_rx = Instant::now();
                }
            }
            // Original JS peers rely on session-level heartbeats.
            "ping" | "pong" => {
                if let Some(r) = &mut self.route
                    && !r.pending
                    && !r.heartbeat
                {
                    r.last_rx = Instant::now();
                }
            }
            _ if kind.starts_with("k.") && (current || legacy) => {
                self.inject(m)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn peer_policy(&mut self, m: &Value) -> Result<()> {
        let mut peer = self.peer;
        let previous_report = self.controls.reported_input;
        if m["t"] == "kvm.link" {
            let Some(on) = m["on"].as_bool() else {
                return Ok(());
            };
            peer.linked = on;
        } else {
            self.controls.reported_input = crate::ReportedInput::policy(m);
            peer.drive = m["drive"] == true;
            peer.driven = m["driven"] == true;
            peer.mouse = m["mouse"] != false;
            peer.keyboard = m["keyboard"] == true;
            peer.swap = swap(m, peer);
            peer.portals = m["displayRoutesV1"] == true;
            peer.direct_pad = m["padV1"] == true;
            peer.pad_feedback = m["padRumbleV1"] == true;
            peer.ble_v2 = m["bleInputV2"] == true;
            peer.ble_available = m["bleInputV2"] != false
                && (m["os"] == "win" || (m["os"] == "mac" && cfg!(windows)));
        }
        if peer != self.peer {
            if !peer.linked || !peer.driven || !peer.mouse || (self.peer.keyboard && !peer.keyboard)
            {
                self.cancel_handoff();
            }
            // Recovery must retain a revocation even if home cannot enqueue
            // the release on the helper or network pipe.
            self.peer = peer;
            if self.route.as_ref().is_some_and(|r| {
                !peer.linked
                    || (r.mode == Mode::Driving && !peer.driven)
                    || (r.mode == Mode::Driven && !peer.drive)
                    || (r.mouse && !peer.mouse)
                    || (r.keyboard && !peer.keyboard)
                    || (r.portal.is_some() && !peer.portals)
            }) {
                self.home(true, None)?;
            }
            if !peer.ble_available || !peer.linked {
                self.retire_bluetooth()?;
            }
            if self.direct.is_some() && !self.pad_authorized() {
                self.close_direct(true)?;
            }
            self.publish_controls();
            self.configure()?;
        } else if self.controls.reported_input != previous_report {
            // The first report may agree with every legacy routing default.
            // Publish the observation without reconfiguring the helper.
            self.publish_controls();
        }
        Ok(())
    }

    pub(super) fn arm_target(
        &mut self,
        edge: Option<(u64, Side)>,
        shortcut: bool,
        through: bool,
    ) -> Result<()> {
        // Each authorization belongs to a new route. A chord started under
        // a previous token must never be retargeted, even after rearming.
        self.cancel_handoff();
        if let Some(chord) = self.route.as_mut().and_then(|r| r.switch.as_mut()) {
            chord.disable();
        }
        self.extra_edge = edge;
        self.switch_enabled = shortcut && edge.is_some();
        self.through_side =
            (through && self.switch_enabled && self.settings.crossing_modifier.is_empty())
                .then_some(self.settings.side);
        self.configure()
    }

    pub(super) fn helper_event(&mut self, name: &str, m: &Value) -> Result<()> {
        match name {
            "edge" => self.edge(m)?,
            "portal" => self.edge(m)?,
            "ev" if self.mode() == Mode::Driving => {
                if m["ev"]["t"] == "k.mm" {
                    if let Some(delta) = motion::delta(&m["ev"]) {
                        self.capture_move(delta)?;
                    }
                    return Ok(());
                }
                let can_start_chord = self.switch_enabled
                    && matches!(m["ev"]["t"].as_str(), Some("k.kd" | "k.md"))
                    && Trigger::from_event(&m["ev"]).is_some()
                    && self.route.as_ref().is_some_and(|r| r.keys.ctrl_shift())
                    && self.shortcut_available();
                if let Some(r) = &mut self.route
                    && let Some(event) = checked_event(&m["ev"], r)
                {
                    if let Some(chord) = &mut r.switch {
                        let allowed = r.mouse
                            && r.keyboard
                            && !r.pending
                            && !r.holding_drag
                            && !r.bluetooth
                            && !r.left_down
                            && r.held_drag.is_none()
                            && r.portal.is_none()
                            && self.incoming_drag.is_none();
                        let consumed = chord.update(&event, allowed && can_start_chord);
                        if chord.requested && chord.consumed.is_none() && r.keys.modifiers_up() {
                            chord.requested = false;
                            if !consumed {
                                self.drive_event(event)?;
                            }
                            if allowed {
                                self.switch_remote(None)?;
                            }
                            return Ok(());
                        }
                        if consumed {
                            return Ok(());
                        }
                    }
                    let released = event["t"] == "k.mu" && event["b"] == 0;
                    let escape = event["t"] == "k.kd" && event["code"] == "Escape";
                    // Consume both halves locally. Otherwise drag.cancel can
                    // beat k.kd to the peer and Esc reaches the foreground app.
                    if event["code"] == "Escape" && (r.drag_escape || r.held_drag.is_some()) {
                        r.drag_escape = escape;
                        if escape && r.held_drag.take().is_some() {
                            self.drag_event(Event::DragCancel)?;
                            if cfg!(target_os = "linux") {
                                return self.home(true, None);
                            }
                        }
                        return Ok(());
                    }
                    if released || escape {
                        r.left_down = false;
                    } else if event["t"] == "k.md" && event["b"] == 0 {
                        r.left_down = true;
                    }
                    let drop_drag = released && r.held_drag.take().is_some();
                    self.drive_event(event)?;
                    if drop_drag {
                        self.drag_event(Event::DragDrop)?;
                    }
                }
            }
            "return" if self.mode() == Mode::Driven => {
                let paths = if self.drag_files
                    && offset(m).is_some()
                    && self.incoming_drag.is_none()
                    && self.route.as_ref().is_some_and(|r| {
                        r.portal.is_none()
                            && r.mouse
                            && !r.pending
                            && (!cfg!(target_os = "linux") || r.left_down)
                    }) {
                    local_paths(m)
                } else {
                    Vec::new()
                };
                self.home_with_files(true, offset(m), paths)?;
            }
            "local" if self.mode() == Mode::Driven => self.home(true, None)?,
            // The driven helper could not inject into an elevated window (UIPI).
            // It reports this once; hand the pointer back with a clear reason.
            "adminWindow" if self.mode() == Mode::Driven => {
                self.home(true, None)?;
                self.status(
                    "上次远程操作遇到管理员窗口，键鼠已交还本机。请检查本机的登录与 UAC 通道。",
                );
            }
            // The helper releases held buttons after the local app stalls. That
            // is not a reason to end the route (upstream only logs it).
            "letGo" => {}
            // A restarted helper has no capture or armed return left. Any
            // active route must be released so both sides agree.
            "ready" => {
                self.cancel_handoff();
                if self.route.is_some() {
                    self.home(true, None)?;
                    self.status("键鼠助手已重新启动，已收回控制");
                }
            }
            "hotkey" if self.pending_edge.is_some() || self.switch_back.is_some() => {
                self.cancel_handoff();
            }
            "hotkey" if self.mode() != Mode::Home => self.home(true, None)?,
            // A native return can arrive just after a remote release. It must
            // never be interpreted as a new request to leave this desktop.
            "hotkey" if m["local"] != true && m["wasCapturing"] != true => {
                if !self.visiting && self.pending_edge.is_none() && self.can_drive() {
                    match self.settings.hotkey_switch {
                        1 if self.settings.enabled && self.peer.mouse => {
                            self.start_drive(true, None, None)?
                        }
                        2 if self.settings.keyboard && self.peer.keyboard => {
                            self.start_drive(false, None, None)?
                        }
                        2 => self.status("仅切换键盘需要双方都开启共享键盘"),
                        _ => {}
                    }
                }
            }
            "shake" if self.mode() == Mode::Driving && self.settings.shake_home => {
                self.home(true, None)?;
            }
            "captureEnded" if self.mode() == Mode::Driving => {
                self.home(true, None)?;
                match m["reason"].as_str() {
                    Some("deadman") => self.status("键鼠助手超时，已自动收回控制"),
                    Some("secureDesktop") => {
                        self.status("已回到本机，请在管理员提示或锁屏界面使用本机键鼠")
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn can_drive(&self) -> bool {
        self.ready()
            && !self.controls.direct.exclusive()
            && !self.controls.locked
            && self.settings.drive
            && self.peer.linked
            && self.peer.driven
            && self
                .helper
                .as_ref()
                .is_some_and(|h| h.configuring.is_none())
            && self.mode() == Mode::Home
    }

    fn edge(&mut self, m: &Value) -> Result<()> {
        if m["event"] == "portal" && m["id"].as_str().is_some_and(|id| id.starts_with("peer-")) {
            if self.route.is_some() {
                return self.bring_home();
            }
            return self.hit_target(m);
        }
        let destination = if m["event"] == "portal" && self.portal_capable && self.peer.portals {
            m["id"]
                .as_str()
                .and_then(|id| id.split_once(':'))
                .and_then(|(generation, index)| {
                    if generation.parse::<u64>().ok()? != self.controls.generation {
                        return None;
                    }
                    *self.controls.edges.get(index.parse::<usize>().ok()?)?
                })
        } else {
            None
        };
        let margin = f64::from(self.settings.corner_percent) / 100.;
        let allowed = !self.visiting
            && self.pending_edge.is_none()
            && self.can_drive()
            && self.settings.enabled
            && self.peer.mouse
            && !self.excluded()
            && offset(m).is_some_and(|v| {
                (margin..=1. - margin).contains(&v)
                    && (destination.is_some()
                        || (m["event"] != "portal"
                            && !self.custom_layout()
                            && self.monitors.accepts_edge(
                                self.settings.layout(),
                                v,
                                self.split_edge(),
                            )))
            });
        if !allowed || (m.get("drag").is_some() && !self.drag_files) {
            // Both helpers grab the pointer BEFORE reporting an edge.
            if self.mode() == Mode::Driving {
                return self.home(true, None);
            }
            return self.native(json!({"cmd":"capture", "on":false}));
        }
        self.start_drive(true, Some(m), destination)
    }

    pub(super) fn start_drive(
        &mut self,
        mouse: bool,
        edge: Option<&Value>,
        destination: Option<(twindesk_core::crossing::Side, usize)>,
    ) -> Result<()> {
        let paths = edge.map(local_paths).unwrap_or_default();
        if edge.is_some_and(|m| m.get("drag").is_some())
            && (paths.is_empty() || destination.is_some() || !self.drag_files || self.visiting)
        {
            // The native edge took the pointer before reporting its files.
            // An invalid selection must never turn into a plain KVM take.
            return self.native(json!({"cmd":"capture","on":false}));
        }
        let mut layout = self.settings.layout();
        if self.direct.is_some() {
            self.close_direct(true)?;
        }
        let keyboard = self.settings.keyboard && self.peer.keyboard && !self.using_gamepad();
        let modifiers = mouse && keyboard && self.ordinary_desktop();
        self.local_route += 1;
        let id = self.local_route;
        let mut take = json!({
            "t":"kvm.take", "route":id, "mouse":mouse, "keyboard":keyboard, "os":super::OS,
            "heartbeat":true, "crossingModifierV1":modifiers,
        });
        if let Some((side, target)) = destination {
            layout.side = side;
            take["portal"] = json!({"index":target, "epoch":self.controls.remote_epoch});
            take["side"] = json!(layout.reverse().side);
            take["offset"] = json!(edge.and_then(offset).unwrap_or(0.5));
            if modifiers && let Some(m) = edge {
                take["crossingFlags"] = json!(bits(&m["crossingFlags"]));
            }
        } else if let Some(m) = edge {
            let position = offset(m).unwrap_or(0.5);
            if self.visiting {
                layout.along = self.monitors.visit_shift(layout.side, position);
            }
            take["side"] = json!(layout.reverse().side);
            take["offset"] = json!(self.monitors.to_peer(layout, position));
            take["along"] = json!(layout.along);
            if modifiers {
                take["crossingFlags"] = json!(bits(&m["crossingFlags"]));
            }
        }
        let mut route = Route::new(Mode::Driving, id, layout, keyboard);
        route.bluetooth = self.controls.bluetooth == super::Bluetooth::Ready;
        if route.bluetooth {
            take["bleV1"] = json!(true);
        }
        route.portal = destination.map(|(_, index)| index);
        route.mouse = mouse;
        route.modifiers = modifiers;
        if self.switch_enabled && mouse && keyboard && !route.bluetooth && route.portal.is_none() {
            route.switch = Some(SwitchChord {
                through: (self.through_available()
                    && edge.is_none_or(|m| bits(&m["crossingFlags"]) == 0)
                    && paths.is_empty())
                .then(motion::FastPush::default),
                ..SwitchChord::default()
            });
        }
        self.route_features(&mut route);
        if route.lock_feedback.enabled {
            take["lockEchoV1"] = json!(true);
        }
        let drag = (!paths.is_empty()).then(|| uuid::Uuid::new_v4().to_string());
        if let Some(tag) = &drag {
            take["drag"] = json!({"count":paths.len(), "id":tag});
            route.held_drag = Some((tag.clone(), paths.clone()));
        }
        self.clear_drag()?;
        self.route = Some(route);
        // Restate capture even after a native edge: the helper already began
        // capturing itself, and the Windows service keeps the last capture
        // command to replay to a new agent after a desktop switch. Skipping
        // it left that replay as a stale "off" (UAC/lock screen loses input).
        if !self.using_gamepad() && (edge.is_none() || (cfg!(windows) && !self.ordinary_desktop()))
        {
            self.native(json!({"cmd":"capture","on":true,"mouse":mouse,"keyboard":keyboard}))?;
        }
        self.native(json!({"cmd":"emergencyActive", "on":true}))?;
        self.refresh_keyboard()?;
        self.send(take)?;
        if let Some(tag) = drag {
            self.drag_event(Event::DragStart(tag, paths))?;
        }
        self.drag_event(Event::Mode(Mode::Driving))
    }

    fn accept(&mut self, m: &Value) -> Result<()> {
        let Some(r) = &mut self.route else {
            return Ok(());
        };
        if !r.pending {
            return Ok(());
        }
        if r.bluetooth && (m["bleV1"] != true || m["heartbeat"] != true) {
            return self.end_bluetooth(true);
        }
        if r.keyboard && m["keyboard"] == false {
            // Native edge capture cannot drop just its keyboard mid-route.
            use crate::ReportedInput;
            self.peer.keyboard = false;
            self.controls.reported_input = match self.controls.reported_input {
                ReportedInput::Both => ReportedInput::Mouse,
                ReportedInput::Keyboard => ReportedInput::Unavailable,
                other => other,
            };
            self.home(true, None)?;
            self.publish_controls();
            self.configure()?;
            self.status("对端仅允许鼠标，请再次跨屏");
            return Ok(());
        }
        r.pending = false;
        r.last_rx = Instant::now();
        r.heartbeat = m["heartbeat"] == true;
        r.modifiers &= m["crossingModifierV1"] == true;
        r.lock_feedback.enabled &= m["lockEchoV1"] == true;
        r.queue_motion()?;
        let queued = std::mem::take(&mut r.queued);
        let id = r.id;
        if r.modifiers {
            self.native(json!({"cmd":"crossingWatch"}))?;
        }
        for mut event in queued {
            event["route"] = json!(id);
            self.routed_event(event)?;
        }
        Ok(())
    }

    fn take(&mut self, id: u64, m: &Value) -> Result<()> {
        if id <= self.peer_route {
            return Ok(());
        }
        self.peer_route = id;
        let mouse = m["mouse"] != false;
        let portal = m["portal"]["index"]
            .as_u64()
            .and_then(|id| usize::try_from(id).ok())
            .filter(|&index| {
                mouse
                    && self.peer.portals
                    && self.portal_capable
                    && self.path.is_some()
                    && self.ordinary_desktop()
                    && self.controls.local_epoch > 0
                    && m["portal"]["epoch"] == self.controls.local_epoch
                    && index < self.monitors.local.len()
                    && offset(m).is_some()
                    && Layout::from_wire(&m["side"], &m["along"]).is_some()
                    && m.get("drag").is_none()
            });
        let keyboard = self.settings.keyboard && self.peer.keyboard && m["keyboard"] != false;
        let permitted = self.ready()
            && self.pending_edge.is_none()
            && !self.controls.direct.exclusive()
            && (m["bleV1"] != true
                || (self.controls.bluetooth == super::Bluetooth::Ready && m["heartbeat"] == true))
            && !self.controls.locked
            && self.settings.driven
            && self.peer.linked
            && self.peer.drive
            && (!mouse || (self.settings.enabled && self.peer.mouse))
            && (mouse || keyboard)
            && (m.get("portal").is_none() || portal.is_some());
        if !permitted || self.mode() == Mode::Driving {
            let reason = if permitted { "busy" } else { "not_allowed" };
            return self.send(json!({"t":"kvm.refuse", "route":id, "why":reason}));
        }
        if self.mode() == Mode::Driven {
            self.home(false, None)?;
        }
        if self.direct.is_some() {
            self.close_direct(true)?;
        }
        self.clear_drag()?;
        let fallback = self
            .monitors
            .incoming
            .unwrap_or_else(|| self.settings.layout());
        // take.side is already the landing side; along is still sender-relative.
        let mut layout = Layout::from_wire(&m["side"], &m["along"]).unwrap_or(fallback);
        layout.along = m["along"]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .map_or(fallback.along, i32::saturating_neg);
        if mouse && portal.is_none() && self.monitors.zones(layout).as_deref() == Some("none") {
            return self.send(json!({"t":"kvm.refuse", "route":id, "why":"not_allowed"}));
        }
        let mut route = Route::new(Mode::Driven, id, layout, keyboard);
        route.bluetooth = m["bleV1"] == true;
        route.portal = portal;
        route.mouse = mouse;
        self.route_features(&mut route);
        route.lock_feedback.enabled &= m["lockEchoV1"] == true;
        route.swap = self.settings.swap_ctrl_cmd && swap(m, self.peer);
        route.heartbeat = m["heartbeat"] == true;
        // Full KVM's service allowlist does not relay crossingWatch/Flags.
        let modifiers =
            mouse && keyboard && self.ordinary_desktop() && m["crossingModifierV1"] == true;
        route.modifiers = modifiers;
        self.route = Some(route);
        self.native(json!({"cmd":"releaseAll"}))?;
        self.native(json!({"cmd":"emergencyActive", "on":true}))?;
        self.native(json!({"cmd":"crossingFlags", "flags":if modifiers { bits(&m["crossingFlags"]) } else { 0 }}))?;
        if mouse {
            if let Some(index) = portal {
                let Some(mut placement) = self.monitors.portal(index, layout.side, 0) else {
                    return self.home(true, None);
                };
                let request = format!("place:{}", uuid::Uuid::new_v4());
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_millis() as u64;
                placement["cmd"] = json!("placePortal");
                placement["id"] = json!(request);
                placement["offset"] = json!(offset(m).unwrap_or(0.5));
                placement["deadlineMs"] = json!(now + 650);
                if let Some(route) = self.route.as_mut() {
                    route.pending = true;
                    route.placement = Some(request);
                }
                return self.native(placement);
            }
            if m.get("side").is_none() && m.get("offset").is_none() {
                self.native(json!({"cmd":"place", "center":true}))?;
            } else {
                let point = self.monitors.land(layout, offset(m).unwrap_or(0.5));
                self.native(json!({"cmd":"place", "side":layout.side, "offset":point}))?;
            }
            self.arm_return()?;
        }
        self.acknowledge_take()?;
        if mouse {
            self.expect_drag(m)?;
            if let Some(route) = &mut self.route {
                route.holding_drag = self.incoming_drag.is_some();
            }
        }
        Ok(())
    }

    fn acknowledge_take(&self) -> Result<()> {
        let Some(route) = &self.route else {
            return Ok(());
        };
        self.refresh_keyboard()?;
        self.send(json!({
            "t":"kvm.accept", "route":route.id, "keyboard":route.keyboard, "lockEchoV1":route.lock_feedback.enabled,
            "crossingModifierV1":route.modifiers, "heartbeat":route.heartbeat, "bleV1":route.bluetooth
        }))?;
        self.drag_event(Event::Mode(Mode::Driven))
    }

    pub(super) fn placement_reply(&mut self, message: &Value) -> Result<()> {
        let Some(route) = self
            .route
            .as_mut()
            .filter(|r| r.placement.is_some() && r.placement.as_deref() == message["id"].as_str())
        else {
            return Ok(());
        };
        if message["ok"] != true {
            let id = route.id;
            self.home(false, None)?;
            return self.send(json!({"t":"kvm.refuse", "route":id, "why":"display"}));
        }
        route.pending = false;
        route.placement = None;
        route.last_rx = Instant::now();
        self.arm_return()?;
        self.acknowledge_take()
    }

    pub(super) fn arm_return(&mut self) -> Result<()> {
        let Some(r) = &self.route else { return Ok(()) };
        if r.mode != Mode::Driven || !r.mouse || r.pending {
            return Ok(());
        }
        if let Some(index) = r.portal {
            let Some(portal) = self.monitors.portal(index, r.layout.side, 0) else {
                return self.home(true, None);
            };
            return self.native(json!({
                "cmd":"armReturn","on":true,"side":r.layout.side,"portal":portal,
                "resistancePx":self.settings.resistance_px,"requireModifier":false
            }));
        }
        let zones = self.monitors.zones(r.layout);
        if zones.as_deref() == Some("none") {
            return self.home(true, None);
        }
        self.native(json!({
            "cmd":"armReturn", "on":true, "side":r.layout.side,
            "zones":zones, "resistancePx":self.settings.resistance_px, "requireModifier":r.modifiers
        }))
    }

    fn inject(&mut self, m: &Value) -> Result<()> {
        let Some(route) = self
            .route
            .as_mut()
            .filter(|r| r.mode == Mode::Driven && !r.pending)
        else {
            return Ok(());
        };
        if m["t"] == "k.mm" {
            if route.mouse
                && let Some(delta) = motion::delta(m)
            {
                let now = Instant::now();
                if !route.heartbeat {
                    route.last_rx = now;
                }
                let turn = !route.holding_drag
                    && route.motion.turns(delta)
                    && self
                        .helper
                        .as_ref()
                        .is_some_and(|h| h.motion_pressure() == Pressure::Ready);
                let previous = if turn { route.motion.take() } else { None };
                route.motion.add(delta, now);
                if let Some([dx, dy]) = previous {
                    self.inject_move(dx, dy)?;
                }
            }
            return Ok(());
        }
        let Some(event) = checked_event(m, route) else {
            return Ok(());
        };
        if !route.heartbeat {
            // A backlogged stream of mouse moves cannot renew a negotiated
            // route lease. 3.3.5 instead uses input and session ping/pong.
            route.last_rx = Instant::now();
        }
        if event["code"] == "Escape" && (route.drag_escape || self.incoming_drag.is_some()) {
            route.drag_escape = event["t"] == "k.kd";
            if route.drag_escape && self.incoming_drag.is_some() {
                self.cancel_drag()?;
            }
            return Ok(());
        }
        if route.holding_drag {
            // A fast button-up may beat the manifest, or the Mac panel's
            // mouseDown. Keep it behind the moves that chose the drop target.
            return route.enqueue(event);
        }
        self.flush_motion()?;
        self.inject_event(event)
    }

    pub(super) fn flush_drag(&mut self) -> Result<()> {
        if let Some(route) = self.route.as_mut().filter(|r| r.mode == Mode::Driven) {
            route.holding_drag = false;
            route.queue_motion()?;
            for event in std::mem::take(&mut route.queued) {
                self.inject_event(event)?;
            }
        }
        Ok(())
    }

    // Common path: construct just the final helper message, once per burst.
    fn inject_move(&self, dx: f64, dy: f64) -> Result<()> {
        let scale = f64::from(self.settings.speed) / 100.;
        self.native(json!({"cmd":"inject","ev":{"t":"k.mm","dx":dx*scale,"dy":dy*scale}}))
    }

    fn inject_event(&mut self, mut event: Value) -> Result<()> {
        let Some(route) = self.route.as_mut() else {
            return Ok(());
        };
        if event["t"] == "k.mm" {
            let Some([dx, dy]) = motion::delta(&event) else {
                return Ok(());
            };
            return self.inject_move(dx, dy);
        }
        if event["t"] == "k.wh" {
            let lines = event["mode"] == "line";
            if lines != route.wheel_lines {
                route.wheel = [0.; 2];
                route.wheel_lines = lines;
            }
            let factor = f64::from(self.settings.scroll_speed) / 100.;
            let reverse = [
                self.settings.reverse_horizontal,
                self.settings.reverse_scroll,
            ];
            for (i, key) in ["dx", "dy"].iter().enumerate() {
                let mut delta = event[*key].as_f64().unwrap_or_default() * factor;
                if reverse[i] {
                    delta = -delta;
                }
                // The macOS injector consumes whole wheel units; Windows
                // accumulates sub-notch deltas inside its native injector.
                if cfg!(target_os = "macos") {
                    delta += route.wheel[i];
                    route.wheel[i] = delta.fract();
                    delta = delta.trunc();
                }
                event[*key] = json!(delta);
            }
            if event["dx"] == 0. && event["dy"] == 0. {
                return Ok(());
            }
        }
        if event["t"] == "k.mod" {
            // Reconcile on delivery, not while a pending drag buffers input.
            let releases = route
                .keys
                .release_missing(bits(&event["flags"]), route.swap)?;
            for command in releases {
                self.native(command)?;
            }
            return self.native(json!({"cmd":"crossingFlags", "flags":event["flags"]}));
        }
        if event["t"] == "k.kd" || event["t"] == "k.ku" {
            let commands = route.keys.receive(&event, route.swap)?;
            let read_locks = route
                .lock_feedback
                .observe(
                    event["code"].as_str().unwrap_or_default(),
                    event["t"] == "k.kd",
                )
                .then(|| route.lock_feedback.request_id(route.keyboard_id));
            for command in commands {
                self.native(command)?;
            }
            if let Some(id) = read_locks {
                self.native(json!({"cmd":"caps","id":id}))?;
            }
            return Ok(());
        }
        if event["t"] == "k.ge" {
            if let Some(gestures) = &mut route.gestures {
                for command in gestures.handle(&event, &route.keys, Instant::now()) {
                    self.native(command)?;
                }
            }
            return Ok(());
        }
        let dropped = event["t"] == "k.mu" && event["b"] == 0;
        if dropped {
            route.left_down = false;
        } else if event["t"] == "k.md" && event["b"] == 0 {
            route.left_down = true;
        }
        self.native(json!({"cmd":"inject", "ev":event}))?;
        if dropped && self.incoming_drag.take().is_some() {
            self.drag_event(Event::DragDrop)?;
        }
        Ok(())
    }

    pub(super) fn home(&mut self, tell_peer: bool, point: Option<f64>) -> Result<()> {
        self.home_with_files(tell_peer, point, Vec::new())
    }

    fn home_with_files(
        &mut self,
        tell_peer: bool,
        point: Option<f64>,
        paths: Vec<PathBuf>,
    ) -> Result<()> {
        let Some(r) = self.route.take() else {
            return Ok(());
        };
        let back = self.incoming_drag.as_ref().and_then(|d| d.wire_id.as_ref());
        let outgoing = (!paths.is_empty()).then(|| uuid::Uuid::new_v4().to_string());
        let mut capture = json!({"cmd":"capture", "on":false});
        let message = if r.mode == Mode::Driving {
            if let Some(point) = point
                && r.portal.is_none()
            {
                capture["side"] = json!(r.layout.side);
                capture["offset"] = json!(self.monitors.land(r.layout, point));
            }
            if tell_peer {
                self.local_route += 1;
            }
            json!({"t":"kvm.release", "route":self.local_route})
        } else {
            let mut home = json!({"t":"kvm.home", "route":r.id});
            if let Some(point) = point
                && r.portal.is_none()
            {
                home["offset"] = json!(self.monitors.to_peer(r.layout, point));
                if let Some(id) = back {
                    home["drag"] = json!({"back":id});
                } else if let Some(tag) = &outgoing {
                    home["drag"] = json!({"count":paths.len(), "id":tag});
                }
            }
            home
        };
        // Try *all* releases even if one pipe/queue has already failed.
        // Cancel OLE before releasing injected buttons: an up can otherwise
        // turn a return, timeout or disconnect into a drop.
        let mut result = self.clear_drag();
        if let Some(gestures) = r.gestures {
            for command in gestures.cancel() {
                result = result.and(self.native(command));
            }
        }
        result = result.and(self.native(capture));
        for command in [
            json!({"cmd":"armReturn", "on":false}),
            json!({"cmd":"releaseAll"}),
            json!({"cmd":"emergencyActive", "on":false}),
        ] {
            result = result.and(self.native(command));
        }
        // Capture must be off before applying a confirmed state. Never
        // change the local keyboard on a timeout or secure desktop.
        if result.is_ok()
            && r.mode == Mode::Driving
            && !r.pending
            && r.last_rx.elapsed() < SILENCE
            && self.ordinary_desktop()
            && self.ready()
            && !self.controls.locked
            && let Some(command) = r.lock_feedback.restore
        {
            result = self.native(command);
        }
        if let Some(command) = r.keys.restore() {
            result = result.and(self.native(command));
        }
        if tell_peer {
            result = result.and(self.send(message));
        }
        #[cfg(windows)]
        if self.gamepad.take().is_some() {
            result = result.and(self.configure());
        }
        if result.is_ok()
            && let Some(tag) = outgoing
        {
            result = self.drag_event(Event::DragStart(tag, paths));
        }
        // Mode(Home) cancels only held drags. A released file promise may
        // still be streaming after the pointer has returned.
        result.and(self.drag_event(Event::Mode(Mode::Home)))
    }
}

fn merge_scroll(last: &mut Value, next: &Value) -> bool {
    if last["t"] != "k.wh" || next["t"] != "k.wh" || last["mode"] != next["mode"] {
        return false;
    }
    let (Some(a), Some(b)) = (motion::delta(last), motion::delta(next)) else {
        return false;
    };
    // Preserve direction reversals and keep the combined Windows wheel
    // amount inside signed 16 bits even at 400% scroll speed.
    let limit = if last["mode"] == "line" { 64. } else { 2048. };
    if a.into_iter()
        .zip(b)
        .any(|(x, y)| (x == 0.) != (y == 0.) || x * y < 0. || (x + y).abs() > limit)
    {
        return false;
    }
    last["dx"] = json!(a[0] + b[0]);
    last["dy"] = json!(a[1] + b[1]);
    true
}

fn offset(m: &Value) -> Option<f64> {
    m["offset"].as_f64().filter(|v| (0.0..=1.0).contains(v))
}

fn bits(flags: &Value) -> u64 {
    flags.as_u64().filter(|n| *n <= 15).unwrap_or(0)
}

fn swap(m: &Value, peer: Peer) -> bool {
    match m["os"].as_str() {
        Some("mac") => !cfg!(target_os = "macos"),
        Some("win" | "linux") => cfg!(target_os = "macos"),
        _ => peer.swap,
    }
}

// Rebuild both directions from the v1 fields. No paths, nested commands or
// helper-specific metadata can cross the network through the input stream.
fn checked_event(m: &Value, route: &mut Route) -> Option<Value> {
    let kind = m["t"].as_str()?;
    let event = match kind {
        "k.wh" if route.mouse => {
            let [dx, dy] = motion::delta(m)?;
            let mode = if m["mode"] == "line" { "line" } else { "pixel" };
            json!({"t":kind, "dx":dx, "dy":dy, "mode":mode})
        }
        "k.ge" if route.gestures.is_some() => gesture::checked(m)?,
        "k.md" | "k.mu" if route.mouse => {
            let b = m["b"].as_u64().filter(|b| *b <= 4)?;
            json!({"t":kind, "b":b})
        }
        "k.mod" if route.modifiers => {
            let flags = m["flags"].as_u64().filter(|n| *n <= 15)?;
            if route.mode == Mode::Driving {
                route.keys.reconcile_source(flags);
            }
            json!({"t":kind, "flags":flags})
        }
        "k.kd" | "k.ku" if route.keyboard => {
            // A late lock snapshot must never undo a real key press.
            route.locks_until = None;
            let event = route.keys.checked(m, route.mode == Mode::Driving)?;
            let code = event["code"].as_str()?;
            if route.mode == Mode::Driving {
                route.lock_feedback.observe(code, kind == "k.kd");
            }
            if route.layout_watch.observe(code, kind == "k.kd") {
                route.refresh_at = Some(Instant::now() + REFRESH_LAYOUT);
            }
            event
        }
        _ => return None,
    };
    Some(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use twindesk_core::crossing::Side;

    #[test]
    fn pending_wheel_burst_does_not_exhaust_the_accept_queue_or_merge_reversals() {
        let mut r = Route::new(
            Mode::Driving,
            1,
            Layout {
                side: Side::Left,
                along: 0,
            },
            true,
        );
        for _ in 0..200 {
            r.enqueue(json!({"t":"k.wh","mode":"pixel","dx":0,"dy":1}))
                .unwrap();
        }
        r.enqueue(json!({"t":"k.wh","mode":"pixel","dx":0,"dy":-1}))
            .unwrap();
        r.enqueue(json!({"t":"k.wh","mode":"line","dx":0,"dy":-1}))
            .unwrap();
        r.enqueue(json!({"t":"k.wh","mode":"line","dx":-1,"dy":0}))
            .unwrap();
        r.enqueue(json!({"t":"k.ku","code":"KeyA"})).unwrap();
        assert_eq!(r.queued.len(), 5);
        assert_eq!(r.queued[0]["dy"], 200.);
        assert_eq!(r.queued[1]["dy"], -1);
        assert_eq!(r.queued[4]["t"], "k.ku");
    }

    #[test]
    fn pending_accept_and_drag_hold_preserve_fences_and_cancel_drops_motion() {
        let now = Instant::now();
        for mode in [Mode::Driving, Mode::Driven] {
            let mut r = Route::new(
                mode,
                1,
                Layout {
                    side: Side::Left,
                    along: 0,
                },
                true,
            );
            r.holding_drag = mode == Mode::Driven;
            r.motion.add([1., 0.], now);
            r.motion.add([2., -1.], now);
            r.enqueue(json!({"t":"k.md","b":0})).unwrap();
            r.motion.add([-1., 3.], now);
            r.enqueue(json!({"t":"k.ku","code":"KeyA"})).unwrap();
            assert_eq!(
                r.queued,
                [
                    json!({"t":"k.mm","dx":3.,"dy":-1.}),
                    json!({"t":"k.md","b":0}),
                    json!({"t":"k.mm","dx":-1.,"dy":3.}),
                    json!({"t":"k.ku","code":"KeyA"}),
                ]
            );
            r.motion.add([99., 0.], now);
            r.discard_drag_input();
            assert!(r.queued.is_empty() && r.motion.take().is_none());
        }
    }

    #[test]
    fn mouse_only_route_rejects_keyboard_and_gesture_input() {
        let mut r = Route::new(
            Mode::Driven,
            1,
            Layout {
                side: Side::Left,
                along: 0,
            },
            false,
        );
        assert!(checked_event(&json!({"t":"k.ge","g":"overview"}), &mut r).is_none());
        assert!(checked_event(&json!({"t":"k.kd","code":"KeyA","im":"ja"}), &mut r).is_none());
        assert!(checked_event(&json!({"t":"k.md","b":0}), &mut r).is_some());
    }
}
