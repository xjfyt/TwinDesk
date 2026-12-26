//! One ordered input stream per authenticated desktop connection.
//! Drop all command senders on disconnect, even if queued input remains.
mod bluetooth;
mod controls;
mod drag;
mod edge_target;
mod focus;
pub use edge_target::{EdgeHit, Handoff};
mod foreground;
#[cfg(windows)]
mod gamepad;
mod geometry;
mod gesture;
mod keyboard;
mod motion;
mod native;
mod passthrough;
pub mod professional;
mod route;
#[cfg(target_os = "macos")]
pub mod touch_id;

use anyhow::{Context, Result, bail};
pub use bluetooth::Bluetooth;
pub use controls::{Controls, InputAction, ReportedInput};
use flume::{Receiver, Sender};
pub use geometry::publish_wayland_displays;
use geometry::{Layout, Monitors};
use native::Helper;
pub use passthrough::DirectPad;
use route::Route;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use twindesk_core::{Mode, crossing::Side};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub keyboard: bool,
    pub gestures: bool,
    pub input_source: bool,
    pub drive: bool,
    pub driven: bool,
    /// Where the peer sits, as seen from this desktop.
    pub side: Side,
    pub along: i32,
    pub resistance_px: u16,
    pub hotkey: &'static str,
    pub speed: u16,
    pub scroll_speed: u16,
    pub reverse_scroll: bool,
    pub swap_ctrl_cmd: bool,
    pub take_back: bool,
    pub stay_fullscreen: bool,
    pub stay_apps: Vec<String>,
    pub corner_percent: u8,
    pub crossing_modifier: &'static str,
    pub dwell_ms: u16,
    pub cooldown_ms: u16,
    pub shake_home: bool,
    pub shake_level: &'static str,
    pub reverse_horizontal: bool,
    /// Double tap at home: 0 return only, 1 pointer, 2 keyboard only.
    pub hotkey_switch: u8,
    pub emergency_keys: String,
    pub modifier_map: [u8; 8],
}

impl Settings {
    fn layout(&self) -> Layout {
        Layout {
            side: self.side,
            along: self.along,
        }
    }

