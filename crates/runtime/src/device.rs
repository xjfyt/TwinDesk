//! TD-007. One authenticated desktop session. Wire values never reach the
//! helper: each operation has a closed, typed translation in `native`.
use super::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

mod browser;
pub(crate) mod deck;
mod handoff;
mod native;
mod notifications;
pub(crate) mod system;
pub use browser::{BROWSERS, Browser, video_at};
pub use handoff::{Handoff, Link, web_link};
pub use notifications::{Notice, QuietHours};
pub use system::{probe, wake};

pub const SUPPORTED: bool = cfg!(any(target_os = "macos", windows));
pub const MAX_APPS: usize = 48;
const NOTICES_SKIPPED: &str = "队列繁忙，部分新通知未同步。";
type Apps = BTreeSet<String>;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub share_status: bool,
    pub allow_audio: bool,
    pub allow_power: bool,
    pub share_wake: bool,
    pub wake_addresses: Vec<[u8; 6]>,
    pub send_notifications: bool,
    pub receive_notifications: bool,
    pub receive_original_notifications: bool,
    pub receive_original_preview: bool,
    pub original_apps: Apps,
    pub send_preview: bool,
    pub receive_preview: bool,
    pub quiet: bool,
    pub quiet_hours: QuietHours,
    pub quiet_apps: Apps,
    pub priority_only: bool,
    pub priority_apps: Apps,
    pub receive_links: bool,
    pub send_apps: Apps,
    pub receive_apps: Apps,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            share_status: true,
            allow_audio: false,
            allow_power: false,
            share_wake: false,
            wake_addresses: Vec::new(),
            send_notifications: false,
            receive_notifications: false,
            receive_original_notifications: false,
            receive_original_preview: false,
            original_apps: Apps::new(),
            send_preview: false,
            receive_preview: false,
            quiet: false,
            quiet_hours: QuietHours::default(),
            quiet_apps: Apps::new(),
            priority_only: false,
            priority_apps: Apps::new(),
            receive_links: false,
            send_apps: Apps::new(),
            receive_apps: Apps::new(),
        }
    }
}

impl Settings {
    fn allows(&self, id: &str) -> bool {
        self.receive_notifications
            && self.receive_apps.contains(id)
            && (!self.priority_only || self.priority_apps.contains(id))
    }

