//! Route ownership and the ordered relative-input stream. A native edge has
//! already captured locally. Buffer until the peer accepts, then send in order.
use super::{Event, Mode, Peer, Worker, drag::local_paths, geometry::Layout, keyboard::Keys};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

const ACCEPT: Duration = Duration::from_secs(1);
const SILENCE: Duration = Duration::from_secs(2);
const BEAT: Duration = Duration::from_millis(400);
const MOVE_INTERVAL: Duration = Duration::from_millis(2);

pub(super) struct Route {
    pub mode: Mode,
    id: u64,
    layout: Layout,
    mouse: bool,
    keyboard: bool,
    keys: Keys,
    locks_until: Option<Instant>,
    swap: bool,
    modifiers: bool,
    heartbeat: bool,
    pending: bool,
    last_rx: Instant,
    next_beat: Instant,
    flush_at: Option<Instant>,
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
            swap: false,
            locks_until: keyboard.then_some(now + Duration::from_secs(3)),
            modifiers: false,
            heartbeat: false,
            pending: mode == Mode::Driving,
            last_rx: now,
            next_beat: now,
            flush_at: None,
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
        if let Some(flush) = self.flush_at {
            deadline = deadline.min(flush);
        }
        deadline.saturating_duration_since(now)
    }

    fn timeout(&self) -> Duration {
        if self.pending { ACCEPT } else { SILENCE }
    }

    fn layout_request(&self) -> String {
        format!("layout:{:?}:{}", self.mode, self.id)
    }

    fn enqueue(&mut self, mut event: Value) -> Result<()> {
        let moving = event["t"] == "k.mm";
        if moving && let Some(last) = self.queued.last_mut().filter(|m| m["t"] == "k.mm") {
            // Only consecutive moves combine. A click or key is a fence.
            for axis in ["dx", "dy"] {
                last[axis] = json!(
                    (last[axis].as_f64().unwrap_or(0.) + event[axis].as_f64().unwrap_or(0.))
                        .clamp(-65536., 65536.)
                );
            }
            return Ok(());
        }
        ensure!(self.queued.len() < 128, "等待对端确认时键鼠输入过多");
        event["route"] = json!(self.id);
        self.queued.push(event);
        if self.mode == Mode::Driving && !self.pending {
            self.flush_at = Some(if moving {
                Instant::now() + MOVE_INTERVAL
            } else {
                Instant::now()
            });
        }
        Ok(())
    }

    pub(super) fn discard_drag_input(&mut self) {
        self.queued.clear();
    }
}