    fn active(&self) -> bool {
        (self.enabled || (self.keyboard && self.hotkey_switch == 2)) && (self.drive || self.driven)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusChange {
    Lend,
    Acquire,
    Visit,
    Release,
}

#[derive(Debug)]
pub enum Command {
    /// The session router waits for the old owner to finish releasing input
    /// before it enables another authenticated connection.
    Focus {
        handoff: Option<Handoff>,
        change: FocusChange,
        done: Sender<bool>,
    },
    #[cfg(windows)]
    Biometric(professional::Biometric),
    /// Only the local runtime can request this after verifying service ownership.
    #[cfg(windows)]
    RefreshService,
    Settings(Settings),
    Local(InputAction),
    Wire(Value),
    /// The local tablet adapter computed this crossing from captured motion.
    /// Never construct this command from a remote kvm.home frame.
    TabletReturn {
        route: u64,
        offset: f64,
    },
    Home,
    DragPolicy(bool),
    ArmTarget(Option<(u64, Side)>, bool, bool),
    ArmDrag {
        wire_id: String,
        command: Value,
    },
    /// Trusted local drag controller only. Network frames belong in `Wire`.
    DragHelper(Value),
}

impl Command {
    // A timeout can fail between dequeue and dispatch. Permissions outlive
    // the old helper, unlike input, take requests and delayed acknowledgements.
    fn survives_expiry_failure(&self) -> bool {
        match self {
            Self::Settings(_)
            | Self::DragPolicy(_)
            | Self::ArmTarget(..)
            | Self::Local(InputAction::Lock(_)) => true,
            Self::Wire(m) => matches!(m["t"].as_str(), Some("kvm.policy" | "kvm.link" | "bye")),
            _ => false,
        }
    }
}

#[derive(Debug)]
pub enum Event {
    Cross(EdgeHit),
    Mode(Mode),
    Controls(Controls),
    Status(String),
    #[cfg(windows)]
    Biometric(Value),
    DragStart(String, Vec<PathBuf>),
    DragDrop,
    DragCancel,
    DragHelper(Value),
}

const OS: &str = if cfg!(target_os = "macos") {
    "mac"
} else if cfg!(windows) {
    "win"
} else {
    "linux"
};
const DISPLAY_INTERVAL: Duration = Duration::from_secs(3);
const QUEUE_WAIT: Duration = Duration::from_millis(10);
const RESTART_MIN: Duration = Duration::from_millis(1000);
const RESTART_MAX: Duration = Duration::from_secs(5);

// Older v1 peers have no policy frame; their take/refuse exchange is authoritative.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Peer {
    linked: bool,
    drive: bool,
    driven: bool,
    mouse: bool,
    keyboard: bool,
    swap: bool,
    portals: bool,
    direct_pad: bool,
    pad_feedback: bool,
    ble_v2: bool,
    ble_available: bool,
}

impl Default for Peer {
    fn default() -> Self {
        Self {
            linked: true,
            drive: true,
            driven: true,
            mouse: true,
            keyboard: true,
            swap: true,
            portals: false,
            direct_pad: false,
            pad_feedback: false,
            ble_v2: false,
            ble_available: true,
        }
    }
}

struct Worker {
    path: Option<PathBuf>,
    #[cfg(windows)]
    professional: bool,
    #[cfg(windows)]
    retry_service: Option<Instant>,
    #[cfg(windows)]
    service_attempts: u8,
    #[cfg(windows)]
    service_ready_since: Option<Instant>,
    settings: Settings,
    events: Sender<Event>,
    outgoing: Sender<Value>,
    helper: Option<Helper>,
    peer: Peer,
    monitors: Monitors,
    controls: Controls,
    portal_capable: bool,
    ble: bluetooth::Lane,
    direct: Option<passthrough::Channel>,
    #[cfg(windows)]
    gamepad: Option<gamepad::Pad>,
    next_display_check: Instant,
    next_app_check: Instant,
    app_excluded: bool,
    local_route: u64,
    peer_route: u64,
    route: Option<Route>,
    emergency: bool,
    secure_desktop: bool,
    drag_files: bool,
    incoming_drag: Option<drag::Incoming>,
    restart_at: Option<Instant>,
    restart_delay: Duration,
    // Drop the native helper before releasing the process-wide slot.
    extra_edge: Option<(u64, Side)>,
    switch_enabled: bool,
    // Bind both split and opposite layouts to the side that was granted.
    through_side: Option<Side>,
    switch_back: Option<edge_target::SwitchBack>,
    pending_edge: Option<(Handoff, Value)>,
    visiting: bool,
    focus: focus::Focus,
}

enum Wake {
    Command(Command),
    Native(Value),
    Closed,
    Exited,
}

/// Blocking worker. The caller owns network I/O, including authentication,
/// ordered delivery of `k.*` / `kvm.*`, and translating disconnection into EOF.
pub fn run(
    helper: PathBuf,
    #[cfg(windows)] professional: bool,
    settings: Settings,
    commands: Receiver<Command>,
    events: Sender<Event>,
    outgoing: Sender<Value>,
) -> Result<()> {
    serve(
        Some(helper),
        #[cfg(windows)]
        professional,
        settings,
        focus::Focus::Independent,
        commands,
        events,
        outgoing,
    )
}

/// Multiple sessions can stay connected. Only the focused one may own input.
pub fn run_with_focus(
    helper: PathBuf,
    #[cfg(windows)] professional: bool,
    settings: Settings,
    focused: bool,
    commands: Receiver<Command>,
    events: Sender<Event>,
    outgoing: Sender<Value>,
) -> Result<()> {
    let initial = focus::Focus::initial(focused);
    if focused && !initial.active() {
        bail!("另一条连接尚未释放键鼠，请稍后重连");
    }
    serve(
        Some(helper),
        #[cfg(windows)]
        professional,
        settings,
        initial,
        commands,
        events,
        outgoing,
    )
}

#[cfg(windows)]
pub fn run_machine(
    mut settings: Settings,
    commands: Receiver<Command>,
    events: Sender<Event>,
    outgoing: Sender<Value>,
) -> Result<()> {
    settings.drive = false;
    settings.gestures = false;
    settings.input_source = false;
    serve(
        None,
        true,
        settings,
        focus::Focus::Independent,
        commands,
        events,
        outgoing,
    )
}

fn serve(
    path: Option<PathBuf>,
    #[cfg(windows)] professional: bool,
    settings: Settings,
    focus: focus::Focus,
    commands: Receiver<Command>,
    events: Sender<Event>,
    outgoing: Sender<Value>,
) -> Result<()> {
    let mut worker = Worker::new(
        path,
        #[cfg(windows)]
        professional,
        settings,
        events,
        outgoing,
    );
    worker.focus = focus;
    let result = worker.listen(&commands);
    worker.stop();
    result
}

impl Worker {
    fn new(
        path: Option<PathBuf>,
        #[cfg(windows)] professional: bool,
        settings: Settings,
        events: Sender<Event>,
        outgoing: Sender<Value>,
    ) -> Self {
        Self {
            path,
            #[cfg(windows)]
            professional,
            #[cfg(windows)]
            retry_service: None,
            #[cfg(windows)]
            service_attempts: 0,
            #[cfg(windows)]
            service_ready_since: None,
            settings,
            events,
            outgoing,
            helper: None,
            peer: Peer::default(),
            monitors: Monitors::default(),
            controls: Controls::default(),
            portal_capable: false,
            ble: bluetooth::Lane::default(),
            direct: None,
            #[cfg(windows)]
            gamepad: None,
            next_display_check: Instant::now(),
            next_app_check: Instant::now(),
            app_excluded: false,
            local_route: 0,
            peer_route: 0,
            route: None,
            emergency: false,
            secure_desktop: false,
            drag_files: false,
            incoming_drag: None,
            restart_at: None,
            restart_delay: RESTART_MIN,
            extra_edge: None,
            switch_enabled: false,
            through_side: None,
            switch_back: None,
            pending_edge: None,
            visiting: false,
            focus: focus::Focus::Independent,
        }
    }

