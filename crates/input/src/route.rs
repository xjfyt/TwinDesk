//! Route ownership and the ordered relative-input stream. A native edge has
//! already captured locally. Buffer until the peer accepts, then send in order.
use super::{
    Command, Event, Mode, Peer, Worker,
    drag::local_paths,
    geometry::Layout,
    gesture::{self, Gestures},
    keyboard::{self, Keys},
    motion::{self, Motion},
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

const ACCEPT: Duration = Duration::from_secs(1);
const SILENCE: Duration = Duration::from_secs(2);
const BEAT: Duration = Duration::from_millis(400);
const REFRESH_LAYOUT: Duration = Duration::from_millis(400);
// Reserve queue space for releases, clicks and heartbeats during bulk sends.
const MOVE_BACKLOG: usize = 8;

// The Linux C helper echoes numeric IDs only. Use a local sequence, never
// a peer-supplied route ID. Reserve a range away from config and ping IDs.
#[cfg(target_os = "linux")]
fn next_layout_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1 << 40);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(super) struct Route {
    pub mode: Mode,
    id: u64,
    layout: Layout,
    mouse: bool,
    keyboard: bool,
    keys: Keys,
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
    holding_drag: bool,
    queued: Vec<Value>,
    // Only an edge reported by our own helper can supply these paths.
    held_drag: Option<(String, Vec<PathBuf>)>,
    left_down: bool,
    drag_escape: bool,
    wheel: [f64; 2],
    wheel_lines: bool,
}

impl Route {
    fn new(mode: Mode, id: u64, layout: Layout, keyboard: bool) -> Self {
        let now = Instant::now();
        Self {
            mode,
            id,
            layout,
            mouse: true,
            keyboard,
            keys: Keys::default(),
            refresh_at: None,
            #[cfg(target_os = "linux")]
            layout_generation: next_layout_id(),
            #[cfg(not(target_os = "linux"))]
            layout_generation: 0,
            gestures: None,
            swap: false,
            locks_until: keyboard.then_some(now + Duration::from_secs(3)),
            modifiers: false,
            heartbeat: false,
            pending: mode == Mode::Driving,
            last_rx: now,
            next_beat: now,
            motion: Motion::default(),
            holding_drag: false,
            queued: Vec::new(),
            held_drag: None,
            left_down: false,
            drag_escape: false,
            wheel: [0.; 2],
            wheel_lines: false,
        }
    }

    pub fn wait(&self) -> Duration {
        let now = Instant::now();
        let mut deadline = self.next_beat.min(self.last_rx + self.timeout());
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
        format!(
            "layout:{:?}:{}:{}",
            self.mode, self.id, self.layout_generation
        )
    }

    fn enqueue(&mut self, event: Value) -> Result<()> {
        // Only used while waiting for accept or for the native drag to arm.
        self.queue_motion()?;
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
                self.native(json!({"cmd":"caps", "id":format!("caps:{}", route.id)}))?;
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
        } else if route.mode == Mode::Driving
            && message["id"] == format!("caps:{}", route.id)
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

