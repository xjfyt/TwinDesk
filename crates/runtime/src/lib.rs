//! Desktop supervisor. The window holds only a non-blocking command port and
//! a coalesced view subscription. All blocking work belongs to worker threads.
mod active;
mod settings;

use active::Active;
use anyhow::{Context, Result};
use flume::{Receiver, Sender};
pub use settings::Preferences;
use std::{
    net::SocketAddrV4,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
};
use twindesk_core::Mode;
use twindesk_input::professional;
pub use twindesk_input::professional::{Operation as ProOperation, Status as ProStatus};
use twindesk_session::{
    discovery::{self, Nearby},
    link,
};

#[derive(Clone, Default)]
pub struct View {
    pub settings: Preferences,
    pub name: String,
    pub port: u16,
    pub identity: String,
    pub nearby: Vec<Nearby>,
    pub addresses: Vec<std::net::Ipv4Addr>,
    pub paired: Option<link::Paired>,
    pub discovery_error: Option<String>,
    pub connection: String,
    pub code: Option<(String, String)>,
    pub peer: Option<String>,
    pub session: u64,
    pub mode: Mode,
    pub input: String,
    pub clipboard: String,
    pub files: String,
    pub last_received: Option<PathBuf>,
    pub can_drag_to_peer: bool,
    pub paste: Option<(String, usize)>,
    pub drag: String,
    pub warning: String,
    pub helper_installed: bool,
    pub professional: ProStatus,
    pub via_service: bool,
}

pub enum Action {
    Send(Vec<PathBuf>),
    CopyFiles(Vec<PathBuf>),
    PasteFiles(String),
    Copy(String),
    CancelFiles,
    Home,
}

pub enum Command {
    Professional(ProOperation),
    Refresh,
    Connect(SocketAddrV4),
    Confirm(String),
    Cancel,
    Disconnect,
    Forget,
    Save(Preferences),
    // A stale picker or a queued click must never send to a new connection.
    Act(u64, Action),
}

#[derive(Clone)]
struct State {
    view: Arc<Mutex<View>>,
    changed: Sender<()>,
}