    fn listen(&mut self, commands: &Receiver<Command>) -> Result<()> {
        if self.disconnected(commands) {
            return Ok(());
        }
        self.notify(Event::Mode(Mode::Home));
        self.apply(self.settings.clone())?;
        let mut prefer_native = false;
        while !self.disconnected(commands) {
            if let Err(error) = self.tick(commands) {
                self.failed(error)?;
            }
            let wake = self.next_wake(commands, prefer_native);
            // When both queues stay full, alternate without constructing and
            // parking a selector on every mouse sample. Preserve each FIFO.
            prefer_native = matches!(wake, Some(Wake::Command(_)));
            if self.disconnected(commands) {
                self.preserve_emergency(&wake);
                break;
            }
            // A delayed wake (e.g. after sleep) may carry an already late
            // accept, keepalive or native dragStarted. Expire before dispatch.
            if let Err(error) = self.expire_route().and_then(|()| self.tick_drag()) {
                self.preserve_emergency(&wake);
                self.failed(error)?;
                if !matches!(&wake, Some(Wake::Command(c)) if c.survives_expiry_failure()) {
                    continue;
                }
            }
            let result = match wake {
                None => continue,
                Some(Wake::Closed) => break,
                Some(Wake::Exited) => Err(anyhow::anyhow!("键鼠助手已退出")),
                Some(Wake::Native(message)) => self.native_message(message),
                Some(Wake::Command(command)) => match command {
                    Command::ArmTarget(edge, shortcut, through) => {
                        self.arm_target(edge, shortcut, through)
                    }
                    Command::Focus {
                        change,
                        done,
                        handoff,
                    } => {
                        let result = self.set_focus(change, handoff);
                        let _ = done.try_send(matches!(result, Ok(true)));
                        result.map(|_| ())
                    }
                    Command::Local(_) | Command::ArmDrag { .. } | Command::DragHelper(_)
                        if !self.focus.active() =>
                    {
                        continue;
                    }
                    #[cfg(windows)]
                    Command::RefreshService => {
                        if !self.professional && self.path.is_some() {
                            self.service_attempts = 0;
                            self.retry_service = Some(Instant::now());
                        }
                        self.retry_service_if_idle()
                    }
                    #[cfg(windows)]
                    Command::Biometric(request) => {
                        if self.path.is_some() && self.professional && self.ready() {
                            self.native(request.message())
                        } else {
                            Ok(())
                        }
                    }
                    Command::Settings(next) => self.apply(next),
                    Command::Home if self.direct.is_some() => self.close_direct(true),
                    Command::Home => self.bring_home(),
                    Command::Local(action) => self.local_action(action),
                    Command::Wire(m) if m["t"] == "bye" => break,
                    Command::Wire(m) => self.wire(m),
                    Command::TabletReturn { route, offset } => self.tablet_return(route, offset),
                    Command::DragPolicy(on) => {
                        if self.drag_files == on {
                            continue;
                        }
                        self.drag_files = on;
                        if !on && self.route.as_ref().is_some_and(Route::sending_drag) {
                            self.home(true, None)?;
                        }
                        self.configure()
                    }
                    Command::ArmDrag { wire_id, command } => self.arm_drag(wire_id, command),
                    Command::DragHelper(m) => self.drag_command(m),
                },
            };
            if let Err(error) = result {
                if self.disconnected(commands) {
                    break;
                }
                self.failed(error)?;
            }
        }
        Ok(())
    }

