//! One authenticated peer, one blocking worker. Recent items are local only.
use flume::{Receiver, Sender};
use serde_json::Value;
use std::path::PathBuf;

pub mod recent;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub send: bool,
    pub receive: bool,
    pub pictures: bool,
    pub instant: bool,
    pub recent: recent::Settings,
}

pub enum Command {
    Settings(Settings),
    Wire(Value),
    Switch,
    CopyText(String),
    Recent(recent::Action),
}

pub enum Event {
    Status(String),
    Recent(recent::View),
}

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

#[cfg(any(target_os = "macos", windows))]
mod picture;
#[cfg(any(target_os = "macos", windows))]
mod wire;
#[cfg(any(target_os = "macos", windows))]
mod worker;
#[cfg(any(target_os = "macos", windows))]
use worker::{ClipResult, Item, MAX_TEXT, READ_FAILED, TOO_LARGE, WRITE_FAILED};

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
    #[cfg(any(target_os = "macos", windows))]
    {
        worker::run(id, settings, commands, events, outgoing, profile)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        // The session router treats a disconnected worker as a fatal error.
        // Keep its event port live and discard unsupported clipboard frames.
        let _ = (id, settings, outgoing, profile);
        let _ = events.try_send(Event::Status("剪贴板同步仅支持 Windows 和 macOS".into()));
        while commands.recv().is_ok() {}
        Ok(())
    }
}
