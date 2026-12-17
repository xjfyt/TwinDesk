//! One authenticated peer, one blocking worker. No clipboard history or
//! offline queue: only the current transfer lives for the duration of `run`.
use flume::{Receiver, Sender};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub send: bool,
    pub receive: bool,
    pub pictures: bool,
    pub instant: bool,
}

pub enum Command {
    Settings(Settings),
    Wire(Value),
    Switch,
    CopyText(String),
}

pub enum Event {
    Status(String),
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
    #[cfg(any(target_os = "macos", windows))]
    {
        worker::run(id, settings, commands, events, outgoing)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (id, settings, commands, events, outgoing);
        anyhow::bail!("剪贴板同步仅支持 Windows 和 macOS")
    }
}