    fn disconnected(&self, commands: &Receiver<Command>) -> bool {
        commands.is_disconnected() || self.outgoing.is_disconnected()
    }

    fn next_wake(&self, commands: &Receiver<Command>, native_first: bool) -> Option<Wake> {
        let Some(helper) = &self.helper else {
            let wait = self.restart_at.map_or(Duration::from_secs(5), |deadline| {
                deadline.saturating_duration_since(Instant::now())
            });
            return match commands.recv_timeout(wait) {
                Ok(c) => Some(Wake::Command(c)),
                Err(flume::RecvTimeoutError::Disconnected) => Some(Wake::Closed),
                Err(flume::RecvTimeoutError::Timeout) => None,
            };
        };
        let native = || helper.messages.try_recv().ok().map(Wake::Native);
        let command = || commands.try_recv().ok().map(Wake::Command);
        let next = if native_first {
            native().or_else(command)
        } else {
            command().or_else(native)
        };
        if next.is_some() {
            return next;
        }
        flume::Selector::new()
            .recv(commands, |c| c.map_or(Wake::Closed, Wake::Command))
            .recv(&helper.messages, |m| m.map_or(Wake::Exited, Wake::Native))
            .wait_timeout(self.next_timeout(helper))
            .ok()
    }

    fn watch_foreground(&self) -> bool {
        self.route.is_none()
            && self.settings.enabled
            && self.settings.drive
            && (!self.settings.stay_apps.is_empty() || self.app_excluded)
    }

    fn next_timeout(&self, helper: &Helper) -> Duration {
        let now = Instant::now();
        let mut timeout = self.route.as_ref().map_or(DISPLAY_INTERVAL, Route::wait);
        if let Some((handoff, _)) = &self.pending_edge {
            timeout = timeout.min(handoff.hit.remaining());
        }
        if self.watch_foreground() {
            timeout = timeout.min(self.next_app_check.saturating_duration_since(now));
        }
        if helper.awaiting_reply() || self.controls.bluetooth != Bluetooth::Off {
            timeout = timeout.min(Duration::from_millis(250));
        }
        if let Some(until) = self.incoming_drag.as_ref().and_then(|d| d.waiting) {
            timeout = timeout.min(until.saturating_duration_since(now));
        }
        if let Some(link) = &self.direct {
            timeout = timeout.min(link.wait());
        }
        #[cfg(windows)]
        if let Some(pad) = &self.gamepad {
            timeout = timeout.min(pad.wait());
        }
        timeout.min(self.next_display_check.saturating_duration_since(now))
    }

    fn notify(&self, event: Event) {
        let _ = self.events.send_timeout(event, QUEUE_WAIT);
    }

    fn status(&self, text: impl Into<String>) {
        self.notify(Event::Status(text.into()));
    }

    fn cancel_handoff(&mut self) {
        if let Some((pending, _)) = self.pending_edge.take() {
            pending.revoke();
        }
        self.switch_back = None;
    }

    fn bring_home(&mut self) -> Result<()> {
        self.cancel_handoff();
        if self.route.is_some() {
            self.home(true, None)?;
            // As in the idle case, fence an edge queued just before Home.
            return self.configure();
        }
        if self.helper.is_some() {
            // A native edge may have grabbed the pointer just before this
            // command, with its event still in transit on stdout. The config
            // acknowledgement fences those stale edges.
            self.cancel_drag()?;
            self.native(json!({"cmd":"capture", "on":false}))?;
            self.native(json!({"cmd":"releaseAll"}))?;
            self.configure()?;
        }
        Ok(())
    }

    fn send(&self, message: Value) -> Result<()> {
        self.outgoing
            .send_timeout(message, QUEUE_WAIT)
            .map_err(|_| anyhow::anyhow!("键鼠发送队列拥堵或连接已断开"))
    }

    fn native(&self, message: Value) -> Result<()> {
        self.helper
            .as_ref()
            .context("键鼠助手未运行")?
            .send(message)
    }