impl State {
    fn manage_service(&self, op: ProOperation) {
        let mut allowed = false;
        self.edit(|v| {
            if !cfg!(windows) || v.professional.busy {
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
                let result = professional::run(op);
                bus.edit(|v| v.professional = result);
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
    state: Arc<Mutex<View>>,
    commands: Option<Sender<Command>>,
    pub updates: Receiver<()>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Runtime {
    pub fn start() -> Self {
        let (commands, rx) = flume::bounded(32);
        let (changed, updates) = flume::bounded(1);
        let state = Arc::new(Mutex::new(View {
            connection: "正在启动…".into(),
            ..View::default()
        }));
        let bus = State {
            view: state.clone(),
            changed,
        };
        let worker = thread::spawn(move || {
            if let Err(e) = supervise(rx, &bus) {
                bus.edit(|v| {
                    v.connection = "服务已停止".into();
                    v.port = 0;
                    v.peer = None;
                    v.last_received = None;
                    v.can_drag_to_peer = false;
                    v.via_service = false;
                    v.code = None;
                    v.mode = Mode::Home;
                    v.warning = e.to_string();
                });
            }
        });
        Self {
            state,
            commands: Some(commands),
            updates,
            worker: Some(worker),
        }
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

fn supervise(commands: Receiver<Command>, state: &State) -> Result<()> {
    let (dir, _lock) = settings::profile()?;
    let mut prefs = Preferences::load(&dir)?;
    if cfg!(windows) {
        let status = professional::run(ProOperation::Refresh);
        state.edit(|v| v.professional = status);
    }
    let name = std::env::var("TWINDESK_NAME")
        .ok()
        .or_else(|| hostname::get().ok()?.into_string().ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "TwinDesk".into())
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect::<String>();
    let port = std::env::var("TWINDESK_PORT")
        .unwrap_or_else(|_| "47800".into())
        .parse()
        .context("无效的 TWINDESK_PORT")?;
    state.edit(|v| {
        v.settings = prefs.clone();
        v.name = name.clone();
        v.helper_installed = settings::helper().is_file();
    });
    let config = link::Config {
        dir: dir.clone(),
        name: name.clone(),
        port,
    };
    let (control, ctrl_rx) = flume::bounded(16);
    let (events, rx) = flume::bounded(32);
    let network = thread::spawn(move || link::run(config, ctrl_rx, events));
    let (refresh, watch) = flume::bounded(1);
    let mut listener = None;
    let mut active: Option<Active> = None;
    let mut own_id = String::new();
    let mut generation = 0;
    let mut code = None;
    enum Next {
        Ui(Command),
        Link(link::Event),
        Stop,
    }
    loop {
        let next = flume::Selector::new()
            .recv(&commands, |r| r.map(Next::Ui).unwrap_or(Next::Stop))
            .recv(&rx, |r| r.map(Next::Link).unwrap_or(Next::Stop))
            .wait();
        let send = |cmd| {
            if control.try_send(cmd).is_err() {
                state.warn("连接服务繁忙，请稍后重试");
                return false;
            }
            true
        };
        match next {
            Next::Stop => break,
            Next::Ui(cmd) => match cmd {
                Command::Professional(op) => state.manage_service(op),
                Command::Refresh => {
                    let _ = refresh.try_send(());
                }
                Command::Connect(a) => {
                    send(link::Command::Connect(a));
                }
                Command::Confirm(shown) if code.as_ref() == Some(&shown) => {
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
                    if send(match cmd {
                        Command::Cancel => link::Command::Cancel,
                        Command::Disconnect => link::Command::Disconnect,
                        _ => link::Command::Forget,
                    }) {
                        code = None;
                        state.edit(|v| v.code = None);
                    }
                }
                Command::Act(epoch, action) => {
                    if let Some(a) = &active
                        && epoch == generation
                    {
                        if a.send(active::Request::Act(action)).is_err() {
                            state.warn("会话繁忙或已结束");
                        }
                    } else {
                        state.warn("连接已改变，请重新操作");
                    }
                }
                Command::Save(next) => {
                    if next.save(&dir).is_err() {
                        if active.is_some() {
                            send(link::Command::Disconnect);
                            active.take();
                        }
                        state.warn("无法保存设置，请检查目录和权限");
                        continue;
                    }
                    prefs = next;
                    state.edit(|v| {
                        if v.settings.directory != prefs.directory {
                            v.last_received = None;
                        }
                        v.settings = prefs.clone();
                        v.warning.clear();
                        v.helper_installed = settings::helper().is_file()
                    });
                    if let Some(a) = &active
                        && a.send(active::Request::Save(prefs.clone())).is_err()
                    {
                        state.warn("设置同步失败，已中断会话");
                        send(link::Command::Disconnect);
                        active.take();
                    }
                }
            },
            Next::Link(event) => match event {
                link::Event::Ready { id, port, fp } => {
                    own_id = id.clone();
                    state.edit(|v| {
                        v.port = port;
                        v.identity = id.clone();
                        v.connection = "等待连接".into()
                    });
                    if listener.is_none() {
                        let (name, watch, bus) = (name.clone(), watch.clone(), state.clone());
                        listener = Some(thread::spawn(move || {
                            if discovery::watch(id, name, fp, port, watch, |devices, addresses| {
                                bus.edit(|v| {
                                    v.nearby = devices;
                                    v.addresses = addresses;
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
                link::Event::Paired(peer) => state.edit(|v| v.paired = peer),
                link::Event::Code { name, code: digits } => {
                    code = Some(digits.clone());
                    state.edit(|v| v.code = Some((name, digits)));
                }
                link::Event::Status(text) => state.edit(|v| v.connection = text),
                link::Event::Connected {
                    name,
                    id: _,
                    outgoing,
                    incoming,
                } => {
                    if state.view.lock().unwrap().professional.busy {
                        send(link::Command::Disconnect);
                        state.warn("正在管理登录与 UAC 服务，请稍后重新连接");
                        continue;
                    }
                    active.take();
                    code = None;
                    generation += 1;
                    state.edit(|v| {
                        v.code = None;
                        v.peer = Some(name);
                        v.connection = "已连接".into();
                        v.session = generation;
                        v.last_received = None;
                        v.can_drag_to_peer = false;
                        v.via_service = false;
                        v.mode = Mode::Home;
                        v.warning.clear();
                        v.input.clear();
                        v.files.clear();
                        v.paste = None;
                        v.clipboard.clear();
                        v.drag.clear();
                    });
                    active = Some(Active::start(
                        own_id.clone(),
                        prefs.clone(),
                        state.clone(),
                        outgoing,
                        incoming,
                    ));
                }
                link::Event::Disconnected(text) => {
                    active.take();
                    code = None;
                    state.edit(|v| {
                        v.code = None;
                        v.peer = None;
                        v.last_received = None;
                        v.can_drag_to_peer = false;
                        v.via_service = false;
                        v.mode = Mode::Home;
                        v.connection = text;
                        v.files.clear();
                        v.paste = None;
                        v.input.clear();
                        v.drag.clear();
                        v.clipboard.clear();
                    });
                }
            },
        }
    }
    drop(rx);
    drop(control);
    drop(refresh);
    drop(active);
    if let Some(t) = listener {
        let _ = t.join();
    }
    network
        .join()
        .map_err(|_| anyhow::anyhow!("网络服务意外终止"))?
}
