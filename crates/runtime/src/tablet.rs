//! A single, explicitly selected Android companion. Neither the main
//! identity nor the file-only phone identity is accepted on this listener.
use super::*;
use anyhow::{bail, ensure};
use std::time::{Duration, Instant};

const RESEND: Duration = Duration::from_secs(3);
const TIMEOUT: Duration = Duration::from_secs(60);

// The session authenticates the invited ID and exact source IP. ADB reverse
// terminates on loopback, which deliberately does not count as a LAN address.
fn valid_path(ip: std::net::Ipv4Addr, tunnel: bool, lan: bool, serial: bool) -> bool {
    !serial
        && if tunnel {
            ip == std::net::Ipv4Addr::LOCALHOST && !lan
        } else {
            !ip.is_loopback() && lan
        }
}

fn profile() -> Result<PathBuf> {
    Ok(settings::profile_dir()?.join("tablet-peer"))
}

// Only the supervisor performs profile I/O. Check the saved generation again
// under the profile lock before honoring a delayed "forget" click.
fn pairing(forget: Option<[u8; 32]>) -> Result<Option<link::Paired>> {
    let dir = profile()?;
    if !dir.try_exists()? {
        return Ok(None);
    }
    let (dir, _lock) = settings::lock_profile(dir)?;
    let paired = link::phone_pair(&dir, false)?;
    if let Some(binding) = forget {
        ensure!(paired.is_some_and(|p| p.binding == binding));
        return link::phone_pair(&dir, true);
    }
    Ok(paired)
}

pub(super) fn refresh(state: &State, forget: Option<[u8; 32]>) {
    if forget.is_some() {
        let v = state.view.lock().unwrap();
        if v.tablet_active || v.mode != Mode::Home || v.alternate_input || v.professional.busy {
            return;
        }
    }
    match pairing(forget) {
        Ok(paired) => state.edit(|v| v.tablet_paired = paired),
        Err(_) => state.warn("无法更新平板配对，请关闭平板连接后重试"),
    }
}

fn eligible(v: &View, id: &str) -> bool {
    v.settings.multi_device
        && v.peer.is_some()
        && v.mode == Mode::Home
        && !v.alternate_input
        && !v.professional.busy
        && !v.via_service
        && v.presentation_until.is_none()
        && v.code.is_none()
        && v.may_add_tablet(id)
        && v.paired.as_ref().is_some_and(|p| p.id != id)
        && v.tablet_paired.as_ref().is_none_or(|p| p.id == id)
}

fn available(v: &View, id: &str, addr: SocketAddrV4) -> bool {
    eligible(v, id)
        && v.nearby.iter().any(|d| {
            d.id == id
                && d.platform == discovery::Platform::Android
                && d.addresses.contains(&addr)
                && !d.invitation_sent
        })
}

fn tablet_preferences(base: &Preferences) -> Preferences {
    let mut prefs = base.clone();
    prefs.revoke_shares();
    prefs.device = Default::default();
    prefs.file_clipboard = false;
    prefs.file_shortcuts = false;
    prefs.driven = false;
    prefs.edge_drag = false;
    prefs.touch_id = false;
    prefs.save_history = false;
    prefs.recent.save = false;
    prefs.auto_reconnect = false;
    prefs.direct_only = false;
    let limits = base.tablet_sharing;
    prefs.send_clip &= limits.send_clip;
    prefs.receive_clip &= limits.receive_clip;
    prefs.pictures &= limits.pictures;
    prefs.send_files &= limits.send_files;
    prefs.receive_files &= limits.receive_files;
    prefs
}

pub(super) struct Invitation {
    pub(super) usb: Option<(tablet_usb::Device, [u8; 32])>,
    id: String,
    addr: SocketAddrV4,
    name: String,
    session: u64,
    prefs: Arc<Preferences>,
    primary: Arc<Mutex<View>>,
    saved: Receiver<()>,
    changed: flume::WeakSender<()>,
    discovery: flume::WeakSender<discovery::Request>,
}

impl Runtime {
    /// Start one independent Android session. Its input bridge cannot drive
    /// the tablet until the active main session explicitly lends its helper.
    pub fn start_tablet(&self, id: String, addr: SocketAddrV4) -> Result<Runtime> {
        self.start_selected_tablet(id, addr, None)
    }