    fn ready(&self) -> bool {
        self.focus.active()
            && !self.secure_desktop
            && !self.emergency
            && self.settings.active()
            && self.helper.as_ref().is_some_and(|helper| helper.ready)
    }

    // The Windows service and the ordinary desktop can use different
    // injectors. Layout selection and its keystroke must go to the same one.
    fn ordinary_desktop(&self) -> bool {
        #[cfg(windows)]
        if self.helper.as_ref().is_some_and(|h| h.via_service) {
            return false;
        }
        !self.secure_desktop
    }

    fn policy(&self) -> Result<()> {
        self.publish_controls();
        // Unlike kvm.link in the JS app, this is advisory. It never switches
        // on the other machine's helper or modifies its persisted preferences.
        self.send(json!({
            "t":"kvm.policy", "os":OS, "drive":self.ready() && self.settings.drive && !self.controls.locked,
            "driven":self.ready() && self.settings.driven && !self.controls.locked, "keyboard":self.settings.keyboard,
            "displayRoutesV1":self.portal_capable,
            "padV1":self.pad_available(),
            "padRumbleV1":cfg!(windows) && self.ordinary_desktop() && self.path.is_some(),
            "bleInputV2":self.can_bluetooth(),
            "mouse":self.settings.enabled,
        }))
    }

    fn apply(&mut self, next: Settings) -> Result<()> {
        // The runtime sends changes only once. Commit them before releasing
        // the old route: a congested pipe can fail and restart the helper.
        let old = std::mem::replace(&mut self.settings, next);
        let active = self.settings.active();
        if !self.focus.active() {
            if !active {
                self.emergency = false;
            }
            return self.policy();
        }
        if self.direct.is_some()
            && (old.drive != self.settings.drive
                || old.driven != self.settings.driven
                || !self.settings.enabled)
        {
            self.close_direct(true)?;
        }
        if active && self.focus.stopped() {
            self.emergency = true;
            self.status("已紧急收回键鼠，请关闭后重新开启共享");
        }
        if !active || self.emergency {
            self.restart_at = None;
            self.restart_delay = RESTART_MIN;
            self.stop();
            if !active {
                self.focus.set_stopped(false);
                self.emergency = false;
            }
            return self.policy();
        }
        let next = &self.settings;
        let changed_layout = old.side != next.side || old.along != next.along;
        let rearm = old.resistance_px != next.resistance_px || old.take_back != next.take_back;
        if self.route.as_ref().is_some_and(|r| {
            old.enabled != next.enabled
                || old.keyboard != next.keyboard
                || old.gestures != next.gestures
                || old.input_source != next.input_source
                || old.hotkey != next.hotkey
                || old.hotkey_switch != next.hotkey_switch
                || old.emergency_keys != next.emergency_keys
                || old.modifier_map != next.modifier_map
                || old.swap_ctrl_cmd != next.swap_ctrl_cmd
                || match r.mode {
                    Mode::Driving => !next.drive || changed_layout,
                    Mode::Driven => !next.driven,
                    Mode::Home => false,
                }
        }) {
            self.home(true, None)?;
        }
        self.app_excluded = self.excluded();
        let starting = self.helper.is_none();
        if starting {
            let started = match &self.path {
                Some(path) => Helper::start(path),
                #[cfg(windows)]
                None => Helper::machine(),
                #[cfg(not(windows))]
                None => bail!("缺少本机助手"),
            };
            match started {
                Ok(helper) => {
                    self.helper = Some(helper);
                    self.restart_at = None;
                }
                Err(error) => return self.failed(error),
            }
            #[cfg(windows)]
            if self.professional
                && self.path.is_some()
                && let Some(helper) = &mut self.helper
            {
                if let Err(error) = helper.attach_service() {
                    self.stop();
                    self.defer_service(false);
                    self.policy()?;
                    self.apply(self.settings.clone())?;
                    self.status(format!("登录与 UAC 服务不可用，已退回普通模式：{error}"));
                    return Ok(());
                }
                self.status("正在连接 Windows 登录与 UAC 服务…");
            }
            self.next_display_check = Instant::now();
            if self.path.is_some() && self.ordinary_desktop() && !cfg!(target_os = "linux") {
                self.native(json!({"cmd":"portalCapabilities","id":"portals"}))?;
            }
        }
        if starting || changed_layout {
            self.send(
                json!({"t":"kvm.layout", "pcSide":self.settings.side, "along":self.settings.along}),
            )?;
        }
        self.configure()?;
        if rearm {
            self.arm_return()?;
        }
        if !starting {
            self.policy()?;
        }
        Ok(())
    }

