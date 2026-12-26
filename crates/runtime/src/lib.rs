//! Desktop supervisor. The window holds only a non-blocking command port and
//! a coalesced view subscription. All blocking work belongs to worker threads.
mod active;
pub mod chat;
pub mod device;
mod history;
#[cfg(windows)]
mod machine;
pub mod media;
pub mod outbox;
pub mod phone;
pub use twindesk_files::SavedFile;
mod settings;
mod tablet;
pub mod tablet_deck;
pub mod tablet_playback;
pub mod tablet_preview;
pub mod tablet_usb;
#[cfg(target_os = "macos")]
mod unlock;
#[cfg(windows)]
mod unlock_host;

use active::Active;
use anyhow::{Context, Result};
use flume::{Receiver, Sender};
pub use history::{History, Progress, Transfer, size as transfer_size};
#[cfg(windows)]
pub use machine::run_machine;
pub use settings::{Preferences, RETURN_KEYS, TabletSharing};
pub use twindesk_clipboard::Targets as ClipTargets;
#[cfg(any(target_os = "macos", windows))]
pub use twindesk_clipboard::publish_files;
pub use twindesk_clipboard::recent;
pub use twindesk_files::folders;

use std::{
    net::SocketAddrV4,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
};
use twindesk_core::Mode;
use twindesk_input::professional;
pub use twindesk_input::professional::{Operation as ProOperation, Status as ProStatus};
pub use twindesk_input::{
    Bluetooth, Controls, DirectPad, InputAction, ReportedInput, publish_wayland_displays,
};
use twindesk_session::{
    discovery::{self, Nearby},
    link,
};

pub fn helper_installed() -> bool {
    settings::helper().is_file()
}

#[derive(Clone, Default)]
pub struct View {
    pub presentation_until: Option<std::time::Instant>,
    pub pairing_loaded: bool,
    pub stats: link::Stats,
    pub device: device::View,
    pub chat: chat::View,
    pub media: media::View,
    pub phone: phone::View,
    /// Primary: a tablet has reserved the additional session.
    pub tablet_active: bool,
    /// A reserved listener is not enough to open a second mobile invitation.
    pub tablet_connected: bool,
    pub tablet_paired: Option<link::Paired>,
    /// Companion: Android only, with a separate invitation and identity.
    pub tablet: bool,
    pub tablet_usb: bool,
    pub tablet_can_resend: bool,
    pub tablet_reason: String,
    pub tablet_ready: bool,
    pub tablet_keyboard: bool,
    /// The tablet explicitly reported its keyboard switch in this session.
    pub tablet_keyboard_reported: bool,
    pub tablet_reverse: bool,
    pub tablet_deck: tablet_deck::View,
    pub tablet_preview: tablet_preview::View,
    pub tablet_playback: tablet_playback::View,
    pub outbox: outbox::View,
    pub folders: folders::View,
    pub recent: recent::View,
    pub already_running: bool,
    /// Shared across progress and frame snapshots. Only a settings change
    /// publishes a new immutable copy.
    pub settings: Arc<Preferences>,
    pub save_revision: u64,
    pub name: String,
    pub port: u16,
    pub identity: String,
    pub nearby: Vec<Nearby>,
    pub addresses: Vec<std::net::Ipv4Addr>,
    pub direct_adapters: Vec<(std::net::Ipv4Addr, String)>,
    pub paired: Option<link::Paired>,
    pub discovery_error: Option<String>,
    pub connection: String,
    pub usb_opening: bool,
    pub code: Option<(String, String)>,
    pub peer: Option<String>,
    pub session: u64,
    pub mode: Mode,
    /// On primary, the input helper has been released to a companion.
    /// On companion, the local user selected this session for outgoing input.
    pub alternate_input: bool,
    pub edge_enabled: bool,
    pub peer_shortcut: bool,
    pub peer_through: bool,
    pub controls: Controls,
    pub input: String,
    pub clipboard: String,
    /// Last file clipboard event, never a guarantee about the current OS clipboard.
    pub file_clipboard: String,
    pub files: String,
    /// Most recent active file in each direction (send, receive).
    pub progress: [Option<(Progress, f32)>; 2],
    pub history: History,
    pub transport: String,
    pub unlock: Unlock,
    pub sending: bool,
    pub paused: bool,
    pub last_received: Option<PathBuf>,
    pub saved_file: Option<SavedFile>,
    /// Local paths for the active primary session only. Never serialized.
    pub recent_received: Arc<std::collections::VecDeque<PathBuf>>,
    pub can_drag_to_peer: bool,
    pub paste: Option<(String, usize)>,
    pub drag: String,
    pub warning: String,
    pub helper_installed: bool,
    pub professional: ProStatus,
    pub via_service: bool,
}

impl View {
    /// Allow one pending mobile invitation. Once the other role has
    /// authenticated, only a different device can claim this role.
    pub fn may_add_phone(&self, id: &str) -> bool {
        !self.phone.active
            && (!self.tablet_active
                || (self.tablet_connected
                    && self.tablet_paired.as_ref().is_some_and(|p| p.id != id)))
    }

    pub fn may_add_tablet(&self, id: &str) -> bool {
        !self.tablet_active
            && (!self.phone.active
                || (self.phone.peer.is_some()
                    && self.phone.paired.as_ref().is_some_and(|p| p.id != id)))
    }

    pub fn mobile_search_available(&self) -> bool {
        (!self.tablet_active && (!self.phone.active || self.phone.peer.is_some()))
            || (!self.phone.active && self.tablet_connected)
    }

    pub fn tablet_edge_binding(&self) -> Option<[[u8; 32]; 2]> {
        Some([
            self.paired.as_ref()?.binding,
            self.tablet_paired.as_ref()?.binding,
        ])
    }

    fn may_remember_tablet_edge(&self, key: [[u8; 32]; 2]) -> bool {
        self.tablet_active
            && self.edge_enabled
            && self.mode == Mode::Home
            && !self.alternate_input
            && self.peer.is_some()
            && !self.via_service
            && self.tablet_edge_binding() == Some(key)
    }

    fn reset_session(&mut self) {
        self.presentation_until = None;
        self.stats = Default::default();
        self.media = Default::default();
        self.device = Default::default();
        self.chat = Default::default();
        self.folders = Default::default();
        self.recent = Default::default();
        self.peer = None;
        self.usb_opening = false;
        self.tablet_can_resend = false;
        self.tablet_reason.clear();
        self.tablet_ready = false;
        self.tablet_keyboard = false;
        self.tablet_keyboard_reported = false;
        self.tablet_reverse = false;
        self.tablet_deck = Default::default();
        self.tablet_preview = Default::default();
        self.tablet_playback = Default::default();
        self.code = None;
        self.mode = Mode::Home;
        self.alternate_input = false;
        self.edge_enabled = false;
        self.peer_shortcut = false;
        self.peer_through = false;
        self.controls = Controls::default();
        self.via_service = false;
        self.can_drag_to_peer = false;
        self.clear_received();
        self.sending = false;
        self.paused = false;
        self.paste = None;
        self.input.clear();
        self.clipboard.clear();
        self.file_clipboard.clear();
        self.files.clear();
        self.progress = [None, None];
        self.transport.clear();
        self.unlock = Unlock::default();
        self.drag.clear();
    }
}

