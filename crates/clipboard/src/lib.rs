//! One authenticated peer, one blocking worker. Recent items are local only.
use flume::{Receiver, Sender};
use serde_json::Value;
use std::path::PathBuf;

pub mod recent;
#[cfg(any(target_os = "macos", windows))]
pub mod sealed;

/// Restrict automatic publication of local copies without altering either
/// peer's consent or the explicit "send to recent" command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Targets {
    #[default]
    Both,
    Primary,
    Tablet,
    Paused,
}

impl Targets {
    pub fn includes(self, tablet: bool) -> bool {
        match self {
            Self::Both => true,
            Self::Primary => !tablet,
            Self::Tablet => tablet,
            Self::Paused => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// None retains the original first-switch behavior. After the user
    /// selects a group, never offer the pre-session clipboard to any peer.
    pub targets: Option<Targets>,
    pub enabled: bool,
    pub send: bool,
    pub receive: bool,
    pub pictures: bool,
    pub instant: bool,
    /// A local file-list copy (Ctrl+C in Explorer) goes to the files worker.
    pub files: bool,
    pub receive_files: bool,
    pub recent: recent::Settings,
}

pub enum Command {
    Settings(Settings),
    /// Pause automatic sharing, retaining explicit sends to Recent.
    Presentation(bool),
    Wire(Value),
    Switch,
    CopyText(String),
    /// Local UI action only. Never forward the copied message or add it to Recent.
    CopyLocalText(String),
    /// Put verified local paths of clipboard files received from the peer on
    /// the system clipboard, like an ordinary copy.
    SetFiles(Vec<PathBuf>, u64, std::sync::Weak<()>),
    Recent(recent::Action),
    #[cfg(windows)]
    Recall(u64, u64, Sender<Result<u64, &'static str>>),
}

pub enum Event {
    Status(String),
    FileStatus(String),
    Recent(recent::View),
    /// The local clipboard now holds this file list.
    Files(Vec<PathBuf>),
    /// A newer copy replaced the local clipboard.
    Local(Option<u64>),
}

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod picture;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod wire;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod worker;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use worker::{ClipResult, Item, MAX_TEXT, READ_FAILED, TOO_LARGE, WRITE_FAILED};

/// A snapshot for a pending file transfer. Never read clipboard contents here.
pub fn sequence() -> Option<u64> {
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    {
        platform::sequence()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        None
    }
}

/// Publish an explicitly received selection with the same private OS
/// formats as automatic file copies. Recheck the foreground app and the
/// original clipboard sequence at the point of publication.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub fn publish_files(
    paths: Vec<PathBuf>,
    expected: u64,
    allowed: impl FnOnce() -> bool,
) -> Result<Option<u64>, &'static str> {
    platform::write(Item::Files(paths), true, || {
        if !allowed() || platform::sequence() != Some(expected) {
            return Err("前台应用、剪贴板或连接已改变，未自动粘贴");
        }
        Ok(())
    })
}

pub fn run(
    id: String,
    settings: Settings,
    commands: Receiver<Command>,
    events: Sender<Event>,
    outgoing: Sender<Value>,
) -> anyhow::Result<()> {
    run_with_profile(id, settings, commands, events, outgoing, PathBuf::new())
}

/// Supply the local, exclusively held profile directory for encrypted storage.
pub fn run_with_profile(
    id: String,
    settings: Settings,
    commands: Receiver<Command>,
    events: Sender<Event>,
    outgoing: Sender<Value>,
    profile: PathBuf,
) -> anyhow::Result<()> {
    run_session(
        id,
        settings,
        commands,
        events,
        outgoing,
        Peer::Primary(profile),
    )
}

enum Peer {
    Primary(PathBuf),
    Tablet,
}

/// An independently authorized tablet may only share newly copied text
/// and pictures. It has no access to the primary profile or its history.
pub fn run_tablet(
    id: String,
    settings: Settings,
    commands: Receiver<Command>,
    events: Sender<Event>,
    outgoing: Sender<Value>,
) -> anyhow::Result<()> {
    run_session(
        id,
        tablet_settings(settings),
        commands,
        events,
        outgoing,
        Peer::Tablet,
    )
}

fn tablet_settings(mut settings: Settings) -> Settings {
    settings.files = false;
    settings.receive_files = false;
    settings.recent.save = false;
    settings.recent.size = 0;
    settings.recent.paused = true;
    settings.recent.receive_queue = false;
    settings
}

fn run_session(
    id: String,
    settings: Settings,
    commands: Receiver<Command>,
    events: Sender<Event>,
    outgoing: Sender<Value>,
    peer: Peer,
) -> anyhow::Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    {
        #[cfg(target_os = "linux")]
        let Ok(display) = platform::start() else {
            // A missing display must not tear down files, input or the session.
            let _ = events.try_send(Event::Status(
                "未连接系统剪贴板，其他共享功能仍可使用".into(),
            ));
            let _ = outgoing.try_send(
                serde_json::json!({"t":"clip.policy","accept":false,"files":false,"images":false}),
            );
            while commands.recv().is_ok() {}
            return Ok(());
        };
        #[cfg(target_os = "linux")]
        let _ = events.try_send(Event::Status(display.status().into()));
        worker::run(id, settings, commands, events, outgoing, peer)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        // The session router treats a disconnected worker as a fatal error.
        // Keep its event port live and discard unsupported clipboard frames.
        let _ = (id, settings, outgoing, peer);
        let _ = events.try_send(Event::Status("当前平台不支持系统剪贴板同步".into()));
        while commands.recv().is_ok() {}
        Ok(())
    }
}