    pub fn start_tablet_usb(
        &self,
        device: tablet_usb::Device,
        binding: [u8; 32],
    ) -> Result<Runtime> {
        let id = self
            .state
            .lock()
            .unwrap()
            .tablet_paired
            .as_ref()
            .filter(|p| p.binding == binding)
            .map(|p| p.id.clone())
            .ok_or_else(|| anyhow::anyhow!("请先在局域网配对平板"))?;
        self.start_selected_tablet(
            id,
            SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 0),
            Some((device, binding)),
        )
    }

    fn start_selected_tablet(
        &self,
        id: String,
        addr: SocketAddrV4,
        usb: Option<(tablet_usb::Device, [u8; 32])>,
    ) -> Result<Runtime> {
        let mut v = self.state.lock().unwrap();
        let ready = match &usb {
            Some((_, binding)) => {
                eligible(&v, &id)
                    && v.tablet_paired
                        .as_ref()
                        .is_some_and(|p| p.binding == *binding)
            }
            None => available(&v, &id, addr),
        };
        ensure!(!self.companion && ready, "平板或主连接已改变，请刷新后重试");
        let invite = Invitation {
            usb,
            id,
            addr,
            name: format!("{} · Tablet", v.name.chars().take(54).collect::<String>()),
            session: v.session,
            prefs: v.settings.clone(),
            primary: self.state.clone(),
            saved: self.tablet_settings.clone(),
            changed: self.changed.clone(),
            discovery: self.discovery.clone(),
        };
        v.tablet_active = true;
        drop(v);
        invite.notify();
        Ok(Self::start_worker(true, Some(invite)))
    }
}

impl Drop for Invitation {
    fn drop(&mut self) {
        let mut main = self.primary.lock().unwrap();
        main.tablet_active = false;
        main.tablet_connected = false;
        drop(main);
        self.notify();
    }
}

impl Invitation {
    fn notify(&self) {
        if let Some(changed) = self.changed.upgrade() {
            let _ = changed.try_send(());
        }
    }

    fn current_settings(&self, connected: bool) -> Option<Arc<Preferences>> {
        let v = self.primary.lock().unwrap();
        (v.tablet_active
            && v.session == self.session
            && v.peer.is_some()
            && !v.via_service
            && v.presentation_until.is_none()
            && (connected || (v.mode == Mode::Home && !v.alternate_input && !v.professional.busy))
            && v.settings.multi_device
            && self.discovery.upgrade().is_some()
            && (Arc::ptr_eq(&v.settings, &self.prefs)
                || (v.settings.base_files() == self.prefs.base_files()
                    && v.settings.base_clipboard() == self.prefs.base_clipboard()
                    && v.settings.mouse == self.prefs.mouse
                    && v.settings.keyboard == self.prefs.keyboard
                    && v.settings.drive == self.prefs.drive
                    && v.settings.driven == self.prefs.driven)))
            .then(|| v.settings.clone())
    }

    fn send(&self, endpoint: &discovery::Endpoint) -> bool {
        let (report, sent) = flume::bounded(1);
        let request =
            discovery::Request::InvitePhone(self.id.clone(), self.addr, endpoint.clone(), report);
        self.current_settings(false).is_some()
            && self
                .discovery
                .upgrade()
                .is_some_and(|s| s.try_send(request).is_ok())
            && sent.recv_timeout(Duration::from_secs(2)).unwrap_or(false)
    }

    pub(super) fn run(mut self, commands: Receiver<Command>, state: &State) -> Result<()> {
        let result = self.run_at(commands, state, profile()?);
        // Closing during confirmation can race the final Paired event.
        // Keep the slot reserved until the committed identity is visible.
        if let Ok(saved) = pairing(None) {
            self.primary.lock().unwrap().tablet_paired = saved;
        }
        result
    }