#[derive(Clone, Default)]
pub struct Unlock {
    pub notice: String,
    pub request: Option<String>,
    pub ready: bool,
    #[cfg(windows)]
    pub enrolled: bool,
}

/// Only local Runtime handles can create the two halves of a focus handoff.
/// They are never decoded from incoming messages or saved to disk.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TabletControl {
    Take,
    AllowRemote,
}

pub struct InputTarget {
    slot: Arc<()>,
    tablet_control: Option<TabletControl>,
    commands: flume::WeakSender<Command>,
    session: u64,
    side: twindesk_core::crossing::Side,
}

pub struct InputGrant {
    _slot: Arc<()>,
    tablet_reverse: bool,
    take_now: bool,
    handoff: Option<twindesk_input::Handoff>,
    settings: Box<twindesk_input::Settings>,
    revoked: Receiver<()>,
    _released: Sender<()>,
}

pub enum Action {
    Presentation(u16),
    SelectTarget(Option<InputTarget>),
    ArmTarget(Option<InputTarget>, bool, bool),
    WatchTarget(Sender<()>),
    AcquireTarget(InputGrant),
    Input(InputAction),
    Handoff(device::Handoff),
    Device(device::Action),
    Chat(chat::Action),
    Media(media::Action),
    TabletDeck(tablet_deck::Action),
    TabletPreview(tablet_preview::Action),
    TabletPlayback(tablet_playback::Action),
    Folders(folders::Action),
    Recent(recent::Action),
    #[cfg(windows)]
    Recall(u64, u64, Sender<Result<u64, &'static str>>),
    #[cfg(target_os = "macos")]
    TouchId(Option<String>),
    #[cfg(target_os = "macos")]
    DeclineTouchId(String),
    #[cfg(windows)]
    ManageTouchId(Option<String>),
    Send(Vec<PathBuf>),
    Forward(SavedFile),
    CopyFiles(Vec<PathBuf>),
    PasteFiles(String),
    PasteTo(String, PathBuf),
    PasteIntoApp(String, PathBuf, Sender<Vec<PathBuf>>),
    Copy(String),
    PauseFiles(bool),
    CancelFiles,
    Home,
}

pub enum Command {
    Professional(ProOperation),
    Refresh,
    ProbeMobile(std::net::Ipv4Addr),
    ResendTablet,
    ForgetTablet([u8; 32]),
    InviteMobile(String, SocketAddrV4),
    Phone(u64, phone::Action),
    Outbox(u64, outbox::Edit),
    ClearHistory,
    Connect(SocketAddrV4),
    Usb(link::usb::Request),
    Confirm(String),
    Cancel,
    Disconnect,
    Forget,
    Save(u64, Box<Preferences>),
    // A stale picker or a queued click must never send to a new connection.
    Act(u64, Action),
}

#[derive(Clone)]
struct State {
    view: Arc<Mutex<View>>,
    changed: Sender<()>,
    history_dirty: Sender<()>,
}

impl State {
    fn pairing_locked(&self) -> bool {
        {
            let view = self.view.lock().unwrap();
            if view.professional.busy || view.professional.system {
                return true;
            }
        }
        #[cfg(windows)]
        return professional::machine_authorized().unwrap_or(true);
        #[cfg(not(windows))]
        false
    }

    // Local preconditions for a service change. An empty message means the
    // request is unavailable and needs no user-facing warning.
    fn service_ready(v: &View, op: ProOperation) -> Result<(), &'static str> {
        if !cfg!(windows) || v.professional.busy {
            return Err("");
        }
        if !matches!(op, ProOperation::Refresh) {
            if v.mode != Mode::Home {
                return Err("请先将键鼠切回本机。");
            }
            if !v.professional.available {
                return Err("请先刷新登录与 UAC 服务状态");
            }
        }
        if matches!(op, ProOperation::EnableSystem)
            && (v.paired.is_none()
                || !v.settings.mouse
                || !v.settings.driven
                || !v.settings.keyboard)
        {
            return Err("请先配对，开启键鼠共享并允许对方控制本机");
        }
        Ok(())
    }

    // --setup can finish while SCM still reports START_PENDING. The initial
    // session then uses the ordinary helper even after the service starts.
    // Keep SCM I/O off the session and input threads. Only a full, validated
    // refresh can wake a connected input worker, just like the Refresh button.
    #[cfg(windows)]
    fn watch_service(&self, dir: PathBuf, refreshed: Sender<()>) -> Option<Sender<()>> {
        use std::time::Duration;
        let (stop, quitting) = flume::bounded(0);
        let state = self.clone();
        thread::Builder::new()
            .name("login-status".into())
            .spawn(move || {
                let mut delay = Duration::from_secs(2);
                loop {
                    if quitting.recv_timeout(delay) != Err(flume::RecvTimeoutError::Timeout) {
                        break;
                    }
                    let current = state.view.lock().unwrap().professional.clone();
                    delay = if !current.available {
                        Duration::from_secs(60)
                    } else if !current.enabled || !current.active {
                        Duration::from_secs(3)
                    } else {
                        Duration::from_secs(15)
                    };
                    if !current.enabled || current.busy {
                        continue;
                    }
                    let running = professional::service_running();
                    if quitting.is_disconnected() {
                        break;
                    }
                    // A setup or a manual refresh can race the OS query. Recheck
                    // the latest snapshot and never overwrite a local operation.
                    let needed = {
                        let view = state.view.lock().unwrap();
                        Self::service_changed(&view.professional, running)
                    };
                    if needed {
                        state.manage_service(
                            ProOperation::Refresh,
                            dir.clone(),
                            None,
                            refreshed.clone(),
                        );
                    }
                }
            })
            .ok()?;
        Some(stop)
    }

    #[cfg(windows)]
    fn service_changed(pro: &ProStatus, running: Option<bool>) -> bool {
        pro.enabled
            && !pro.busy
            && running.is_some_and(|active| active != pro.active || !pro.available)
    }