    fn excluded(&self) -> bool {
        self.settings.enabled
            && self.settings.drive
            && foreground::excluded(&self.settings.stay_apps)
    }

    fn configure(&mut self) -> Result<()> {
        let mut portals = self.portal_rules();
        portals.extend(self.target_rules());
        let custom = self.custom_layout();
        let split = self.split_edge();
        let pad = self.using_gamepad() || self.controls.direct.exclusive();
        let keyboard = self.settings.keyboard && self.peer.keyboard;
        let gestures = self.settings.gestures && keyboard && self.ordinary_desktop();
        let Some(helper) = &mut self.helper else {
            return Ok(());
        };
        let layout = self.settings.layout();
        let drive = self.settings.enabled
            && !self.visiting
            && !pad
            && self.settings.drive
            && !self.app_excluded
            && self.peer.linked
            && self.peer.driven
            && self.peer.mouse
            && !self.secure_desktop
            && !self.emergency
            && !self.controls.locked;
        helper.configure(json!({
            "cmd":"kvmConfig", "side":layout.side,
            "zones":if custom { Some("none".to_string()) } else { self.monitors.outbound(layout, self.settings.corner_percent, split) },
            "portals": portals,
            "driveOther":drive, "keyboard":keyboard,
            "hotkey":self.settings.hotkey, "emergencyKeys":self.settings.emergency_keys,
            "resistancePx":self.settings.resistance_px, "deadmanMs":1500, "doubleTapMs":400,
            "cooldownMs":self.settings.cooldown_ms, "dwellMs":self.settings.dwell_ms,
            "takeBack":self.settings.take_back, "gestures":gestures, "shake":self.settings.shake_level,
            "stayFullscreen":self.settings.stay_fullscreen,
            "crossingModifier":self.settings.crossing_modifier,
            "dragFiles":self.drag_files && self.settings.enabled && !self.controls.locked
                && !self.visiting && !custom && !pad,
        }))
    }

    fn display_change(&mut self, displays: Value) -> Result<()> {
        if let Some(mut message) = self.monitors.update_local(displays) {
            self.controls.local_epoch += 1;
            message["displayEpoch"] = json!(self.controls.local_epoch);
            self.reset_layout()?;
            self.send(message)?;
            self.configure()?;
            self.arm_return()?;
        }
        Ok(())
    }

    fn tick(&mut self, commands: &Receiver<Command>) -> Result<()> {
        if !self.focus.active() {
            return Ok(());
        }
        #[cfg(windows)]
        if self.retry_service.is_some() {
            self.retry_service_if_idle()?;
        }
        self.tick_bluetooth()?;
        if self.direct.is_some() {
            self.tick_direct()?;
        }
        if self.helper.is_none()
            && self.path.is_some()
            && self.settings.active()
            && !self.emergency
            && self.restart_at.is_some_and(|at| Instant::now() >= at)
        {
            // The helper is supervised here as the upstream app does: a crash,
            // timeout or failed spawn never disables input until reconnect.
            self.restart_at = None;
            let settings = self.settings.clone();
            self.apply(settings)?;
        }
        let Some(helper) = &self.helper else {
            return Ok(());
        };
        helper.check()?;
        if self.watch_foreground() && Instant::now() >= self.next_app_check {
            self.next_app_check = Instant::now() + Duration::from_millis(250);
            let excluded = self.excluded();
            if excluded != self.app_excluded {
                self.app_excluded = excluded;
                self.configure()?;
            }
        }
        if Instant::now() >= self.next_display_check {
            self.next_display_check = Instant::now() + DISPLAY_INTERVAL;
            if cfg!(target_os = "linux")
                && let Some((list, displays)) = geometry::changed_wayland(&self.monitors.advertised)
            {
                self.native(json!({"cmd":"screens","list":list}))?;
                self.display_change(displays)?;
            }
            #[cfg(target_os = "macos")]
            if let Some(displays) = geometry::local_displays() {
                self.display_change(displays)?;
            }
            #[cfg(windows)]
            {
                // "displays" is served by the ordinary helper even when the
                // service owns edge detection. Ping the actual agent as well.
                if self.route.is_none()
                    && let Some(helper) = self.helper.as_mut()
                    && helper.via_service
                    && helper.ready
                {
                    helper.ping_agent(true)?;
                }
                // A queued reply to the former owner's poll must never
                // validate the monitor layout of a new crossing.
                let id = if self.pending_edge.is_some() {
                    json!("visit-displays")
                } else {
                    json!(native::DISPLAYS)
                };
                self.native(json!({"cmd":"displays", "id":id}))?;
            }
        }
        self.enter_target()?;
        self.tick_route(commands)
    }