    fn run_at(&mut self, commands: Receiver<Command>, state: &State, dir: PathBuf) -> Result<()> {
        let (dir, _lock) = settings::lock_profile(dir)?;
        let paired = link::phone_pair(&dir, false)?;
        if let Some((_, binding)) = &self.usb {
            ensure!(
                paired.as_ref().is_some_and(|p| p.binding == *binding),
                "平板配对已改变，请重新选择"
            );
        }
        ensure!(paired.is_none_or(|p| p.id == self.id), "请先移除原平板配对");
        let config = link::Config {
            dir: dir.clone(),
            name: self.name.clone(),
            port: 0,
            auto_reconnect: false,
            direct_only: false,
        };
        let target = link::PhoneTarget {
            id: self.id.clone(),
            ip: *self.addr.ip(),
        };
        let mut prefs = tablet_preferences(&self.prefs);
        state.edit(|v| {
            v.settings = Arc::new(prefs.clone());
            v.name = self.name.clone();
            v.helper_installed = settings::helper().is_file();
        });
        let reason = thread::scope(|scope| -> Result<String> {
            let (control, requests) = flume::bounded(8);
            let (events, rx) = flume::bounded(16);
            let runner = if self.usb.is_some() {
                link::run_tablet_usb
            } else {
                link::run_tablet
            };
            scope.spawn(move || runner(config, requests, events, target));
            let mut tunnel: Option<tablet_usb::Tunnel> = None;
            let mut check_usb_at = None;
            let mut active: Option<Active> = None;
            let mut endpoint = None;
            let mut resend = None;
            let mut deadline = Instant::now() + TIMEOUT;
            let resume = twindesk_files::ResumeStore::default();
            enum Next {
                Ui(Command),
                Saved,
                Link(link::Event),
                Stop,
            }
            while !commands.is_disconnected() {
                let now = Instant::now();
                let Some(current) = self.current_settings(active.is_some()) else {
                    return Ok("主连接或共享权限已改变，请重新邀请平板".into());
                };
                if !Arc::ptr_eq(&current, &self.prefs) {
                    if current.tablet_sharing != self.prefs.tablet_sharing
                        || current.clip_targets != self.prefs.clip_targets
                    {
                        let next = tablet_preferences(&current);
                        if let Some(worker) = &active {
                            let reset = (next.files() != prefs.files()).then(|| resume.clear());
                            worker.send(active::Request::Save(Box::new(next.clone()), reset))?;
                        } else {
                            state.edit(|v| v.settings = Arc::new(next.clone()));
                        }
                        prefs = next;
                    }
                    // Subsequent packets should compare a pointer, not rebuild
                    // the file and clipboard settings after every layout edit.
                    self.prefs = current;
                }
                if active.is_none() && now >= deadline {
                    return Ok(if self.usb.is_some() {
                        "USB 连接超时，请打开已配对平板上的 TwinDesk"
                    } else {
                        "平板邀请已超时"
                    }
                    .into());
                }
                // ADB can lose the reverse mapping after a successful broadcast.
                // Probe once during a slow handshake, never on the input path.
                if check_usb_at.is_some_and(|at| now >= at)
                    && let Some(tunnel) = &tunnel
                {
                    check_usb_at = None;
                    tunnel.check()?;
                }
                if resend.is_some_and(|at| now >= at) {
                    resend = None;
                    state.edit(|v| v.tablet_can_resend = true);
                }
                let next = flume::Selector::new()
                    .recv(&commands, |r| r.map(Next::Ui).unwrap_or(Next::Stop))
                    .recv(&self.saved, |r| {
                        r.map(|_| Next::Saved).unwrap_or(Next::Stop)
                    })
                    .recv(&rx, |r| r.map(Next::Link).unwrap_or(Next::Stop))
                    .wait_timeout(Duration::from_millis(150));
                let Ok(next) = next else { continue };
                if commands.is_disconnected() || self.current_settings(active.is_some()).is_none() {
                    break;
                }
                match next {
                    Next::Saved => continue,
                    Next::Stop => bail!("平板连接已关闭"),
                    Next::Ui(Command::Disconnect | Command::Cancel) => break,
                    Next::Ui(Command::ResendTablet) => {
                        if let Some(listener) = &endpoint
                            && resend.is_none()
                            && Instant::now() < deadline
                        {
                            let sent = self.send(listener);
                            resend = Some(Instant::now() + RESEND);
                            state.edit(|v| {
                                v.tablet_can_resend = false;
                                v.connection = if sent {
                                    "已重新发送邀请，等待对方连接"
                                } else {
                                    "未能重发，请确认设备仍在同一局域网"
                                }
                                .into();
                            });
                        }
                    }
                    Next::Ui(Command::Confirm(digits))
                        if state
                            .view
                            .lock()
                            .unwrap()
                            .code
                            .as_ref()
                            .is_some_and(|p| p.1 == digits) =>
                    {
                        control
                            .try_send(link::Command::Confirm(digits))
                            .map_err(|_| anyhow::anyhow!("配对已结束"))?;
                        state.edit(|v| {
                            v.code = None;
                            v.connection = "等待对方确认…".into()
                        });
                    }
                    Next::Ui(Command::Act(1, action)) => {
                        if let Some(a) = &active {
                            let reset =
                                matches!(action, Action::CancelFiles).then(|| resume.clear());
                            a.send(active::Request::Act(action, reset))?;
                        }
                    }
                    Next::Ui(_) => {}
                    Next::Link(event) => match event {
                        link::Event::Ready { id, fp, port } => {
                            if let Some((device, _)) = &self.usb {
                                state.edit(|v| {
                                    v.identity = id.clone();
                                    v.port = port;
                                    v.connection = "等待已配对平板通过 USB 连接".into();
                                });
                                tunnel = Some(device.connect(&id, port)?);
                                check_usb_at = Some(Instant::now() + RESEND);
                                continue;
                            }
                            let listener = discovery::Endpoint {
                                id: id.clone(),
                                fp,
                                port,
                                name: self.name.clone(),
                            };
                            if !self.send(&listener) {
                                return Ok("未能发出邀请，请刷新后重试".into());
                            }
                            endpoint = Some(listener);
                            resend = Some(Instant::now() + RESEND);
                            state.edit(|v| {
                                v.identity = id;
                                v.port = port;
                                v.connection = "等待平板连接".into()
                            });
                        }
                        link::Event::Paired(p) => {
                            self.primary.lock().unwrap().tablet_paired = p.clone();
                            self.notify();
                            state.edit(|v| {
                                v.paired = p;
                                v.pairing_loaded = true
                            });
                        }
                        link::Event::Code { name, code } => {
                            deadline = Instant::now() + TIMEOUT;
                            endpoint = None;
                            check_usb_at = None;
                            resend = None;
                            state.edit(|v| {
                                v.code = Some((name, code));
                                v.tablet_can_resend = false
                            });
                        }
                        link::Event::Status(s) => state.edit(|v| v.connection = s),
                        link::Event::Stats(stats) => state.edit(|v| v.stats = stats),
                        link::Event::Disconnected(s) => return Ok(s),
                        link::Event::Connected {
                            name,
                            id,
                            lan,
                            usb: serial,
                            input_outgoing,
                            outgoing,
                            incoming,
                            ..
                        } => {
                            ensure!(
                                active.is_none()
                                    && id == self.id
                                    && tunnel.is_some() == self.usb.is_some()
                                    && valid_path(*self.addr.ip(), tunnel.is_some(), lan, serial),
                                "平板设备或连接路径已改变，请重新连接"
                            );
                            endpoint = None;
                            resend = None;
                            let local_id = state.view.lock().unwrap().identity.clone();
                            state.edit(|v| {
                                v.code = None;
                                v.tablet_can_resend = false;
                                v.peer = Some(name);
                                v.session = 1;
                                v.connection = "已连接".into();
                                v.transport = if self.usb.is_some() {
                                    "USB · 加密 WSS"
                                } else {
                                    "局域网 · 加密 WSS"
                                }
                                .into();
                            });
                            self.primary.lock().unwrap().tablet_connected = true;
                            self.notify();
                            active = Some(Active::start(
                                active::Session {
                                    companion: true,
                                    input_outgoing,
                                    profile: dir.clone(),
                                    local_id,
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
                        _ => {}
                    },
                }
            }
            Ok("已断开连接".into())
        })?;
        state.edit(|v| {
            v.reset_session();
            v.port = 0;
            v.connection = reason;
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adb_requires_a_live_local_tunnel_not_a_lan_or_serial_session() {
        let local = std::net::Ipv4Addr::LOCALHOST;
        let net = std::net::Ipv4Addr::new(192, 168, 1, 2);
        assert!(valid_path(local, true, false, false));
        assert!(valid_path(net, false, true, false));
        assert!(!valid_path(local, false, false, false));
        assert!(!valid_path(local, true, true, false));
        assert!(!valid_path(net, true, false, false));
        assert!(!valid_path(local, true, false, true));
        assert!(!valid_path(net, false, false, false));
    }

    fn desktop() -> (View, String, SocketAddrV4) {
        let id = "ac".repeat(16);
        let addr = "192.168.0.12:47800".parse().unwrap();
        let v = View {
            peer: Some("Windows".into()),
            paired: Some(link::Paired {
                id: "primary".into(),
                name: "Windows".into(),
                address: None,
                binding: [1; 32],
            }),
            session: 7,
            nearby: vec![Nearby {
                id: id.clone(),
                platform: discovery::Platform::Android,
                name: "Tablet".into(),
                invited: false,
                invitation_sent: false,
                addresses: [addr].into(),
            }],
            ..Default::default()
        };
        (v, id, addr)
    }

    #[test]
    fn tablet_needs_a_separate_android_and_an_idle_main_connection() {
        let (mut v, id, addr) = desktop();
        Arc::make_mut(&mut v.settings).direct_only = true;
        assert!(available(&v, &id, addr));
        assert!(!available(&v, &id, "192.168.0.13:47800".parse().unwrap()));
        assert!(!available(&v, &"bb".repeat(16), addr));
        for change in [
            (|v: &mut View| v.peer = None) as fn(&mut View),
            |v| v.phone.active = true,
            |v| v.via_service = true,
            |v| v.alternate_input = true,
            |v| v.professional.busy = true,
            |v| v.tablet_active = true,
            |v| v.presentation_until = Some(Instant::now()),
            |v| v.tablet_paired = v.paired.clone(),
            |v| v.paired.as_mut().unwrap().id = v.nearby[0].id.clone(),
            |v| v.nearby.clear(),
            |v| Arc::make_mut(&mut v.settings).multi_device = false,
        ] {
            let mut blocked = v.clone();
            change(&mut blocked);
            assert!(!available(&blocked, &id, addr));
        }
    }

    #[test]
    fn concurrent_mobile_roles_require_separate_authenticated_devices() {
        let (mut v, id, addr) = desktop();
        let mut paired = v.paired.clone().unwrap();
        paired.id = id.clone();
        v.phone.active = true;
        v.phone.paired = Some(paired.clone());
        assert!(!v.mobile_search_available() && !available(&v, &id, addr));
        v.phone.peer = Some("Phone".into());
        assert!(v.mobile_search_available());
        assert!(!available(&v, &id, addr));
        v.phone.paired.as_mut().unwrap().id = "phone".into();
        assert!(available(&v, &id, addr));
        v.tablet_active = true;
        v.tablet_paired = Some(paired);
        assert!(!v.mobile_search_available());
        v.phone.active = false;
        assert!(!v.may_add_phone("phone") && !v.mobile_search_available());
        v.tablet_connected = true;
        assert!(v.mobile_search_available() && v.may_add_phone("phone"));
        assert!(!v.may_add_phone(&id));
        v.phone.active = true;
        assert!(!v.may_add_phone("phone") && !v.mobile_search_available());
        assert!(!available(&v, &id, addr));
    }

    #[test]
    fn clipboard_groups_are_persisted_without_granting_new_permissions() {
        let mut p: Preferences = serde_json::from_str("{}").unwrap();
        assert!(p.clip_targets.is_none());
        p.file_clipboard = true;
        p.tablet_sharing.send_clip = false;
        for group in [
            ClipTargets::Both,
            ClipTargets::Primary,
            ClipTargets::Tablet,
            ClipTargets::Paused,
        ] {
            p.clip_targets = Some(group);
            let main: Preferences =
                serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
            assert_eq!(main.files().auto_copy, group.includes(false));
            assert!(main.files().copy && main.files().auto_paste && main.clipboard().receive);
            let tablet = tablet_preferences(&main);
            assert!(!tablet.clipboard().send && !tablet.files().auto_copy);
            assert_eq!(tablet.clipboard().targets, Some(group));
            assert!(tablet.clipboard().receive);
        }
    }

    #[test]
    fn tablet_limits_survive_reload_and_never_expand_desktop_permissions() {
        let mut main: Preferences = serde_json::from_str("{}").unwrap();
        main.send_clip = true;
        main.receive_clip = false;
        main.send_files = true;
        main.receive_files = true;
        main.pictures = true;
        let old = tablet_preferences(&main);
        assert!(
            old.send_clip
                && old.send_files
                && old.pictures
                && old.receive_files
                && !old.receive_clip
        );
        main.tablet_sharing.send_clip = false;
        main.tablet_sharing.pictures = false;
        main.tablet_sharing.receive_files = false;
        let saved: Preferences =
            serde_json::from_str(&serde_json::to_string(&main).unwrap()).unwrap();
        let limited = tablet_preferences(&saved);
        assert!(
            !limited.send_clip
                && !limited.receive_clip
                && !limited.pictures
                && !limited.receive_files
        );
        assert!(
            limited.send_files
                && !limited.file_clipboard
                && !limited.file_shortcuts
                && !limited.driven
        );
        assert!(main.send_clip && main.receive_files && main.pictures);
        main.send_files = false;
        assert!(!tablet_preferences(&main).send_files);
    }

    #[test]
    fn a_new_session_or_changed_sharing_releases_the_reserved_listener() {
        let dir = tempfile::tempdir().unwrap();
        let (mut v, id, addr) = desktop();
        v.tablet_active = true;
        let primary = Arc::new(Mutex::new(v.clone()));
        let (discover, requests) = flume::bounded(1);
        let (changed, updates) = flume::bounded(1);
        let (_saved, settings_rx) = flume::bounded(1);
        let mut invite = Invitation {
            usb: None,
            id: id.clone(),
            addr,
            name: "Test · Tablet".into(),
            session: v.session,
            prefs: v.settings.clone(),
            primary: primary.clone(),
            saved: settings_rx,
            changed: changed.downgrade(),
            discovery: discover.downgrade(),
        };
        Arc::make_mut(&mut primary.lock().unwrap().settings)
            .tablet_sharing
            .send_clip = false;
        assert!(
            !invite
                .current_settings(true)
                .unwrap()
                .tablet_sharing
                .send_clip
        );
        *primary.lock().unwrap() = v.clone();
        Arc::make_mut(&mut primary.lock().unwrap().settings).clip_targets =
            Some(ClipTargets::Tablet);
        assert!(invite.current_settings(true).is_some());
        Arc::make_mut(&mut primary.lock().unwrap().settings).send_clip = false;
        assert!(invite.current_settings(true).is_none());
        *primary.lock().unwrap() = v.clone();
        for revoke in [
            (|v: &mut View| v.session += 1) as fn(&mut View),
            |v| v.presentation_until = Some(Instant::now()),
            |v| Arc::make_mut(&mut v.settings).clipboard ^= true,
            |v| Arc::make_mut(&mut v.settings).receive_files ^= true,
            |v| Arc::make_mut(&mut v.settings).keyboard ^= true,
        ] {
            revoke(&mut primary.lock().unwrap());
            assert!(invite.current_settings(true).is_none());
            *primary.lock().unwrap() = v.clone();
        }
        let state = State {
            view: Default::default(),
            changed: flume::bounded(1).0,
            history_dirty: flume::bounded(1).0,
        };
        let (_keep_alive, commands) = flume::bounded(1);
        let path = dir.path().to_owned();
        let worker = thread::spawn(move || invite.run_at(commands, &state, path));
        let timeout = Duration::from_secs(10);
        let discovery::Request::InvitePhone(target, ip, endpoint, result) =
            requests.recv_timeout(timeout).unwrap()
        else {
            panic!("missing tablet invitation")
        };
        assert_eq!((target, ip), (id, addr));
        assert_ne!(endpoint.port, 0);
        result.send(true).unwrap();
        primary.lock().unwrap().session += 1;
        updates.recv_timeout(timeout).unwrap();
        worker.join().unwrap().unwrap();
        assert!(!primary.lock().unwrap().tablet_active);
    }
}