    fn manage_service(
        &self,
        op: ProOperation,
        dir: PathBuf,
        pause: Option<Sender<()>>,
        refreshed: Sender<()>,
    ) {
        let mut allowed = false;
        self.edit(|v| {
            if let Err(message) = Self::service_ready(v, op) {
                if !message.is_empty() {
                    v.warning = message.into();
                }
                return;
            }
            if !matches!(op, ProOperation::Refresh) && (v.peer.is_some() || v.code.is_some()) {
                v.warning = "请先断开连接或取消配对，再更改登录与 UAC 设置".into();
                return;
            }
            allowed = true;
            v.professional.busy = true;
            v.professional.message = if matches!(op, ProOperation::Refresh) {
                "正在读取服务状态…"
            } else {
                "请在本机确认 Windows 管理员提示…"
            }
            .into();
        });
        if allowed {
            let bus = self.clone();
            thread::spawn(move || {
                // Release the network even on staging failure or UAC dismissal.
                let _pause = pause;
                #[cfg(windows)]
                let result = if matches!(op, ProOperation::EnableSystem) {
                    match link::stage_machine(&dir) {
                        Ok(stage) => professional::enable_system(stage.path()),
                        Err(_) => {
                            bus.edit(|v| {
                                v.professional.busy = false;
                                v.professional.message =
                                    "无法准备登录屏幕授权，请检查配对和配置目录".into();
                            });
                            return;
                        }
                    }
                } else {
                    professional::run(op)
                };
                #[cfg(not(windows))]
                let result = {
                    let _ = dir;
                    professional::run(op)
                };
                bus.edit(|v| {
                    let mut result = result;
                    // Failed status probes must not imply successful revocation.
                    if !result.available {
                        result.system =
                            v.professional.system || matches!(op, ProOperation::EnableSystem);
                        result.enabled = v.professional.enabled;
                    }
                    v.professional = result;
                });
                if matches!(op, ProOperation::Refresh) {
                    let _ = refreshed.try_send(());
                }
            });
        }
    }

    fn edit(&self, f: impl FnOnce(&mut View)) {
        {
            let mut view = self.view.lock().unwrap();
            f(&mut view);
        }
        let _ = self.changed.try_send(());
    }
    fn warn(&self, text: impl Into<String>) {
        self.edit(|v| v.warning = text.into());
    }
}

