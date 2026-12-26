//! One-way Android companion. Only the local input worker can start a route.
//! The paired tablet supplies display metrics and its accessibility status,
//! never a desktop command. The session's real ping/pong remains the watchdog.
mod keys;
mod policy;
#[cfg(test)]
mod tests;

use flume::{Receiver, Sender};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use twindesk_core::crossing::Side;

const FRAME: Duration = Duration::from_millis(16);
const SCROLL: Duration = Duration::from_millis(60);
// InputService stores the full drag path until button-up. Bound its memory
// even if a button is held for minutes. Up supplies the final coordinate.
const MAX_DRAG_SAMPLES: usize = 512;
type Sent = Result<(), ()>;

fn send(channel: &Sender<Value>, message: Value) -> Sent {
    channel
        .send_timeout(message, Duration::from_millis(30))
        .map_err(|_| ())
}

#[derive(Clone, Copy, PartialEq)]
struct Screen {
    w: u32,
    h: u32,
    rotation: u64,
    scale: f64,
}

impl Screen {
    fn read(display: &Value) -> Option<Self> {
        let size = |k: &str| {
            display[k]
                .as_u64()
                .filter(|n| (2..=32768).contains(n))
                .map(|n| n as u32)
        };
        let dpi = display["dpi"].as_f64().unwrap_or(160.);
        Some(Self {
            w: size("w")?,
            h: size("h")?,
            rotation: display["rot"].as_u64().unwrap_or_default(),
            scale: (dpi / 160.).clamp(1., 3.5),
        })
    }
}

struct Route {
    id: u64,
    mouse: bool,
    keyboard: bool,
    keys: keys::Keys,
    side: Side,
    screen: Screen,
    x: f64,
    y: f64,
    push: f64,
    down: bool,
    samples: usize,
    dirty: bool,
    frame_at: Instant,
    scroll: [f64; 2],
    scroll_at: Option<Instant>,
}

impl Route {
    fn start(id: u64, event: &Value, screen: Screen, fallback: Side) -> Self {
        let side = serde_json::from_value(event["side"].clone()).unwrap_or(fallback);
        let along = event["offset"].as_f64().unwrap_or(0.5).clamp(0., 1.);
        // Manual Take starts at the center. On edge entry, Android draws
        // the arrow below and to the right of the tip. Keep it visible.
        let w = f64::from(screen.w - 1);
        let h = f64::from(screen.h - 1);
        let inset = (12. * screen.scale).min(w.min(h) / 2.);
        let (x, y) = match side {
            _ if event.get("side").is_none() => (w / 2., h / 2.),
            Side::Left => (0., h * along),
            Side::Right => (w - inset, h * along),
            Side::Top => (w * along, 0.),
            Side::Bottom => (w * along, h - inset),
        };
        Self {
            id,
            mouse: event["mouse"] != false,
            keyboard: event["keyboard"] == true,
            keys: keys::Keys::new(event["crossingFlags"].as_u64().unwrap_or_default()),
            side,
            screen,
            x,
            y,
            push: 0.,
            down: false,
            samples: 0,
            dirty: false,
            frame_at: Instant::now(),
            scroll: [0.; 2],
            scroll_at: None,
        }
    }

    fn point(&self) -> (u32, u32) {
        (self.x.round() as u32, self.y.round() as u32)
    }

    fn pointer(&mut self, out: &Sender<Value>) -> Sent {
        let (x, y) = self.point();
        self.dirty = false;
        self.frame_at = Instant::now() + FRAME;
        send(out, json!({"t":"phone.pointer","on":true,"x":x,"y":y}))
    }

    fn flush_scroll(&mut self, out: &Sender<Value>) -> Sent {
        if self.scroll_at.take().is_some() {
            let [h, v] = std::mem::take(&mut self.scroll);
            if h != 0. || v != 0. {
                let (x, y) = self.point();
                send(out, json!({"t":"phone.in","a":"s","x":x,"y":y,"h":h,"v":v}))?;
            }
        }
        Ok(())
    }

    fn tick(&mut self, out: &Sender<Value>) -> Sent {
        let now = Instant::now();
        if self.dirty && now >= self.frame_at {
            // Replace stale hover positions in place during congestion.
            // Clicks, releases, keys and the last point stay ordered.
            if out.len() >= 8 {
                self.frame_at = now + FRAME;
            } else {
                self.pointer(out)?;
            }
            if !self.dirty && self.down && self.samples < MAX_DRAG_SAMPLES {
                self.samples += 1;
                let (x, y) = self.point();
                send(out, json!({"t":"phone.in","a":"m","x":x,"y":y}))?;
            }
        }
        if self.scroll_at.is_some_and(|t| now >= t) {
            self.flush_scroll(out)?;
        }
        Ok(())
    }