    fn mode(&self) -> Mode {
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
            self.home(true, None)?;
            self.status(message);
        }
        Ok(())
    }

    pub(super) fn tick_route(&mut self, commands: &flume::Receiver<Command>) -> Result<()> {
        self.expire_route()?;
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
                self.send(json!({"t":"kvm.keepalive", "route":id}))?;
            }
        }
        let Some(route) = self.route.as_mut() else {
            return Ok(());
        };
        if !route.pending && !route.holding_drag && route.motion.deadline().is_some() {
            let driving = route.mode == Mode::Driving;
            let busy = if driving {
                self.helper.as_ref().is_some_and(|h| !h.messages.is_empty())
            } else {
                !commands.is_empty()
            };
            if route
                .motion
                .due(now, busy, driving && self.outgoing.len() >= MOVE_BACKLOG)
            {
                self.flush_motion()?;
            }
        }
        if let Some(route) = &mut self.route
            && route.refresh_at.is_some_and(|t| now >= t)
        {
            route.refresh_at = None;
            #[cfg(target_os = "linux")]
            {
                route.layout_generation = next_layout_id();
            }
            #[cfg(not(target_os = "linux"))]
            {
                route.layout_generation += 1;
            }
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

    fn flush_motion(&mut self) -> Result<()> {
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
            self.send(json!({"t":"k.mm", "route":id, "dx":dx, "dy":dy}))?;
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
        self.flush_motion()?;
        self.send(event)
    }

    pub(super) fn wire(&mut self, message: Value) -> Result<()> {
        let m = &message;
        let Some(kind) = m["t"].as_str() else {
            return Ok(());
        };
        let id = m["route"]
            .as_u64()
            .filter(|n| (1..=9_007_199_254_740_991).contains(n));
        let current = self.route.as_ref().is_some_and(|r| Some(r.id) == id);
        let legacy = m.get("route").is_none() && self.route.as_ref().is_some_and(|r| !r.heartbeat);
        match kind {
            "kvm.layout" => {
                if let Some(layout) = Layout::from_wire(&m["pcSide"], &m["along"]) {
                    self.monitors.incoming = Some(layout.reverse());
                    if let Some(route) = &mut self.route
                        && route.mode == Mode::Driven
                    {
                        route.layout = layout.reverse();
                        self.arm_return()?;
                    }
                }
            }
            "kvm.displays" => {
                if self.monitors.update_remote(&m["displays"]) {
                    self.configure()?;
                    self.arm_return()?;
                }
            }
            "kvm.policy" | "kvm.link" => self.peer_policy(m)?,
            "kvm.caps" if (current || legacy) && self.mode() == Mode::Driven => {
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
        if m["t"] == "kvm.link" {
            let Some(on) = m["on"].as_bool() else {
                return Ok(());
            };
            peer.linked = on;
        } else {
            peer.drive = m["drive"] == true;
            peer.driven = m["driven"] == true;
            peer.mouse = m["mouse"] != false;
            peer.keyboard = m["keyboard"] == true;
            peer.swap = swap(m, peer);
        }
        if peer != self.peer {
            if self.route.as_ref().is_some_and(|r| {
                !peer.linked
                    || (r.mode == Mode::Driving && !peer.driven)
                    || (r.mode == Mode::Driven && !peer.drive)
                    || (r.mouse && !peer.mouse)
                    || (r.keyboard && !peer.keyboard)
            }) {
                self.home(true, None)?;
            }
            self.peer = peer;
            self.configure()?;
        }
        Ok(())
    }

    pub(super) fn helper_event(&mut self, name: &str, m: &Value) -> Result<()> {
        match name {
            "edge" => self.edge(m)?,
            "ev" if self.mode() == Mode::Driving => {
                if m["ev"]["t"] == "k.mm" {
                    if let Some(route) = self.route.as_mut().filter(|r| r.mouse)
                        && let Some(delta) = motion::delta(&m["ev"])
                    {
                        route.motion.add(delta, Instant::now());
                    }
                    return Ok(());
                }
                if let Some(r) = &mut self.route
                    && let Some(event) = checked_event(&m["ev"], r)
                {
                    let released = event["t"] == "k.mu" && event["b"] == 0;
                    let escape = event["t"] == "k.kd" && event["code"] == "Escape";
                    // Consume both halves locally. Otherwise drag.cancel can
                    // beat k.kd to the peer and Esc reaches the foreground app.
                    if event["code"] == "Escape" && (r.drag_escape || r.held_drag.is_some()) {
                        r.drag_escape = escape;
                        if escape && r.held_drag.take().is_some() {
                            self.drag_event(Event::DragCancel)?;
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
                let paths =
                    if self.drag_files && offset(m).is_some() && self.incoming_drag.is_none() {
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
                    "当前窗口以管理员身份运行，不接受另一台电脑的键鼠；请使用本机键鼠，或开启登录与 UAC",
                );
            }
            // The helper releases held buttons after the local app stalls. That
            // is not a reason to end the route (upstream only logs it).
            "letGo" => {}
            // A restarted helper has no capture or armed return left. Any
            // active route must be released so both sides agree.
            "ready" => {
                if self.route.is_some() {
                    self.home(true, None)?;
                    self.status("键鼠助手已重新启动，已收回控制");
                }
            }
            "hotkey" if self.mode() != Mode::Home => self.home(true, None)?,
            // A native return can arrive just after a remote release. It must
            // never be interpreted as a new request to leave this desktop.
            "hotkey" if m["local"] != true && m["wasCapturing"] != true => {
                if self.can_drive() {
                    match self.settings.hotkey_switch {
                        1 if self.settings.enabled && self.peer.mouse => {
                            self.start_drive(true, None)?
                        }
                        2 if self.settings.keyboard && self.peer.keyboard => {
                            self.start_drive(false, None)?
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

    fn can_drive(&self) -> bool {
        self.ready()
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
        let margin = f64::from(self.settings.corner_percent) / 100.;
        let allowed = self.can_drive()
            && self.settings.enabled
            && self.peer.mouse
            && !self.excluded()
            && offset(m).is_some_and(|v| (margin..=1. - margin).contains(&v))
            && self.monitors.zones(self.settings.layout()).as_deref() != Some("none");
        if !allowed || (m.get("drag").is_some() && !self.drag_files) {
            // Both helpers grab the pointer BEFORE reporting an edge.
            if self.mode() == Mode::Driving {
                return self.home(true, None);
            }
            return self.native(json!({"cmd":"capture", "on":false}));
        }
        self.start_drive(true, Some(m))
    }

    fn start_drive(&mut self, mouse: bool, edge: Option<&Value>) -> Result<()> {
        let layout = self.settings.layout();
        let keyboard = self.settings.keyboard && self.peer.keyboard;
        let modifiers = mouse && keyboard && self.ordinary_desktop();
        self.local_route += 1;
        let id = self.local_route;
        let mut take = json!({
            "t":"kvm.take", "route":id, "mouse":mouse, "keyboard":keyboard, "os":super::OS,
            "heartbeat":true, "crossingModifierV1":modifiers,
        });
        if let Some(m) = edge {
            take["side"] = json!(layout.reverse().side);
            take["offset"] = json!(self.monitors.to_peer(layout, offset(m).unwrap_or(0.5)));
            take["along"] = json!(layout.along);
            if modifiers {
                take["crossingFlags"] = json!(bits(&m["crossingFlags"]));
            }
        }
        let paths = edge.map(local_paths).unwrap_or_default();
        let mut route = Route::new(Mode::Driving, id, layout, keyboard);
        route.mouse = mouse;
        route.modifiers = modifiers;
        self.route_features(&mut route);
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
        if edge.is_none() || (cfg!(windows) && !self.ordinary_desktop()) {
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
        if r.keyboard && m["keyboard"] == false {
            // Native edge capture cannot drop just its keyboard mid-route.
            self.home(true, None)?;
            self.peer.keyboard = false;
            self.configure()?;
            self.status("对端仅允许鼠标，请再次跨屏");
            return Ok(());
        }
        r.pending = false;
        r.last_rx = Instant::now();
        r.heartbeat = m["heartbeat"] == true;
        r.modifiers &= m["crossingModifierV1"] == true;
        r.queue_motion()?;
        let queued = std::mem::take(&mut r.queued);
        let id = r.id;
        if r.modifiers {
            self.native(json!({"cmd":"crossingWatch"}))?;
        }
        for mut event in queued {
            event["route"] = json!(id);
            self.send(event)?;
        }
        Ok(())
    }

    fn take(&mut self, id: u64, m: &Value) -> Result<()> {
        if id <= self.peer_route {
            return Ok(());
        }
        self.peer_route = id;
        let mouse = m["mouse"] != false;
        let keyboard = self.settings.keyboard && self.peer.keyboard && m["keyboard"] != false;
        let permitted = self.ready()
            && self.settings.driven
            && self.peer.linked
            && self.peer.drive
            && (!mouse || (self.settings.enabled && self.peer.mouse))
            && (mouse || keyboard)
            && m.get("portal").is_none();
        if !permitted || self.mode() == Mode::Driving {
            let reason = if permitted { "busy" } else { "not_allowed" };
            return self.send(json!({"t":"kvm.refuse", "route":id, "why":reason}));
        }
        if self.mode() == Mode::Driven {
            self.home(false, None)?;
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
        if mouse && self.monitors.zones(layout).as_deref() == Some("none") {
            return self.send(json!({"t":"kvm.refuse", "route":id, "why":"not_allowed"}));
        }
        let mut route = Route::new(Mode::Driven, id, layout, keyboard);
        route.mouse = mouse;
        self.route_features(&mut route);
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
            if m.get("side").is_none() && m.get("offset").is_none() {
                self.native(json!({"cmd":"place", "center":true}))?;
            } else {
                let point = self.monitors.land(layout, offset(m).unwrap_or(0.5));
                self.native(json!({"cmd":"place", "side":layout.side, "offset":point}))?;
            }
            self.arm_return()?;
        }
        self.refresh_keyboard()?;
        self.send(json!({
            "t":"kvm.accept", "route":id, "keyboard":keyboard,
            "crossingModifierV1":modifiers, "heartbeat":m["heartbeat"] == true
        }))?;
        self.drag_event(Event::Mode(Mode::Driven))?;
        if mouse {
            self.expect_drag(m)?;
            if let Some(route) = &mut self.route {
                route.holding_drag = self.incoming_drag.is_some();
            }
        }
        Ok(())
    }

    pub(super) fn arm_return(&mut self) -> Result<()> {
        let Some(r) = &self.route else { return Ok(()) };
        if r.mode != Mode::Driven || !r.mouse {
            return Ok(());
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
        let Some(route) = self.route.as_mut().filter(|r| r.mode == Mode::Driven) else {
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
                route.motion.add(delta, now);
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
            return self.native(json!({"cmd":"crossingFlags", "flags":event["flags"]}));
        }
        if event["t"] == "k.kd" || event["t"] == "k.ku" {
            for command in route.keys.receive(&event, route.swap)? {
                self.native(command)?;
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
            if let Some(point) = point {
                capture["side"] = json!(r.layout.side);
                capture["offset"] = json!(self.monitors.land(r.layout, point));
            }
            if tell_peer {
                self.local_route += 1;
            }
            json!({"t":"kvm.release", "route":self.local_route})
        } else {
            let mut home = json!({"t":"kvm.home", "route":r.id});
            if let Some(point) = point {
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
        if let Some(command) = r.keys.restore() {
            result = result.and(self.native(command));
        }
        if tell_peer {
            result = result.and(self.send(message));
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
            json!({"t":kind, "flags":flags})
        }
        "k.kd" | "k.ku" if route.keyboard => {
            // A late lock snapshot must never undo a real key press.
            route.locks_until = None;
            let event = route.keys.checked(m, route.mode == Mode::Driving)?;
            if kind == "k.ku" && keyboard::switch_key(event["code"].as_str()?) {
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