    pub fn needs_helper(&self) -> bool {
        self.share_status
            || self.allow_audio
            || self.allow_power
            || self.send_notifications
            || (cfg!(windows) && self.receive_notifications)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub windows: bool,
    pub battery: Option<u8>,
    pub plugged: Option<bool>,
    pub charging: Option<bool>,
    pub volume: Option<u8>,
    pub muted: Option<bool>,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct View {
    pub ready: bool,
    pub local: Status,
    pub remote: Option<Status>,
    pub status_received: bool,
    pub status_disabled: bool,
    pub can_audio: bool,
    pub can_power: bool,
    pub helper: bool,
    pub wake_addresses: Vec<[u8; 6]>,
    pub no_adapter: bool,
    pub pending: bool,
    pub result: &'static str,
    pub readable: Option<bool>,
    pub peer_receives: bool,
    pub allowed: Apps,
    pub discovered: Apps,
    pub offered: Apps,
    pub sent: u32,
    pub received: u32,
    pub recent: Vec<Notice>,
    pub original_notifications: bool,
    pub notification_only: bool,
    pub peer_preview: bool,
    pub peer_links: bool,
    pub rezume: bool,
    pub links: Vec<Arc<Link>>,
    pub link_sent_at: Option<Instant>,
    pub notice: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Action {
    Quieter,
    Louder,
    Mute,
    Unmute,
    Lock,
    ScreenOff,
    Sleep,
}

impl Action {
    fn audio(self) -> bool {
        matches!(
            self,
            Self::Quieter | Self::Louder | Self::Mute | Self::Unmute
        )
    }
}

pub enum Command {
    Settings(Settings),
    Act(Action),
    Handoff(Handoff),
    Wire(Value),
}

// Strip controls and bidirectional overrides before displaying a preview.
fn preview(text: &str) -> String {
    text.chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(180)
        .collect()
}

// Only stable application identifiers. Exclude local popup providers.
fn app_id(s: &str) -> bool {
    if s.is_empty() || s.len() > 128 {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    s.bytes().any(|b| b.is_ascii_alphabetic())
        && s.trim() == s
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" !.-_".contains(&b))
        && ![
            "twindesk",
            "macshare",
            "com.apple.scripteditor",
            "com.apple.osascript",
        ]
        .iter()
        .any(|name| lower.contains(name))
}

fn apps(v: &Value) -> Option<Apps> {
    let list = v.as_array().filter(|a| a.len() <= MAX_APPS)?;
    list.iter()
        .map(|id| id.as_str().filter(|s| app_id(s)).map(str::to_owned))
        .collect()
}

fn filter(settings: &mut Settings) {
    settings.priority_apps.retain(|id| {
        (settings.receive_apps.contains(id) || settings.original_apps.contains(id)) && app_id(id)
    });
    settings
        .quiet_apps
        .retain(|id| settings.receive_apps.contains(id) && app_id(id));
    if settings.quiet_apps.len() > MAX_APPS {
        settings.quiet_apps.clear();
    }
    if settings.priority_apps.len() > MAX_APPS {
        settings.priority_apps.clear();
    }
    for list in [
        &mut settings.send_apps,
        &mut settings.receive_apps,
        &mut settings.original_apps,
    ] {
        list.retain(|id| app_id(id));
        if list.len() > MAX_APPS {
            list.clear();
        }
    }
}

struct Session {
    settings: Settings,
    view: View,
    wire: Sender<Value>,
    helper: Option<native::Helper>,
    macs: Vec<[u8; 6]>,
    next_poll: Instant,
    state_pending: bool,
    probe_due: Option<Instant>,
    pending: Option<(u64, Instant)>,
    executing: Option<(u64, Instant)>,
    adjustment: Option<Action>,
    audio_at: Option<Instant>,
    power_at: Option<Instant>,
    popup_at: Option<Instant>,
    request: u64,
    last_request: u64,
    sequence: u64,
    last_sequence: u64,
    link_sequence: u64,
}

impl Session {
    fn new(mut settings: Settings, wire: Sender<Value>) -> Self {
        filter(&mut settings);
        Self {
            settings,
            view: View::default(),
            wire,
            helper: None,
            macs: vec![],
            next_poll: Instant::now(),
            state_pending: false,
            probe_due: None,
            pending: None,
            executing: None,
            adjustment: None,
            audio_at: None,
            power_at: None,
            popup_at: None,
            request: 0,
            last_request: 0,
            sequence: 0,
            last_sequence: 0,
            link_sequence: 0,
        }
    }

    fn send(&self, m: Value) -> Result<()> {
        self.wire
            .try_send(m)
            .map_err(|_| anyhow::anyhow!("设备消息队列不可用"))
    }

    // Only snapshots and notifications may yield to a busy shared queue.
    // Keep room for a policy change and an action reply. Other workers can
    // race this check, so a full queue at the actual send is also transient.
    fn try_update(&self, build: impl FnOnce() -> Value) -> Result<bool> {
        let depth = self.wire.len();
        if depth > 0
            && self
                .wire
                .capacity()
                .is_some_and(|cap| cap.saturating_sub(depth) <= 2)
            && !self.wire.is_disconnected()
        {
            return Ok(false);
        }
        match self.wire.try_send(build()) {
            Ok(()) => Ok(true),
            Err(flume::TrySendError::Full(_)) => Ok(false),
            Err(flume::TrySendError::Disconnected(_)) => anyhow::bail!("设备消息队列不可用"),
        }
    }

    fn publish(&mut self) -> Result<()> {
        if !self.view.ready {
            return Ok(());
        }
        let p = &self.settings;
        // Never queue a private snapshot for retry. Rebuild it under the
        // current permissions when the worker next finds room.
        self.state_pending = !self.try_update(|| {
            json!({
                "t":"device.state", "status":p.share_status.then_some(self.view.local),
                "audio":p.allow_audio && self.view.helper,
                "power":p.allow_power && self.view.helper,
                "macs":self.macs,
            })
        })?;
        Ok(())
    }

    fn policy(&self) -> Result<()> {
        let p = &self.settings;
        let mut offer = Apps::new();
        if self.view.can_send_notifications() && self.view.peer_receives && p.send_notifications {
            offer.clone_from(&p.send_apps);
        }
        // Do not tell a peer about previously allowed apps it didn't offer.
        let accept: Apps = self
            .view
            .offered
            .intersection(&p.receive_apps)
            .filter(|id| p.allows(id))
            .cloned()
            .collect();
        let receive = self.view.can_receive_notifications() && p.receive_notifications;
        self.send(json!({"t":"notify.policy","receive":receive,"preview":receive && p.receive_preview,"links":self.view.ready && p.receive_links,"offer":offer,"accept":accept}))
    }

    fn configure(&mut self, mut next: Settings) -> Result<()> {
        filter(&mut next);
        // Banner preferences are private to this computer. Editing the
        // schedule must not republish status or renegotiate app permissions.
        self.settings.quiet = next.quiet;
        self.settings.quiet_hours = next.quiet_hours;
        self.settings.quiet_apps.clone_from(&next.quiet_apps);
        if self.settings == next {
            return Ok(());
        }
        let old = std::mem::replace(&mut self.settings, next);
        let p = &self.settings;
        if !p.send_notifications {
            self.view.discovered.clear();
            self.view.allowed.clear();
            if self.view.notice == NOTICES_SKIPPED {
                self.view.notice = "";
            }
        }
        self.view.allowed.retain(|id| p.send_apps.contains(id));
        let (receive, preview) = if self.view.original_notifications {
            if old.receive_original_notifications != p.receive_original_notifications {
                self.original_policy()?;
            }
            self.view.recent.retain(|n| {
                p.original_apps.contains(&n.app)
                    && (!p.priority_only || p.priority_apps.contains(&n.app))
            });
            (p.receive_original_notifications, p.receive_original_preview)
        } else {
            self.view.recent.retain(|n| p.allows(&n.app));
            (p.receive_notifications, p.receive_preview)
        };
        if !receive {
            self.view.offered.clear();
            self.view.recent.clear();
            self.view.notice = "";
        }
        if !preview {
            for notice in &mut self.view.recent {
                notice.body.clear();
            }
        }
        if !p.receive_links {
            self.view.links.clear();
        }
        if self.view.rezume && old.receive_links != p.receive_links {
            self.rezume_policy(p.receive_links)?;
        }
        if !self.view.ready && !self.view.notification_only {
            return Ok(());
        }
        if self.view.ready && old.share_wake != p.share_wake {
            self.load_macs();
        }
        // Closing the helper ends the watcher and discards queued private events.
        if old.needs_helper() != self.settings.needs_helper()
            || old.send_notifications != self.settings.send_notifications
            || old.send_preview != self.settings.send_preview
            || old.send_apps != self.settings.send_apps
            || old.allow_audio && !self.settings.allow_audio
            || old.allow_power && !self.settings.allow_power
        {
            self.reset_helper()?;
            self.next_poll = Instant::now();
        }
        // When status sharing was off the cached snapshot can still have
        // the default platform and stale power data. Probe before publishing.
        if self.settings.share_status && !old.share_status {
            self.next_poll = Instant::now();
        } else {
            self.publish()?;
        }
        self.policy()
    }

    fn load_macs(&mut self) {
        self.macs = if self.settings.share_wake {
            system::adapters()
        } else {
            vec![]
        };
        self.view.no_adapter = self.settings.share_wake && self.macs.is_empty();
    }

    fn reset_helper(&mut self) -> Result<()> {
        self.helper = None;
        self.probe_due = None;
        self.view.helper = false;
        self.view.local.volume = None;
        self.view.local.muted = None;
        self.view.readable = None;
        self.finish(false)
    }

    fn finish(&mut self, ok: bool) -> Result<()> {
        self.adjustment = None;
        if let Some((id, _)) = self.executing.take() {
            self.send(json!({"t":"device.result","id":id,"ok":ok}))?;
            self.next_poll = Instant::now();
        }
        Ok(())
    }

    fn tick(&mut self, inbox_idle: bool) -> Result<()> {
        let now = Instant::now();
        if self.pending.is_some_and(|(_, end)| now >= end) {
            self.pending = None;
            self.view.pending = false;
            self.view.result = "对方未及时确认，请检查对方状态";
        }
        if self.probe_due.is_some_and(|end| now >= end)
            || self.executing.is_some_and(|(_, end)| now >= end)
            || self
                .helper
                .as_ref()
                .is_some_and(|h| h.events.is_disconnected())
        {
            self.reset_helper()?;
            self.state_pending = true;
        }
        // A setting change may have reached the inbox while the previous
        // action was blocked. Never flush a pending snapshot ahead of it.
        if self.state_pending && !inbox_idle {
            return Ok(());
        }
        if now < self.next_poll {
            if self.state_pending {
                self.publish()?;
            }
            return Ok(());
        }
        self.next_poll = now + Duration::from_secs(15);
        if !self.settings.needs_helper() {
            return self.publish();
        }
        let mut status = system::power();
        status.volume = self.view.local.volume;
        status.muted = self.view.local.muted;
        self.view.local = status;
        if self.helper.is_none() {
            self.helper =
                native::Helper::open(self.settings.send_notifications, self.settings.send_preview)
                    .ok();
        }
        if let Some(h) = &self.helper {
            if h.audio(false) {
                self.probe_due = Some(now + Duration::from_secs(5));
            } else {
                self.reset_helper()?;
            }
        }
        self.publish()
    }

    fn local(&mut self, event: native::Event) -> Result<()> {
        match event {
            native::Event::Audio {
                volume,
                muted,
                adjusting,
            } => {
                self.view.helper = true;
                if !adjusting {
                    self.probe_due = None;
                }
                self.view.local.volume = volume;
                self.view.local.muted = muted;
                if adjusting
                    && let Some(action) = self.adjustment.take()
                    && !(self.settings.allow_audio
                        && self
                            .helper
                            .as_ref()
                            .is_some_and(|h| h.execute(action, self.view.local)))
                {
                    self.finish(false)?;
                }
                self.publish()?;
            }
            native::Event::Done(ok) => self.finish(ok)?,
            native::Event::Readable(ok) => self.view.readable = Some(ok),
            native::Event::NoticesSkipped => self.view.notice = NOTICES_SKIPPED,
            native::Event::Notification(id, body) => {
                let p = &self.settings;
                if !p.send_notifications || self.view.readable != Some(true) || !app_id(&id) {
                    return Ok(());
                }
                if self.view.discovered.len() < MAX_APPS {
                    self.view.discovered.insert(id.clone());
                }
                if self.view.peer_receives
                    && p.send_apps.contains(&id)
                    && self.view.allowed.contains(&id)
                {
                    let sequence = self.sequence + 1;
                    if self.try_update(|| {
                        let mut item = json!({"t":"notify.item","app":id,"seq":sequence});
                        if p.send_preview && self.view.peer_preview && !body.is_empty() {
                            item["preview"] = Value::String(preview(&body));
                        }
                        item
                    })? {
                        self.sequence = sequence;
                        self.view.sent = self.view.sent.saturating_add(1);
                    } else {
                        self.view.notice = NOTICES_SKIPPED;
                    }
                }
            }
        }
        Ok(())
    }

    fn act(&mut self, action: Action) -> Result<()> {
        let v = &self.view;
        if !v.ready
            || v.pending
            || !(if action.audio() {
                v.can_audio
            } else {
                v.can_power
            })
        {
            return Ok(());
        }
        self.request += 1;
        self.send(json!({"t":"device.act","id":self.request,"action":action}))?;
        self.pending = Some((self.request, Instant::now() + Duration::from_secs(8)));
        self.view.pending = true;
        self.view.result = "等待对方系统助手确认…";
        Ok(())
    }

    fn execute(&mut self, id: u64, action: Action) -> Result<()> {
        if id <= self.last_request {
            return Ok(());
        }
        self.last_request = id;
        let now = Instant::now();
        let (allowed, last, delay) = if action.audio() {
            (
                self.settings.allow_audio,
                &mut self.audio_at,
                Duration::from_millis(400),
            )
        } else {
            (
                self.settings.allow_power,
                &mut self.power_at,
                Duration::from_secs(10),
            )
        };
        // A step is relative to the current output, not a potentially stale
        // snapshot (the user may have changed volume or switched devices).
        let adjust = matches!(action, Action::Louder | Action::Quieter);
        if allowed
            && self.view.helper
            && self.executing.is_none()
            && last.is_none_or(|t| now.duration_since(t) >= delay)
            && self.helper.as_ref().is_some_and(|h| {
                if adjust {
                    h.audio(true)
                } else {
                    h.execute(action, self.view.local)
                }
            })
        {
            *last = Some(now);
            self.adjustment = adjust.then_some(action);
            self.executing = Some((id, now + Duration::from_secs(5)));
            Ok(())
        } else {
            self.send(json!({"t":"device.result","id":id,"ok":false}))
        }
    }

    fn wire(&mut self, m: Value) -> Result<()> {
        let kind = m["t"].as_str().unwrap_or_default();
        if !self.view.ready {
            if kind.starts_with("rz.") {
                return self.rezume(&m);
            }
            if self.view.original_notifications {
                if matches!(kind, "notif" | "notif.gone") {
                    self.original_notification(&m);
                }
                return Ok(());
            }
            if self.view.notification_only {
                if !matches!(kind, "notify.policy" | "notify.item") {
                    return Ok(());
                }
            } else if kind == "notif.policy" && m["accept"].is_boolean() {
                self.view.original_notifications = true;
                return self.original_policy();
            } else if kind == "notify.hello" && m["version"] == 1 && m["sender"] == !SUPPORTED {
                self.view.notification_only = true;
                if SUPPORTED {
                    self.send(json!({"t":"notify.hello","version":1,"sender":true}))?;
                }
                return self.policy();
            } else if SUPPORTED && kind == "device.hello" && m["desktop"] == 1 {
                self.view.rezume = false;
                self.view.peer_links = false;
                self.view.links.clear();
                self.view.ready = true;
                self.load_macs();
                return self.policy();
            } else {
                return Ok(());
            }
        }
        match kind {
            "device.state" => {
                self.view.status_received = true;
                self.view.status_disabled = m.get("status").is_some_and(Value::is_null);
                self.view.remote = Status::deserialize(&m["status"])
                    .ok()
                    .filter(|s| s.battery.unwrap_or(0) <= 100 && s.volume.unwrap_or(0) <= 100);
                self.view.can_audio = m["audio"] == true;
                self.view.can_power = m["power"] == true;
                self.view.wake_addresses = system::addresses(&m["macs"]);
            }
            "device.act" => {
                if let Some(id) = m["id"].as_u64()
                    && let Some(name) = m["action"].as_str().filter(|s| s.len() <= 12)
                    && let Ok(action) = serde_json::from_value(Value::from(name))
                {
                    self.execute(id, action)?;
                }
            }
            "device.result" => {
                if self.pending.is_some_and(|(id, _)| m["id"] == id) {
                    self.pending = None;
                    self.view.pending = false;
                    self.view.result = if m["ok"] == true {
                        "对方系统助手已提交操作"
                    } else {
                        "未执行：请检查对方的授权、输出设备或稍后重试"
                    };
                }
            }
            "device.handoff" => self.receive_link(&m, None),
            "notify.policy" => {
                let (Some(receive), Some(mut offer), Some(mut accept)) = (
                    m["receive"].as_bool(),
                    apps(&m["offer"]),
                    apps(&m["accept"]),
                ) else {
                    return Ok(());
                };
                let receive = receive && self.view.can_send_notifications();
                if !self.view.can_receive_notifications() || !self.settings.receive_notifications {
                    offer.clear();
                }
                accept.retain(|id| {
                    receive
                        && self.settings.send_notifications
                        && self.settings.send_apps.contains(id)
                });
                self.view.allowed = accept;
                self.view.peer_preview = receive && m["preview"] == true;
                if self.view.ready {
                    self.view.peer_links = m["links"] == true;
                }
                if receive != self.view.peer_receives || self.view.offered != offer {
                    self.view.peer_receives = receive;
                    self.view.offered = offer;
                    self.policy()?;
                }
            }
            "notify.item"
                if self.view.can_receive_notifications() && self.settings.receive_notifications =>
            {
                if let Some(id) = m["app"].as_str().filter(|s| app_id(s))
                    && let Some(seq) = m["seq"].as_u64()
                    && seq > self.last_sequence
                    && self.view.offered.contains(id)
                    && self.settings.allows(id)
                {
                    self.last_sequence = seq;
                    let body = if self.settings.receive_preview {
                        m["preview"].as_str().map(preview).unwrap_or_default()
                    } else {
                        String::new()
                    };
                    self.record_notice(id, body, None);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub fn run(
    settings: Settings,
    peer_id: String,
    commands: Receiver<Command>,
    events: Sender<View>,
    outgoing: Sender<Value>,
) -> Result<()> {
    if peer_id.is_empty() || std::env::var_os("TWINDESK_MACHINE_DIR").is_some() {
        while commands.recv().is_ok() {}
        return Ok(());
    }
    let mut s = Session::new(settings, outgoing);
    // A login node has the same paired identity but never sends this greeting.
    if SUPPORTED {
        s.send(json!({"t":"device.hello","desktop":1,"tdChat":1}))?;
    } else {
        // Linux probes the web and notification channels separately.
        s.rezume_policy(false)?;
        s.send(json!({"t":"notify.hello","version":1,"sender":false,"tdChat":1}))?;
    }
    let mut previous = View::default();
    while !commands.is_disconnected() && !events.is_disconnected() && !s.wire.is_disconnected() {
        if s.view.ready {
            s.tick(commands.is_empty())?;
        } else if s.view.can_send_notifications() {
            s.tick_notifications()?;
        }
        s.view.links.retain(|link| link.current());
        if !s.view.peer_links
            || s.view
                .link_sent_at
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(4))
        {
            s.view.link_sent_at = None;
        }
        if s.view != previous && events.try_send(s.view.clone()).is_ok() {
            previous.clone_from(&s.view);
        }
        enum Next {
            Port(Command),
            Local(native::Event),
            Stop,
        }
        let mut sel =
            flume::Selector::new().recv(&commands, |r| r.map(Next::Port).unwrap_or(Next::Stop));
        if let Some(h) = &s.helper {
            sel = sel.recv(&h.events, |r| r.ok().map(Next::Local).unwrap_or(Next::Stop));
        }
        // A web-only peer needs no periodic device polling. Keep a short
        // retry while a changed snapshot is waiting for space in the queue.
        let timeout = if !s.view.ready
            && !(s.view.can_send_notifications() && s.settings.send_notifications)
            && s.view.links.is_empty()
            && s.view.link_sent_at.is_none()
            && s.view == previous
        {
            Duration::from_secs(30)
        } else {
            Duration::from_millis(250)
        };
        let next = sel.wait_timeout(timeout);
        if commands.is_disconnected() {
            break;
        }
        match next {
            Ok(Next::Port(Command::Settings(p))) => s.configure(p)?,
            Ok(Next::Port(Command::Handoff(action))) => s.handoff(action)?,
            Ok(Next::Port(Command::Act(a))) => s.act(a)?,
            Ok(Next::Port(Command::Wire(m))) => s.wire(m)?,
            Ok(Next::Local(e)) => s.local(e)?,
            Ok(Next::Stop) | Err(_) => continue,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