    // Return only across the entry edge. A swipe can reach an edge without
    // releasing the pointer. Do not fabricate a tap on cancellation.
    fn move_by(&mut self, dx: f64, dy: f64) -> Option<f64> {
        let w = f64::from(self.screen.w - 1);
        let h = f64::from(self.screen.h - 1);
        let nx = self.x + dx * self.screen.scale;
        let ny = self.y + dy * self.screen.scale;
        self.x = nx.clamp(0., w);
        self.y = ny.clamp(0., h);
        self.dirty = true;
        let (outward, offset) = match self.side {
            Side::Left => (-nx, self.y / h),
            Side::Right => (nx - w, self.y / h),
            Side::Top => (-ny, self.x / w),
            Side::Bottom => (ny - h, self.x / w),
        };
        self.push = if outward > 0. && !self.down {
            self.push + outward
        } else {
            0.
        };
        (self.push > 12.).then_some(offset)
    }

    fn event(
        &mut self,
        m: &Value,
        out: &Sender<Value>,
        policy: &policy::Policy,
    ) -> Result<Option<f64>, ()> {
        let t = m["t"].as_str().unwrap_or_default();
        let dx = m["dx"].as_f64().unwrap_or(0.);
        let dy = m["dy"].as_f64().unwrap_or(0.);
        if t != "k.wh" {
            self.flush_scroll(out)?;
        }
        let key =
            |k: u32, meta: u32| send(out, json!({"t":"phone.in","a":"k","k":k,"m":meta,"d":1}));
        match t {
            "k.mm" if self.mouse => {
                return Ok(self.move_by(dx * policy.speed(), dy * policy.speed()));
            }
            "k.md" | "k.mu" if self.mouse => {
                if self.dirty {
                    self.pointer(out)?;
                }
                let down = t == "k.md";
                match m["b"].as_u64() {
                    Some(0) if self.down != down => {
                        self.down = down;
                        self.samples = 0;
                        self.push = 0.;
                        let (x, y) = self.point();
                        let a = if down { "d" } else { "u" };
                        send(out, json!({"t":"phone.in","a":a,"x":x,"y":y}))?;
                    }
                    Some(1 | 3) if down => key(4, 0)?,
                    Some(2) if down => key(3, 0)?,
                    _ => {}
                }
            }
            "k.wh" if self.mouse && !self.down => {
                let units = policy.scroll_sign() * if m["mode"] == "line" { 1. } else { 40. };
                self.scroll[0] = (self.scroll[0] - dx / units).clamp(-16., 16.);
                self.scroll[1] = (self.scroll[1] - dy / units).clamp(-16., 16.);
                self.scroll_at
                    .get_or_insert_with(|| Instant::now() + SCROLL);
            }
            "k.kd" | "k.ku" if self.keyboard => {
                if let Some((code, meta)) = self.keys.press(m) {
                    key(code, meta)?;
                }
            }
            "k.mod" if self.keyboard => {
                self.keys.reconcile(m["flags"].as_u64().unwrap_or_default())
            }
            "kvm.caps" if self.keyboard => self.keys.caps = m["on"] == true,
            _ => {}
        }
        Ok(None)
    }
}

struct Adapter {
    to_input: Sender<Value>,
    outgoing: Sender<Value>,
    screen: Option<Screen>,
    policy: policy::Policy,
    drive: bool,
    entry: Side,
    last_route: u64,
    route: Option<Route>,
}

impl Adapter {
    fn close(&mut self, home: bool, offset: Option<f64>) -> Sent {
        if let Some(route) = self.route.take() {
            if home {
                let mut m = json!({"t":"kvm.home","route":route.id});
                if let Some(point) = offset {
                    m["offset"] = point.into();
                }
                send(&self.to_input, m)?;
            }
            if route.mouse {
                send(&self.outgoing, json!({"t":"phone.pointer","on":false}))?;
            }
        }
        Ok(())
    }

    fn policy(&self) -> Sent {
        let reason = self.policy.reason(self.screen.is_some());
        let ready = reason == "ready";
        send(
            &self.to_input,
            json!({"t":"kvm.policy","os":"android","drive":false,"driven":ready,
            "keyboard":ready && self.policy.keyboard(),"mouse":ready,"bleInputV2":false,
            "tabletReason":reason,"tabletKeyboardReported":self.policy.keyboard_reported()}),
        )
    }

    fn phone(&mut self, m: Value) -> Sent {
        match m["t"].as_str() {
            Some("phone.info") => {
                let screen = Screen::read(&m["display"]);
                if screen == self.screen {
                    return Ok(());
                }
                self.close(true, None)?;
                self.screen = screen;
                if let Some(s) = screen {
                    send(
                        &self.to_input,
                        json!({"t":"kvm.displays","displays":[{"id":"tablet","primary":true,
                        "x":0,"y":0,"w":s.w,"h":s.h}]}),
                    )?;
                }
            }
            Some("phone.input") => {
                if self.policy.input(&m) {
                    send(
                        &self.outgoing,
                        json!({"t":"phone.input.ask","tabletPolicy":true,"checkOnly":true}),
                    )?;
                }
            }
            Some("pair.sync" | "kvm.link") if self.policy.change(&m) => {}
            _ => return Ok(()),
        }
        if self.route.as_ref().is_some_and(|r| {
            self.policy.reason(self.screen.is_some()) != "ready"
                || r.keyboard && !self.policy.keyboard()
        }) {
            self.close(true, None)?;
        }
        self.policy()
    }