    fn native_message(&mut self, message: Value) -> Result<()> {
        match message["event"].as_str() {
            Some(name) if name.starts_with("ble.") => self.ble_event(&message),
            None if message["id"]
                .as_str()
                .is_some_and(|s| s.starts_with("bleStart:")) =>
            {
                self.ble_event(&message)
            }
            Some(name) if name.starts_with("drag") => self.native_drag_event(message),
            Some("emergency") => {
                self.mark_emergency();
                self.stop();
                self.status("已紧急收回键鼠，请关闭后重新开启共享");
                self.policy()
            }
            Some("secureDesktop") => {
                self.secure_desktop = message["on"] == true;
                if self.secure_desktop {
                    self.cancel_handoff();
                    self.close_direct(true)?;
                    let active = self.route.is_some();
                    self.home(true, None)?;
                    if self.incoming_drag.is_some() {
                        self.cancel_drag()?;
                    }
                    if active {
                        self.status("已回到本机，请在管理员提示或锁屏界面使用本机键鼠");
                    }
                }
                self.configure()?;
                self.policy()
            }
            Some(name) => self.helper_event(name, &message),
            None if message["id"] == "portals" => {
                self.portal_capable =
                    message["ok"] == true && message["version"].as_u64().is_some_and(|v| v >= 3);
                if self.extra_edge.is_some() {
                    self.configure()?;
                }
                self.policy()
            }
            None if message["id"]
                .as_str()
                .is_some_and(|s| s.starts_with("place:")) =>
            {
                self.placement_reply(&message)
            }
            #[cfg(windows)]
            None if self.professional
                && self.path.is_some()
                && matches!(
                    message["id"].as_str(),
                    Some("bio.info" | "bio.ask" | "bio.sign")
                ) =>
            {
                self.notify(Event::Biometric(message));
                Ok(())
            }
            None if message["id"] == "visit-displays" || message["id"] == native::DISPLAYS => {
                if (message["id"] == "visit-displays") == self.pending_edge.is_some()
                    && message["ok"] == true
                    && let Some(displays) = geometry::helper_displays(&message["displays"])
                {
                    self.display_change(displays)?;
                }
                Ok(())
            }
            None if message["id"].is_string()
                || (cfg!(target_os = "linux") && message["layout"].is_object()) =>
            {
                self.keyboard_reply(&message)
            }
            None => {
                let was_ready = self.helper.as_ref().is_some_and(|h| h.ready);
                if let Some(helper) = &mut self.helper {
                    helper.reply(&message)?;
                }
                if !was_ready && self.helper.as_ref().is_some_and(|h| h.ready) {
                    self.restart_at = None;
                    self.restart_delay = RESTART_MIN;
                    #[cfg(windows)]
                    if self.helper.as_ref().is_some_and(|h| h.via_service) {
                        self.controls.service_failure = None;
                        self.service_ready_since = Some(Instant::now());
                    }
                    self.policy()?;
                    #[cfg(windows)]
                    if self.helper.as_ref().is_some_and(|h| h.via_service) {
                        self.status("键鼠共享已就绪 · 登录与 UAC");
                        return Ok(());
                    }
                    self.status("键鼠共享已就绪");
                }
                Ok(())
            }
        }
    }

    fn drag_event(&self, event: Event) -> Result<()> {
        self.events
            .send_timeout(event, QUEUE_WAIT)
            .map_err(|_| anyhow::anyhow!("拖放事件队列不可用"))
    }

    fn preserve_emergency(&mut self, wake: &Option<Wake>) {
        // Once dequeued, stop() can no longer see this emergency in
        // the helper FIFO. Latch it even if expiry or disconnect wins.
        if matches!(wake, Some(Wake::Native(m)) if m["event"] == "emergency") {
            self.mark_emergency();
        }
    }

    fn mark_emergency(&mut self) {
        self.focus.set_stopped(true);
        self.emergency = true;
        self.restart_at = None;
    }