impl Worker {
    fn refresh_keyboard(&self) -> Result<()> {
        if let Some(route) = &self.route
            && route.keyboard
        {
            if route.mode == Mode::Driving {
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
            route.keys.set_layout(&message["layout"]);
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
            route.enqueue(locks)?;
        }
        Ok(())
    }

    fn locks(&mut self, m: &Value) -> Result<()> {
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

    pub(super) fn tick_route(&mut self) -> Result<()> {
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
        if self
            .route
            .as_ref()
            .and_then(|r| r.flush_at)
            .is_some_and(|t| now >= t)
        {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        let Some(route) = &mut self.route else {
            return Ok(());
        };
        route.flush_at = None;
        let queued = std::mem::take(&mut route.queued);
        for event in queued {
            self.send(event)?;
        }
        Ok(())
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
            "kvm.caps" if current || legacy => self.locks(m)?,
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
            peer.keyboard = m["keyboard"] == true;
            peer.swap = swap(m, peer);
        }
        if peer != self.peer {
            if self.route.as_ref().is_some_and(|r| {
                !peer.linked
                    || (r.mode == Mode::Driving && !peer.driven)
                    || (r.mode == Mode::Driven && !peer.drive)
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
                    r.enqueue(event)?;
                    if released && r.held_drag.take().is_some() {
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
            "adminWindow" | "letGo" if self.mode() == Mode::Driven => {
                self.home(true, None)?;
                self.status("当前窗口无法接收远程输入，已停止控制");
            }
            "hotkey" => self.home(true, None)?,
            "captureEnded" | "shake" if self.mode() == Mode::Driving => {
                self.home(true, None)?;
                if m["reason"] == "deadman" {
                    self.status("键鼠助手超时，已自动收回控制");
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn edge(&mut self, m: &Value) -> Result<()> {
        let layout = self.settings.layout();
        let allowed = self.ready()
            && self.settings.drive
            && self.peer.linked
            && self.peer.driven
            && self
                .helper
                .as_ref()
                .is_some_and(|h| h.configuring.is_none())
            && self.mode() == Mode::Home
            && self.monitors.zones(layout).as_deref() != Some("none");
        if !allowed || offset(m).is_none() || (m.get("drag").is_some() && !self.drag_files) {
            // Both helpers grab the pointer BEFORE reporting an edge.
            if self.mode() == Mode::Driving {
                return self.home(true, None);
            }
            return self.native(json!({"cmd":"capture", "on":false}));
        }
        let keyboard = self.settings.keyboard && self.peer.keyboard;
        self.local_route += 1;
        let id = self.local_route;
        let point = self.monitors.to_peer(layout, offset(m).unwrap_or(0.5));
        let mut take = json!({
            "t":"kvm.take", "route":id, "mouse":true, "keyboard":keyboard, "os":super::OS,
            "side":layout.reverse().side, "offset":point, "along":layout.along,
            "heartbeat":true, "crossingModifierV1":keyboard,
            "crossingFlags":if keyboard { bits(&m["crossingFlags"]) } else { 0 },
        });
        let paths = local_paths(m);
        let mut route = Route::new(Mode::Driving, id, layout, keyboard);
        let drag = (!paths.is_empty()).then(|| uuid::Uuid::new_v4().to_string());
        if let Some(tag) = &drag {
            take["drag"] = json!({"count":paths.len(), "id":tag});
            route.held_drag = Some((tag.clone(), paths.clone()));
        }
        self.clear_drag()?;
        self.route = Some(route);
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
        r.modifiers = r.keyboard && m["crossingModifierV1"] == true;
        if r.modifiers {
            self.native(json!({"cmd":"crossingWatch"}))?;
        }
        self.flush()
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
        route.swap = self.settings.swap_ctrl_cmd && swap(m, self.peer);
        route.heartbeat = m["heartbeat"] == true;
        let modifiers = keyboard && m["crossingModifierV1"] == true;
        route.modifiers = modifiers;
        self.route = Some(route);
        self.native(json!({"cmd":"releaseAll"}))?;
        self.native(json!({"cmd":"emergencyActive", "on":true}))?;
        self.native(json!({"cmd":"crossingFlags", "flags":if modifiers { bits(&m["crossingFlags"]) } else { 0 }}))?;
        if mouse {
            let point = self.monitors.land(layout, offset(m).unwrap_or(0.5));
            self.native(json!({"cmd":"place", "side":layout.side, "offset":point}))?;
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
        if self
            .incoming_drag
            .as_ref()
            .is_some_and(|d| d.waiting.is_some())
        {
            // A fast button-up may beat the manifest, or the Mac panel's
            // mouseDown. Keep it behind the moves that chose the drop target.
            return route.enqueue(event);
        }
        self.inject_event(event)
    }

    pub(super) fn flush_drag(&mut self) -> Result<()> {
        if let Some(route) = self.route.as_mut().filter(|r| r.mode == Mode::Driven) {
            for event in std::mem::take(&mut route.queued) {
                self.inject_event(event)?;
            }
        }
        Ok(())
    }

    fn inject_event(&mut self, mut event: Value) -> Result<()> {
        let Some(route) = self.route.as_mut() else {
            return Ok(());
        };
        if event["t"] == "k.mm" || event["t"] == "k.wh" {
            let wheel = event["t"] == "k.wh";
            let lines = event["mode"] == "line";
            if wheel && lines != route.wheel_lines {
                route.wheel = [0.; 2];
                route.wheel_lines = lines;
            }
            let speed = if wheel {
                self.settings.scroll_speed
            } else {
                self.settings.speed
            };
            let factor = f64::from(speed) / 100.
                * if wheel && self.settings.reverse_scroll {
                    -1.
                } else {
                    1.
                };
            for (i, key) in ["dx", "dy"].iter().enumerate() {
                let mut delta = event[*key].as_f64().unwrap_or_default() * factor;
                // The macOS injector consumes whole wheel units; Windows
                // accumulates sub-notch deltas inside its native injector.
                if cfg!(target_os = "macos") && wheel {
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
        result = result.and(self.native(capture));
        for command in [
            json!({"cmd":"armReturn", "on":false}),
            json!({"cmd":"releaseAll"}),
            json!({"cmd":"emergencyActive", "on":false}),
        ] {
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
        "k.mm" | "k.wh" if route.mouse => {
            let delta = |key: &str| {
                m[key]
                    .as_f64()
                    .filter(|v| v.is_finite() && v.abs() <= 65536.)
            };
            let (dx, dy) = (delta("dx")?, delta("dy")?);
            if kind == "k.wh" {
                let mode = if m["mode"] == "line" { "line" } else { "pixel" };
                json!({"t":kind, "dx":dx, "dy":dy, "mode":mode})
            } else {
                json!({"t":kind, "dx":dx, "dy":dy})
            }
        }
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
            route
                .keys
                .event(m, route.mode == Mode::Driven, route.swap)?
        }
        _ => return None,
    };
    Some(event)
}