    // Only this local worker can generate the feedback used by the reverse
    // route. Do not reflect a tablet-supplied command to the input worker.
    fn feedback(&self, m: Value) -> Sent {
        send(&self.to_input, json!({"t":"local.tablet.input","m":m}))
    }

    fn local(&mut self, m: Value) -> Sent {
        let id = m["route"].as_u64().unwrap_or_default();
        match m["t"].as_str() {
            Some("kvm.layout") => {
                let Ok(side) = serde_json::from_value::<Side>(m["pcSide"].clone()) else {
                    return Ok(());
                };
                self.entry = match side {
                    Side::Left => Side::Right,
                    Side::Right => Side::Left,
                    Side::Top => Side::Bottom,
                    Side::Bottom => Side::Top,
                };
                send(&self.outgoing, json!({"t":"kvm.layout","pcSide":side}))?;
            }
            Some("kvm.policy") => {
                let previously = self.drive;
                self.drive = m["drive"] == true;
                if !self.drive {
                    self.close(true, None)?;
                } else if !previously
                    && self.policy.reason(self.screen.is_some()) == "accessibility"
                {
                    send(
                        &self.outgoing,
                        json!({"t":"phone.input.ask","tabletPolicy":true}),
                    )?;
                }
                self.feedback(m)?;
            }
            Some("kvm.accept" | "kvm.refuse" | "kvm.home") => self.feedback(m)?,
            Some("kvm.take") if id > self.last_route => {
                self.last_route = id;
                let Some(screen) = self.screen.filter(|_| {
                    self.drive
                        && self.policy.reason(true) == "ready"
                        && self.route.is_none()
                        && (m["mouse"] != false
                            || (self.policy.keyboard() && m["keyboard"] == true))
                }) else {
                    return send(
                        &self.to_input,
                        json!({"t":"kvm.refuse","route":id,"why":"not_allowed"}),
                    );
                };
                let mut route = Route::start(id, &m, screen, self.entry);
                route.keyboard &= self.policy.keyboard();
                if route.mouse {
                    route.pointer(&self.outgoing)?;
                }
                let keyboard = route.keyboard;
                self.route = Some(route);
                send(
                    &self.to_input,
                    json!({"t":"kvm.accept","route":id,"keyboard":keyboard,
                           "crossingModifierV1":m["crossingModifierV1"] == true,"heartbeat":false}),
                )?;
            }
            // Worker::home increments the route sequence on explicit release.
            Some("kvm.release") if id >= self.last_route => {
                self.last_route = id;
                self.close(false, None)?
            }
            Some(t) if t.starts_with("k.") || t == "kvm.caps" => {
                if let Some(r) = self.route.as_mut().filter(|r| r.id == id)
                    && let Some(offset) = r.event(&m, &self.outgoing, &self.policy)?
                {
                    self.close(true, Some(offset))?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn serve(&mut self, from_input: Receiver<Value>, incoming: Receiver<Value>) -> Sent {
        enum Next {
            Local(Value),
            Tablet(Value),
            Stop,
        }
        self.policy()?;
        while !from_input.is_disconnected()
            && !incoming.is_disconnected()
            && !self.to_input.is_disconnected()
            && !self.outgoing.is_disconnected()
        {
            let mut wait = Duration::from_millis(200);
            if let Some(r) = &mut self.route {
                r.tick(&self.outgoing)?;
                if r.dirty {
                    wait = wait.min(r.frame_at.saturating_duration_since(Instant::now()));
                }
                if let Some(at) = r.scroll_at {
                    wait = wait.min(at.saturating_duration_since(Instant::now()));
                }
            }
            let event = flume::Selector::new()
                .recv(&incoming, |r| r.map(Next::Tablet).unwrap_or(Next::Stop))
                .recv(&from_input, |r| r.map(Next::Local).unwrap_or(Next::Stop))
                .wait_timeout(wait);
            match event {
                Ok(Next::Local(m)) => self.local(m)?,
                Ok(Next::Tablet(m)) => self.phone(m)?,
                Ok(Next::Stop) => break,
                Err(_) => {}
            }
        }
        Ok(())
    }
}

pub(super) fn run(
    from_input: Receiver<Value>,
    to_input: Sender<Value>,
    outgoing: Sender<Value>,
    incoming: Receiver<Value>,
) {
    let mut adapter = Adapter {
        to_input,
        outgoing,
        screen: None,
        policy: policy::Policy::default(),
        drive: false,
        entry: Side::Left,
        last_route: 0,
        route: None,
    };
    let _ = adapter.serve(from_input, incoming);
    let _ = adapter.close(false, None);
}