pub struct Runtime {
    input_slot: Option<Arc<()>>,
    companion: bool,
    state: Arc<Mutex<View>>,
    commands: Option<Sender<Command>>,
    changed: flume::WeakSender<()>,
    discovery: flume::WeakSender<discovery::Request>,
    tablet_settings: Receiver<()>,
    pub updates: Receiver<()>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Runtime {
    pub fn start() -> Self {
        Self::start_worker(false, None)
    }

    /// Independently paired channel. Outbound input requires a live grant
    /// from the main desktop. No clipboard, login service or media workers.
    pub fn start_file_peer() -> Self {
        Self::start_worker(true, None)
    }

    fn start_worker(companion: bool, tablet: Option<tablet::Invitation>) -> Self {
        let (refresh, watch) = flume::bounded(4);
        let discovery = refresh.downgrade();
        let (commands, rx) = flume::bounded(32);
        let (changed, updates) = flume::bounded(1);
        let (history_dirty, dirty) = flume::bounded(1);
        let (saved, tablet_settings) = flume::bounded(1);
        let state = Arc::new(Mutex::new(View {
            tablet: tablet.is_some(),
            tablet_usb: tablet.as_ref().is_some_and(|t| t.usb.is_some()),
            connection: "正在启动…".into(),
            ..View::default()
        }));
        let bus = State {
            view: state.clone(),
            changed,
            history_dirty,
        };
        let changed = bus.changed.downgrade();
        let worker = thread::spawn(move || {
            let result = match tablet {
                Some(invite) => invite.run(rx, &bus),
                None => supervise(rx, dirty, &bus, companion, refresh, watch, saved),
            };
            if let Err(e) = result {
                bus.edit(|v| {
                    v.already_running = matches!(
                        e.downcast_ref::<std::fs::TryLockError>(),
                        Some(std::fs::TryLockError::WouldBlock)
                    );
                    v.connection = "服务已停止".into();
                    v.port = 0;
                    v.reset_session();
                    v.warning = e.to_string();
                });
            }
        });
        Self {
            input_slot: Some(Arc::new(())),
            companion,
            state,
            commands: Some(commands),
            discovery,
            changed,
            updates,
            tablet_settings,
            worker: Some(worker),
        }
    }
    /// A pending target selection, armed edge, or live grant holds a clone.
    /// Reject parking until all are gone, even between helper acknowledgments.
    pub fn set_pc_file_only(&mut self, files_only: bool) -> bool {
        if !self.companion || self.state.lock().unwrap().tablet {
            return false;
        }
        match (&self.input_slot, files_only) {
            (Some(slot), true) if Arc::strong_count(slot) == 1 => self.input_slot = None,
            (None, false) => self.input_slot = Some(Arc::new(())),
            _ => return false,
        }
        true
    }

    pub fn select_input_target(
        &self,
        session: u64,
        target: Option<(&Runtime, u64, twindesk_core::crossing::Side)>,
    ) -> Result<()> {
        self.target(session, target, None, Action::SelectTarget)
    }

    pub fn arm_input_edge(
        &self,
        session: u64,
        target: Option<(&Runtime, u64, twindesk_core::crossing::Side)>,
    ) -> Result<()> {
        self.target(session, target, None, |target| {
            Action::ArmTarget(target, false, false)
        })
    }

    pub fn arm_peer_shortcut(
        &self,
        session: u64,
        target: (&Runtime, u64, twindesk_core::crossing::Side),
    ) -> Result<()> {
        self.target(session, Some(target), None, |target| {
            Action::ArmTarget(target, true, false)
        })
    }

    /// Enable pointer-only switching for an already armed shortcut pair.
    pub fn arm_peer_through(
        &self,
        session: u64,
        target: (&Runtime, u64, twindesk_core::crossing::Side),
    ) -> Result<()> {
        {
            let view = self.state.lock().unwrap();
            anyhow::ensure!(
                view.peer_shortcut
                    && view.session == session
                    && view.mode == Mode::Home
                    && !view.alternate_input,
                "请先返回本机并启用互切"
            );
        }
        self.target(session, Some(target), None, |target| {
            Action::ArmTarget(target, true, true)
        })
    }

    /// The direction is chosen by a local click for the current tablet only.
    /// It is never restored on reconnect or inherited by an edge grant.
    pub fn control_tablet(
        &self,
        session: u64,
        target: (&Runtime, u64, twindesk_core::crossing::Side),
        direction: TabletControl,
    ) -> Result<()> {
        self.target(session, Some(target), Some(direction), Action::SelectTarget)
    }

    fn target(
        &self,
        session: u64,
        target: Option<(&Runtime, u64, twindesk_core::crossing::Side)>,
        tablet_control: Option<TabletControl>,
        action: fn(Option<InputTarget>) -> Action,
    ) -> Result<()> {
        anyhow::ensure!(!self.companion, "请从主连接切换键鼠");
        let selection = if let Some((peer, epoch, side)) = target {
            let view = peer.state.lock().unwrap();
            anyhow::ensure!(
                peer.companion
                    && view.session == epoch
                    && view.peer.is_some()
                    && view.mode == Mode::Home
                    && !view.alternate_input,
                "目标连接已改变"
            );
            if let Some(direction) = tablet_control {
                anyhow::ensure!(view.tablet, "请选择已连接的平板");
                anyhow::ensure!(
                    direction != TabletControl::Take || view.tablet_ready,
                    "平板尚未允许键鼠控制，请检查平板上的光标与无障碍设置。"
                );
            }
            Some(InputTarget {
                slot: peer
                    .input_slot
                    .clone()
                    .context("额外电脑当前仅用于发送文件")?,
                tablet_control,
                session: epoch,
                side,
                commands: peer
                    .commands
                    .as_ref()
                    .context("额外连接已关闭")?
                    .downgrade(),
            })
        } else {
            None
        };
        self.submit(Command::Act(session, action(selection)))
    }

    /// Avoid cloning transfer history, messages or preview frames for the sidebar.
    pub fn tablet_chat_badge(&self) -> (bool, usize) {
        let v = self.state.lock().unwrap();
        if !v.tablet
            || v.peer.is_none()
            || v.alternate_input
            || v.tablet_reverse
            || v.mode != Mode::Home
        {
            return (false, 0);
        }
        (v.chat.invited() || v.chat.open(), v.chat.unread)
    }
    pub fn snapshot(&self) -> View {
        self.state.lock().unwrap().clone()
    }
    pub fn shutdown(&mut self) -> Option<thread::JoinHandle<()>> {
        self.commands.take();
        self.worker.take()
    }
    pub fn submit(&self, command: Command) -> Result<()> {
        self.commands
            .as_ref()
            .context("服务已停止")?
            .try_send(command)
            .map_err(|e| {
                anyhow::anyhow!(match e {
                    flume::TrySendError::Full(_) => "操作太快，请稍后重试",
                    flume::TrySendError::Disconnected(_) => "服务已停止",
                })
            })
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(worker) = self.shutdown() {
            let _ = worker.join();
        }
    }
}

// New six-digit consent is a new trust relationship, even if a peer
// presents the same device ID. Revoke before committing that pairing.
fn clear_grants(dir: &std::path::Path, prefs: &mut Preferences, state: &State) -> bool {
    let mut revoked = prefs.clone();
    revoked.revoke_shares();
    if revoked != *prefs {
        if revoked.save(dir).is_err() {
            state.warn("无法清除共享授权，请检查配置目录权限");
            return false;
        }
        *prefs = revoked;
        state.edit(|v| v.settings = Arc::new(prefs.clone()));
    }
    true
}

fn supervise(
    commands: Receiver<Command>,
    dirty: Receiver<()>,
    state: &State,
    companion: bool,
    refresh: Sender<discovery::Request>,
    watch: Receiver<discovery::Request>,
    saved: Sender<()>,
) -> Result<()> {
    let (dir, _lock) = settings::profile(companion)?;
    let mut prefs = Preferences::load(&dir)?;
    if companion {
        prefs.clipboard = false;
        prefs.file_clipboard = false;
        prefs.receive_files = false;
        prefs.save_history = false;
        prefs.auto_reconnect = false;
        prefs.direct_only = false;
    }
    let clear_recent = || {
        if recent::remove_saved(&dir).is_err() {
            state.warn("无法删除加密剪贴板记录，请检查配置目录权限");
        }
    };
    if !prefs.recent.save {
        clear_recent();
    }
    let history = if prefs.save_history {
        history::load(&dir)
    } else {
        history::save(&dir, &History::default())
            .unwrap_or_else(|_| state.warn("无法清除本机传输记录"));
        History::default()
    };
    let save_history = || {
        let snapshot = state.view.lock().unwrap().history.clone();
        if history::save(&dir, &snapshot).is_err() {
            state.warn("无法更新本机传输记录，请检查配置目录权限");
        }
    };
    if cfg!(windows) && !companion {
        let status = professional::run(ProOperation::Refresh);
        state.edit(|v| v.professional = status);
    }
    let name = prefs.local_name(companion)?;
    let port = if companion {
        0
    } else {
        std::env::var("TWINDESK_PORT")
            .unwrap_or_else(|_| "47800".into())
            .parse()
            .context("无效的 TWINDESK_PORT")?
    };
    let helper_installed = settings::helper().is_file();
    state.edit(|v| {
        v.settings = Arc::new(prefs.clone());
        v.history = history;
        v.name = name.clone();
        v.helper_installed = helper_installed;
    });
    let config = link::Config {
        auto_reconnect: prefs.auto_reconnect,
        direct_only: prefs.direct_only,
        dir: dir.clone(),
        name: name.clone(),
        port,
    };
    let (control, ctrl_rx) = flume::bounded(16);
    let (events, rx) = flume::bounded(32);
    let network = thread::spawn(move || link::run(config, ctrl_rx, events));
    if !companion {
        tablet::refresh(state, None);
    }
    let mut listener = None;
    let outbox = (!companion).then(|| outbox::Worker::start(dir.clone(), state.clone()));
    let mut phone = (!companion).then(|| phone::Manager::new(dir.join("phone-peer"), state));
    let mut active: Option<Active> = None;
    let mut own_id = String::new();
    let mut current_peer: Option<String> = None;
    let mut generation = 0;
    let mut pending_service = None::<(ProOperation, std::time::Instant, Sender<()>)>;
    let (refreshed, refresh_done) = flume::bounded(1);
    #[cfg(windows)]
    let _service_watch = if companion
        || std::env::var_os("TWINDESK_HELPER").is_some()
        || std::env::var_os("TWINDESK_PROFILE").is_some()
        || !state.view.lock().unwrap().professional.available
    {
        None
    } else {
        state.watch_service(dir.clone(), refreshed.clone())
    };
    let mut code = None;
    let resume = twindesk_files::ResumeStore::load(&dir).unwrap_or_else(|_| {
        state.warn(if cfg!(target_os = "macos") {
            "无法载入上次文件传输，请检查配置目录和系统钥匙串"
        } else {
            "无法载入上次文件传输，请检查配置目录"
        });
        // A damaged record was consumed. Keep journaling future transfers.
        twindesk_files::ResumeStore::load(&dir).unwrap_or_default()
    });
    let mut flush = None;
    enum Next {
        Ui(Command),
        Link(link::Event),
        ServiceRefreshed,
        Dirty,
        Stop,
    }
    while !commands.is_disconnected() {
        let selector = flume::Selector::new()
            .recv(&commands, |r| r.map(Next::Ui).unwrap_or(Next::Stop))
            .recv(&rx, |r| r.map(Next::Link).unwrap_or(Next::Stop))
            .recv(&refresh_done, |_| Next::ServiceRefreshed)
            .recv(&dirty, |_| Next::Dirty);
        if pending_service
            .as_ref()
            .is_some_and(|(_, deadline, _)| std::time::Instant::now() >= *deadline)
        {
            pending_service = None;
            state.edit(|v| {
                v.professional.busy = false;
                v.professional.message = "断开连接超时，未更改服务，请重试".into();
            });
        }
        let deadline = flush
            .into_iter()
            .chain(pending_service.as_ref().map(|(_, at, _)| *at))
            .min();
        let next = if let Some(deadline) = deadline {
            if flush.is_some_and(|at| std::time::Instant::now() >= at) {
                save_history();
                flush = None;
                continue;
            }
            let Ok(event) = selector.wait_deadline(deadline) else {
                continue;
            };
            event
        } else {
            selector.wait()
        };
        let send = |cmd| {
            if control.try_send(cmd).is_err() {
                state.warn("连接服务繁忙，请稍后重试");
                return false;
            }
            true
        };
        match next {
            Next::Stop => break,
            Next::ServiceRefreshed =>
            {
                #[cfg(windows)]
                if let Some(a) = &active {
                    let _ = a.send(active::Request::RefreshInput);
                }
            }
            Next::Dirty => {
                flush.get_or_insert_with(|| {
                    std::time::Instant::now() + std::time::Duration::from_millis(650)
                });
            }
            Next::Ui(cmd) => match cmd {
                Command::Professional(_) | Command::Save(..) if companion => {
                    state.warn("请在主连接修改设置或管理登录服务");
                }
                Command::Professional(op) => {
                    if !matches!(op, ProOperation::Refresh) {
                        // The UI can be idle while a login is already in
                        // progress. Wait for the actual worker to quiesce.
                        let ready = {
                            let v = state.view.lock().unwrap();
                            State::service_ready(&v, op)
                        };
                        if let Err(message) = ready {
                            if !message.is_empty() {
                                state.warn(message);
                            }
                            continue;
                        }
                        state.edit(|v| {
                            v.professional.busy = true;
                            v.professional.message = "正在断开当前连接…".into();
                        });
                        let (pause, until) = flume::bounded(0);
                        if send(link::Command::Maintenance(until)) {
                            pending_service = Some((
                                op,
                                std::time::Instant::now() + std::time::Duration::from_secs(10),
                                pause,
                            ));
                        } else {
                            state.edit(|v| {
                                v.professional.busy = false;
                                v.professional.message = "断开连接失败，未更改服务，请重试".into();
                            });
                        }
                    } else {
                        state.manage_service(op, dir.clone(), None, refreshed.clone());
                    }
                }
                Command::ClearHistory => {
                    state.edit(|v| {
                        v.history = History::default();
                        v.clear_received();
                    });
                    save_history();
                }
                Command::Refresh => {
                    let _ = refresh.try_send(discovery::Request::Refresh);
                }
                Command::Outbox(revision, edit) => {
                    if let Some(outbox) = &outbox {
                        state.edit(|v| outbox.edit(v, revision, edit));
                    }
                }
                Command::Phone(epoch, action) => {
                    if let Some(phone) = &mut phone {
                        phone.handle(epoch, action, state, &refresh);
                    }
                }
                Command::ForgetTablet(binding) if !companion => {
                    tablet::refresh(state, Some(binding))
                }
                Command::ForgetTablet(_) | Command::ResendTablet => {}
                Command::ProbeMobile(ip) => {
                    let available = {
                        let v = state.view.lock().unwrap();
                        !companion
                            && v.settings.multi_device
                            && v.mobile_search_available()
                            && v.mode == Mode::Home
                            && !v.alternate_input
                            && !v.professional.busy
                            && v.code.is_none()
                            && !v.addresses.contains(&ip)
                            && discovery::mobile_target(ip)
                    };
                    if available
                        && refresh
                            .try_send(discovery::Request::ProbeMobile(ip))
                            .is_err()
                    {
                        state.warn("发现服务繁忙，请稍后重试");
                    }
                }
                Command::InviteMobile(id, address) => {
                    let idle = {
                        let v = state.view.lock().unwrap();
                        !companion
                            && !prefs.direct_only
                            && !v.professional.busy
                            && !v.phone.active
                            && v.phone.paired.as_ref().is_none_or(|p| p.id != id)
                            && v.mode == Mode::Home
                            && !v.alternate_input
                            && v.peer.is_none()
                            && v.code.is_none()
                            && v.paired.as_ref().is_none_or(|p| p.id == id)
                    };
                    if idle
                        && refresh
                            .try_send(discovery::Request::InviteMobile(id, address))
                            .is_err()
                    {
                        state.warn("发现服务繁忙，请稍后重试");
                    }
                }
                Command::Usb(request) => {
                    let blocked = {
                        let v = state.view.lock().unwrap();
                        companion
                            || v.usb_opening
                            || v.professional.busy
                            || v.alternate_input
                            || v.mode != Mode::Home
                            || v.code.is_some()
                            || v.peer.is_some()
                    };
                    if blocked || pending_service.is_some() {
                        state.warn("请先结束当前连接或操作，再使用 USB 串口");
                        continue;
                    }
                    send(link::Command::Usb(request));
                }
                Command::Connect(a) => {
                    if state.view.lock().unwrap().professional.busy {
                        state.warn("正在管理登录与 UAC 服务，请稍后重新连接");
                        continue;
                    }
                    send(link::Command::Connect(a));
                }
                Command::Confirm(shown) if code.as_ref() == Some(&shown) => {
                    if state.pairing_locked() {
                        send(link::Command::Cancel);
                        state.warn("请先刷新登录服务状态并撤销登录屏幕授权");
                        continue;
                    }
                    if !clear_grants(&dir, &mut prefs, state) {
                        send(link::Command::Cancel);
                        continue;
                    }
                    resume.clear();
                    if !send(link::Command::Confirm(shown)) {
                        continue;
                    }
                    code = None;
                    state.edit(|v| {
                        v.code = None;
                        v.connection = "等待对方确认…".into()
                    });
                }
                Command::Confirm(_) => state.warn("配对码已更换，请重新核对"),
                Command::Cancel | Command::Disconnect | Command::Forget => {
                    if matches!(cmd, Command::Forget) && state.pairing_locked() {
                        state.warn("请先在「登录与 UAC」关闭登录屏幕授权，再忘记设备");
                        continue;
                    }
                    if matches!(cmd, Command::Forget) {
                        if !clear_grants(&dir, &mut prefs, state) {
                            continue;
                        }
                        // Even if the network queue fills, stop serving old
                        // grants as soon as revocation has been persisted.
                        active.take();
                        current_peer = None;
                        resume.clear();
                    }
                    if send(match cmd {
                        Command::Cancel => link::Command::Cancel,
                        Command::Disconnect => link::Command::Disconnect,
                        _ => link::Command::Forget,
                    }) {
                        active.take();
                        current_peer = None;
                        resume.clear();
                        #[cfg(target_os = "macos")]
                        if matches!(cmd, Command::Forget) {
                            unlock::forget(&dir);
                        }
                        code = None;
                        state.edit(|v| v.code = None);
                    }
                }
                Command::Act(epoch, action) => {
                    // Invalidate before dispatch: a disconnect can drop either queue
                    // before the file worker sees the cancellation.
                    let cancel = matches!(action, Action::CancelFiles) && epoch == generation;
                    let reset = cancel.then(|| resume.clear());
                    if let Some(a) = &active
                        && epoch == generation
                    {
                        if a.send(active::Request::Act(action, reset)).is_err() {
                            if cancel {
                                send(link::Command::Disconnect);
                                active.take();
                                resume.clear();
                            }
                            state.warn("会话繁忙或已结束");
                        }
                    } else {
                        state.warn("连接已改变，请重新操作");
                    }
                }
                Command::Save(epoch, next) => {
                    let mut next = *next;
                    if epoch != generation || next.sharing_peer != prefs.sharing_peer {
                        state.edit(|v| {
                            v.save_revision += 1;
                            v.warning = "设备已切换，请重新更改设置".into();
                        });
                        continue;
                    }
                    if next.side != prefs.side
                        || next.companion_side != prefs.companion_side
                        || !next.mouse
                        || !next.drive
                        || !next.multi_device
                    {
                        next.tablet_edge = None;
                    }
                    if next.tablet_edge != prefs.tablet_edge
                        && let Some(key) = next.tablet_edge
                        && !state.view.lock().unwrap().may_remember_tablet_edge(key)
                    {
                        state.edit(|v| {
                            v.save_revision += 1;
                            v.warning = "平板或触边授权已改变，请重新启用触边".into();
                        });
                        continue;
                    }
                    let change_route = next.direct_only != prefs.direct_only;
                    if change_route
                        && (active.is_some()
                            || code.is_some()
                            || pending_service.is_some()
                            || state.view.lock().unwrap().usb_opening)
                    {
                        state.edit(|v| {
                            v.save_revision += 1;
                            v.warning = "请先断开主连接或取消配对，再切换直连模式".into();
                        });
                        continue;
                    }
                    if next.folders != prefs.folders || next.device != prefs.device {
                        if state.view.lock().unwrap().mode != Mode::Home {
                            state.edit(|v| {
                                v.save_revision += 1;
                                v.warning = "将键鼠切回本机后才能更改授权".into();
                            });
                            continue;
                        }
                        let Some(id) = current_peer
                            .as_ref()
                            .filter(|_| active.is_some())
                            .or(prefs.sharing_peer.as_ref())
                        else {
                            state.edit(|v| {
                                v.save_revision += 1;
                                v.warning = "请先连接要授权的设备，再设置共享目录或设备功能".into();
                            });
                            continue;
                        };
                        next.sharing_peer = Some(id.clone());
                    }
                    #[cfg(windows)]
                    if state.view.lock().unwrap().professional.busy {
                        state.edit(|v| {
                            v.save_revision += 1;
                            v.warning = "请在登录服务操作完成后再修改设置".into();
                        });
                        continue;
                    }
                    if (next.send_files != prefs.send_files
                        || next.receive_files != prefs.receive_files
                        || next.directory != prefs.directory)
                        && let Some(phone) = &mut phone
                    {
                        phone.close();
                    }
                    if next.save(&dir).is_err() {
                        if active.is_some() {
                            send(link::Command::Disconnect);
                            active.take();
                        }
                        resume.clear();
                        state.edit(|v| {
                            v.save_revision += 1;
                            v.warning = "无法保存设置，请检查目录和权限".into();
                        });
                        continue;
                    }
                    if change_route {
                        // Do not acknowledge a route switch the session worker never received.
                        if control
                            .send_timeout(
                                link::Command::DirectOnly(next.direct_only),
                                std::time::Duration::from_millis(250),
                            )
                            .is_err()
                        {
                            let reverted = prefs.save(&dir).is_ok();
                            state.edit(|v| {
                                v.save_revision += 1;
                                v.warning = if reverted {
                                    "连接服务繁忙，请稍后重试"
                                } else {
                                    "直连设置未生效，请重启并核对设置"
                                }
                                .into();
                            });
                            continue;
                        }
                        let _ = refresh.try_send(discovery::Request::Refresh);
                    }
                    let reset = (prefs.directory != next.directory
                        || prefs.send_files && !next.send_files
                        || prefs.receive_files && !next.receive_files)
                        .then(|| resume.clear());
                    let clear = prefs.save_history && !next.save_history;
                    let clear_clipboard = prefs.recent.save && !next.recent.save;
                    if next.auto_reconnect != prefs.auto_reconnect {
                        send(link::Command::AutoReconnect(next.auto_reconnect));
                    }
                    prefs = next;
                    let helper_installed = settings::helper().is_file();
                    state.edit(|v| {
                        v.save_revision += 1;
                        if clear || !prefs.receive_files || v.settings.directory != prefs.directory
                        {
                            v.clear_received();
                        }
                        v.settings = Arc::new(prefs.clone());
                        if clear {
                            v.history = History::default();
                        }
                        v.warning.clear();
                        v.helper_installed = helper_installed;
                        if v.tablet_active {
                            // Coalesce saves. The tablet reads the current preferences
                            // under this same lock, never an outdated queued copy.
                            let _ = saved.try_send(());
                        }
                    });
                    if clear {
                        save_history();
                    }
                    if clear_clipboard && active.is_none() {
                        clear_recent();
                    }
                    if let Some(a) = &active
                        && a.send(active::Request::Save(Box::new(prefs.clone()), reset))
                            .is_err()
                    {
                        state.warn("设置同步失败，已中断会话");
                        send(link::Command::Disconnect);
                        active.take();
                        resume.clear();
                    }
                }
            },
            Next::Link(event) => match event {
                link::Event::Stats(stats) => state.edit(|v| v.stats = stats),
                link::Event::Ready { id, port, fp } => {
                    own_id = id.clone();
                    state.edit(|v| {
                        v.port = port;
                        v.identity = id.clone();
                        v.connection = "等待连接".into()
                    });
                    if !companion && listener.is_none() {
                        let (name, watch, bus) = (name.clone(), watch.clone(), state.clone());
                        let reconnect = control.clone();
                        listener = Some(thread::spawn(move || {
                            if discovery::watch(id, name, fp, port, watch, |devices, addresses| {
                                let _ =
                                    reconnect.try_send(link::Command::Discovered(devices.clone()));
                                bus.edit(|v| {
                                    v.nearby = devices;
                                    v.addresses = addresses.keys().copied().collect();
                                    v.direct_adapters = addresses
                                        .iter()
                                        .filter(|(ip, _)| ip.is_link_local())
                                        .map(|(ip, name)| {
                                            (*ip, twindesk_session::display_name(name, ""))
                                        })
                                        .collect();
                                })
                            })
                            .is_err()
                            {
                                bus.edit(|v| {
                                    v.discovery_error = Some(
                                        "发现服务不可用，请手动输入 IP 地址或检查 UDP 端口".into(),
                                    )
                                });
                            }
                        }));
                    }
                }
                link::Event::Paired(peer) => {
                    // A re-pair can keep the same device ID. Invalidate old
                    // resume entries even if the caller did not issue Forget.
                    // The first pairing report follows cold-start journal load.
                    let changed = {
                        let old = state.view.lock().unwrap();
                        old.pairing_loaded
                            && old.paired.as_ref().map(|p| p.binding)
                                != peer.as_ref().map(|p| p.binding)
                    };
                    if changed || peer.is_none() {
                        resume.clear();
                    }
                    if let (Some(phone), Some(p)) = (&mut phone, &peer) {
                        phone.primary_paired(&p.id);
                    }
                    state.edit(|v| {
                        v.paired = peer;
                        if let Some(outbox) = &outbox {
                            outbox.bind(v);
                        }
                        v.pairing_loaded = true;
                    });
                }
                link::Event::Code { name, code: digits } => {
                    if state.pairing_locked() {
                        send(link::Command::Cancel);
                        state.warn("更换配对前，请先关闭登录屏幕授权");
                        continue;
                    }
                    code = Some(digits.clone());
                    state.edit(|v| v.code = Some((name, digits)));
                }
                link::Event::UsbOpening { guest } => state.edit(|v| {
                    v.usb_opening = true;
                    v.connection = if guest {
                        "正在连接 USB 串口…"
                    } else {
                        "正在等待 USB 连接，请在另一端点击「发起连接」"
                    }
                    .into();
                }),
                link::Event::Status(text) => state.edit(|v| v.connection = text),
                link::Event::Connected {
                    name,
                    id,
                    lan,
                    direct,
                    usb,
                    binary,
                    input_lane,
                    fast_files,
                    input_outgoing,
                    outgoing,
                    incoming,
                } => {
                    if prefs.direct_only && direct.is_none() && !usb {
                        // An ordinary login can race an offline mode change.
                        // Do not construct business workers for that connection.
                        send(link::Command::Disconnect);
                        continue;
                    }
                    if pending_service.is_some() {
                        // Maintenance is already queued. Sending Disconnect
                        // here would cancel the subsequent automatic recovery.
                        continue;
                    }
                    active.take();
                    code = None;
                    generation += 1;
                    current_peer = Some(id.clone());
                    if prefs.sharing_peer.as_ref() != Some(&id)
                        && !clear_grants(&dir, &mut prefs, state)
                    {
                        send(link::Command::Disconnect);
                        current_peer = None;
                        continue;
                    }
                    state.edit(|v| {
                        v.reset_session();
                        v.settings = Arc::new(prefs.clone());
                        v.peer = Some(name);
                        v.connection = "已连接".into();
                        let path = if usb {
                            "USB 串口直连".to_owned()
                        } else if let Some(ip) = direct {
                            format!("链路本地直连 · {ip}")
                        } else if lan {
                            "局域网".to_owned()
                        } else {
                            "直连".to_owned()
                        };
                        v.transport = format!(
                            "{path} · {}",
                            if binary {
                                "加密二进制"
                            } else {
                                "加密 WSS"
                            }
                        );
                        if input_lane {
                            v.transport.push_str(" · 已协商 tdv2");
                        }
                        if let Some(fx) = fast_files {
                            v.transport
                                .push_str(if input_lane { " / " } else { " · 已协商 " });
                            v.transport.push_str(fx);
                        }
                        v.session = generation;
                        v.warning.clear();
                    });
                    active = Some(Active::start(
                        active::Session {
                            companion,
                            input_outgoing,
                            profile: dir.clone(),
                            local_id: own_id.clone(),
                            peer_id: id,
                            resume: resume.clone(),
                            #[cfg(any(target_os = "macos", windows))]
                            lan,
                        },
                        prefs.clone(),
                        state.clone(),
                        outgoing,
                        incoming,
                    ));
                }
                link::Event::Disconnected(text) => {
                    active.take();
                    // A disconnect can overtake a queued settings change.
                    if !prefs.recent.save {
                        clear_recent();
                    }
                    current_peer = None;
                    code = None;
                    state.edit(|v| {
                        v.reset_session();
                        v.connection = text;
                    });
                }
                link::Event::MaintenanceReady(until) => {
                    if !until.is_disconnected()
                        && let Some((op, _, pause)) = pending_service.take()
                    {
                        state.edit(|v| v.professional.busy = false);
                        state.manage_service(op, dir.clone(), Some(pause), refreshed.clone());
                    }
                }
            },
        }
    }
    drop(rx);
    // Discovery still holds another command sender during shutdown. Signal
    // the network before dropping business channels so a host can send 1012.
    let _ = control.send_timeout(
        link::Command::Shutdown,
        std::time::Duration::from_millis(100),
    );
    drop(control);
    drop(phone);
    drop(refresh);
    drop(active);
    if let Some(outbox) = outbox {
        outbox.finish();
    }
    if !prefs.recent.save {
        clear_recent();
    }
    if resume.shutdown(&dir).is_err() {
        state.warn(if cfg!(target_os = "macos") {
            "无法保存文件传输断点，请检查配置目录空间和系统钥匙串"
        } else {
            "无法保存文件传输断点，请检查配置目录空间"
        });
    }
    if flush.is_some() || !dirty.is_empty() {
        save_history();
    }
    if let Some(t) = listener {
        let _ = t.join();
    }
    network
        .join()
        .map_err(|_| anyhow::anyhow!("网络服务意外终止"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parked_pc_cannot_accept_an_input_grant_and_pending_grants_prevent_parking() {
        fn runtime(companion: bool) -> (Runtime, Receiver<Command>) {
            let (tx, rx) = flume::bounded(2);
            let runtime = Runtime {
                companion,
                input_slot: Some(Arc::new(())),
                state: Arc::new(Mutex::new(View {
                    session: 1,
                    peer: Some("desktop".into()),
                    ..Default::default()
                })),
                commands: Some(tx),
                discovery: flume::bounded(1).0.downgrade(),
                changed: flume::bounded(1).0.downgrade(),
                tablet_settings: flume::bounded(1).1,
                updates: flume::bounded(1).1,
                worker: None,
            };
            (runtime, rx)
        }
        let (mut main, queue) = runtime(false);
        let (mut pc, _pc_queue) = runtime(true);
        let select = |pc: &Runtime| {
            main.select_input_target(1, Some((pc, 1, twindesk_core::crossing::Side::Right)))
        };
        assert!(select(&pc).is_ok());
        assert!(!pc.set_pc_file_only(true));
        drop(queue.try_recv().unwrap());
        assert!(pc.set_pc_file_only(true));
        assert!(select(&pc).is_err() && queue.is_empty());
        assert!(pc.set_pc_file_only(false));
        assert!(select(&pc).is_ok());
        assert!(!main.set_pc_file_only(true));
    }

    #[test]
    fn progress_snapshots_share_settings_until_the_next_edit() {
        let mut current = View::default();
        Arc::make_mut(&mut current.settings)
            .device
            .send_apps
            .insert("Example".into());
        let previous = current.clone();
        current.sending = true;
        assert!(Arc::ptr_eq(&previous.settings, &current.settings));
        Arc::make_mut(&mut current.settings)
            .device
            .send_apps
            .clear();
        assert!(previous.settings.device.send_apps.contains("Example"));
        assert!(current.settings.device.send_apps.is_empty());
    }

    #[test]
    fn companion_ignores_desktop_messages_and_refuses_incoming_files() {
        use serde_json::json;
        use std::time::{Duration, Instant};
        let profile = tempfile::tempdir().unwrap();
        let prefs = Preferences {
            directory: profile.path().to_owned(),
            receive_files: true,
            clipboard: true,
            ..Default::default()
        };
        let state = State {
            view: Arc::new(Mutex::new(View::default())),
            changed: flume::bounded(1).0,
            history_dirty: flume::bounded(1).0,
        };
        let (incoming, rx) = flume::bounded(8);
        let (tx, outgoing) = flume::bounded(16);
        let active = Active::start(
            active::Session {
                input_outgoing: tx.clone(),
                companion: true,
                profile: profile.path().to_owned(),
                local_id: "local".into(),
                peer_id: "peer".into(),
                resume: Default::default(),
                #[cfg(any(target_os = "macos", windows))]
                lan: true,
            },
            prefs,
            state.clone(),
            tx,
            rx,
        );
        for message in [
            json!({"t":"device.hello","desktop":1,"tdChat":1}),
            json!({"t":"td.chat.ready","id":"ab".repeat(16)}),
            json!({"t":"media.hello","desktop":1}),
            json!({"t":"clip","text":"ignored"}),
            json!({"t":"file.offer","id":"probe","name":"item","size":3}),
        ] {
            incoming.send(message).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let msg = outgoing.recv_deadline(deadline).unwrap();
            let kind = msg["t"].as_str().unwrap();
            if kind == "kvm.policy" {
                assert_eq!(msg["drive"], false);
                assert_eq!(msg["driven"], false);
                continue;
            }
            assert!(kind.starts_with("file.") || kind.starts_with("files."));
            if kind == "file.refuse" {
                assert_eq!(msg["id"], "probe");
                break;
            }
        }
        assert!(!state.view.lock().unwrap().chat.supported);
        // Exercise grant and revocation without starting a system helper.
        // Linux has a concurrent primary-session test using the same slot.
        #[cfg(not(target_os = "linux"))]
        {
            let settings = Preferences {
                mouse: false,
                keyboard: false,
                drive: false,
                driven: false,
                ..Default::default()
            }
            .input();
            let (revoke, revoked) = flume::bounded(0);
            let (released_tx, released) = flume::bounded(0);
            let grant = InputGrant {
                _slot: Arc::new(()),
                tablet_reverse: false,
                take_now: false,
                handoff: None,
                settings: Box::new(settings),
                revoked,
                _released: released_tx,
            };
            active
                .send(active::Request::Act(Action::AcquireTarget(grant), None))
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !state.view.lock().unwrap().alternate_input {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(revoke);
            assert_eq!(
                released.recv_timeout(Duration::from_secs(3)),
                Err(flume::RecvTimeoutError::Disconnected)
            );
            assert!(!state.view.lock().unwrap().alternate_input);
        }
        drop(active);
        assert!(outgoing.is_disconnected());
        assert_eq!(std::fs::read_dir(profile.path()).unwrap().count(), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_file_session_survives_unsupported_desktop_messages() {
        use serde_json::json;
        use std::time::{Duration, Instant};

        let profile = tempfile::tempdir().unwrap();
        let prefs = Preferences {
            directory: profile.path().to_owned(),
            receive_files: true,
            mouse: false,
            keyboard: false,
            // Never replace the developer's clipboard when DISPLAY is set.
            clipboard: false,
            edge_drag: true,
            ..Preferences::default()
        };
        let state = State {
            view: Arc::new(Mutex::new(View::default())),
            changed: flume::bounded(1).0,
            history_dirty: flume::bounded(1).0,
        };
        let (incoming, rx) = flume::bounded(8);
        let (tx, outgoing) = flume::bounded(32);
        let active = Active::start(
            active::Session {
                input_outgoing: tx.clone(),
                companion: false,
                profile: profile.path().to_owned(),
                local_id: "one".into(),
                peer_id: "two".into(),
                resume: Default::default(),
            },
            prefs,
            state,
            tx,
            rx,
        );
        for message in [
            json!({"t":"clip","text":"ignored"}),
            json!({"t":"device.hello","desktop":1}),
            json!({"t":"file.offer","id":"probe","name":"item","size":3}),
        ] {
            incoming.send(message).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let message = outgoing.recv_deadline(deadline).unwrap();
            if message["t"] == "file.accept" {
                assert_eq!(message["id"], "probe");
                break;
            }
        }
        drop(active);
        assert!(outgoing.is_disconnected());
        assert_eq!(std::fs::read_dir(profile.path()).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn service_start_after_setup_requires_a_verified_refresh() {
        let mut pro = ProStatus {
            available: true,
            enabled: true,
            system: true,
            ..Default::default()
        };
        assert!(!State::service_changed(&pro, None));
        assert!(!State::service_changed(&pro, Some(false)));
        assert!(State::service_changed(&pro, Some(true)));
        pro.active = true;
        assert!(!State::service_changed(&pro, Some(true)));
        assert!(State::service_changed(&pro, Some(false)));
        pro.busy = true;
        assert!(!State::service_changed(&pro, Some(false)));
        pro.busy = false;
        pro.active = false;
        pro.enabled = false;
        assert!(!State::service_changed(&pro, Some(true)));
    }

    #[cfg(windows)]
    #[test]
    fn service_changes_require_local_control_and_machine_pairing() {
        let mut v = View::default();
        v.professional.available = true;
        v.peer = Some("peer".into());
        assert!(State::service_ready(&v, ProOperation::Enable).is_ok());
        assert!(State::service_ready(&v, ProOperation::EnableSystem).is_err());
        v.mode = Mode::Driven;
        assert!(State::service_ready(&v, ProOperation::Enable).is_err());
        assert!(State::service_ready(&v, ProOperation::Disable).is_err());
        v.mode = Mode::Home;
        v.professional.busy = true;
        assert!(State::service_ready(&v, ProOperation::Enable).is_err());
    }

    #[test]
    fn pairing_replacement_clears_grants_across_restart_without_resetting_local_choices() {
        let profile = tempfile::tempdir().unwrap();
        let share = profile.path().join("shared");
        std::fs::create_dir(&share).unwrap();
        let mut prefs: Preferences =
            serde_json::from_str(r#"{"mouse":false,"clipboard":true}"#).unwrap();
        assert!(prefs.auto_reconnect && !prefs.auto_update && !prefs.recent.save);
        prefs.sharing_peer = Some("previous".to_string());
        prefs.device.allow_power = true;
        prefs.device.send_notifications = true;
        prefs.device.send_apps.insert("mail".to_string());
        prefs.folders.select("previous", false, share).unwrap();
        prefs.save(profile.path()).unwrap();
        let state = State {
            view: Arc::new(Mutex::new(View {
                settings: Arc::new(prefs.clone()),
                ..View::default()
            })),
            changed: flume::bounded(1).0,
            history_dirty: flume::bounded(1).0,
        };
        assert!(!clear_grants(
            &profile.path().join("missing"),
            &mut prefs,
            &state
        ));
        assert_eq!(prefs, Preferences::load(profile.path()).unwrap());
        assert!(clear_grants(profile.path(), &mut prefs, &state));
        let restored = Preferences::load(profile.path()).unwrap();
        assert_eq!(*state.view.lock().unwrap().settings, restored);
        assert_eq!(restored.device, device::Settings::default());
        assert_eq!(restored.folders, folders::Settings::default());
        assert!(restored.sharing_peer.is_none());
        assert!(!restored.mouse && restored.clipboard);
    }
}