    fn stop(&mut self) {
        // On EOF, queue failure or disconnect the reader can still have an
        // emergency event queued. Preserve it before dropping stale samples.
        if !self.emergency
            && self.helper.as_ref().is_some_and(|h| {
                h.messages
                    .try_iter()
                    .take(512)
                    .any(|m| m["event"] == "emergency")
            })
        {
            self.mark_emergency();
        }
        self.cancel_handoff();
        if self.visiting {
            self.switch_enabled = false;
            self.through_side = None;
        }
        self.visiting = false;
        let _ = self.close_direct(true);
        if self.controls.bluetooth != Bluetooth::Off {
            let _ = self.end_bluetooth(false);
        }
        self.ble = bluetooth::Lane::default();
        #[cfg(windows)]
        {
            self.gamepad = None;
        }
        if self.route.is_some() {
            let _ = self.home(true, None);
        }
        if self.helper.is_some() {
            let _ = self.cancel_drag();
        }
        self.helper = None; // Drop closes stdin, waits for cleanup, then reaps.
        self.secure_desktop = false;
        self.monitors.clear_local();
        self.portal_capable = false;
        let _ = self.reset_layout();
    }

    #[cfg(windows)]
    fn defer_service(&mut self, was_ready: bool) {
        // Independent outages must not exhaust one another's retry budget.
        // Keep the cap for an agent that acknowledges config then exits in a loop.
        if self
            .service_ready_since
            .take()
            .is_some_and(|since| was_ready && since.elapsed() >= Duration::from_secs(30))
        {
            self.service_attempts = 0;
        }
        self.controls.service_failure = Some(if was_ready {
            "上次服务通道在接通后中断"
        } else {
            "上次服务连接未完成初始化"
        });
        self.professional = false;
        // A service or its console agent can still be starting after setup.
        // Limit retries per connection so a broken installation cannot keep
        // interrupting a usable standard helper.
        self.retry_service = [5, 20]
            .get(self.service_attempts as usize)
            .map(|&secs| Instant::now() + Duration::from_secs(secs));
        self.service_attempts = self.service_attempts.saturating_add(1);
    }

    #[cfg(windows)]
    fn retry_service_if_idle(&mut self) -> Result<()> {
        if self.retry_service.is_none_or(|at| Instant::now() < at)
            || self.path.is_none()
            || !self.focus.active()
            || !self.settings.active()
            || self.route.is_some()
            || self.emergency
            || self.secure_desktop
            || self.controls.locked
            || self.direct.is_some()
            || self.using_gamepad()
            || self.controls.bluetooth != Bluetooth::Off
            || self.incoming_drag.is_some()
            || self.pending_edge.is_some()
            || self.visiting
        {
            return Ok(());
        }
        self.retry_service = None;
        // Fence any late replies from the previous ordinary helper.
        self.stop();
        self.professional = true;
        self.policy()?;
        self.apply(self.settings.clone())
    }

    fn schedule_restart(&mut self) {
        let delay = self.restart_delay;
        self.restart_at = Some(Instant::now() + delay);
        self.restart_delay = (delay * 2).min(RESTART_MAX);
    }

    fn failed(&mut self, error: anyhow::Error) -> Result<()> {
        #[cfg(windows)]
        let fallback = self
            .helper
            .as_ref()
            .filter(|h| h.via_service)
            .map(|h| h.ready);
        self.stop();
        if self.emergency {
            self.status("已紧急收回键鼠，请关闭后重新开启共享");
        } else {
            self.status(error.to_string());
        }
        if self.outgoing.is_disconnected() {
            bail!("键鼠连接已断开");
        }
        #[cfg(windows)]
        if self.path.is_none() {
            bail!("登录屏幕输入通道已停止");
        }
        if self.emergency {
            return self.policy();
        }
        #[cfg(windows)]
        if let Some(was_ready) = fallback {
            // Start a fresh ordinary helper, never carry pending input into it.
            self.defer_service(was_ready);
            self.policy()?;
            self.apply(self.settings.clone())?;
            self.status("登录与 UAC 服务不可用，已退回普通模式");
            return Ok(());
        }
        if self.focus.active() && self.path.is_some() && self.settings.active() {
            self.schedule_restart();
            // A congested session must not tear down the worker while the
            // helper restarts; the peer times out on its own if the link fails.
            let _ = self.policy();
            return Ok(());
        }
        // Stay in the command loop so the user can retry after granting access.
        self.policy()
    }
}
