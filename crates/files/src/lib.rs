//! One authenticated v1 peer. File picker and external window drops both use
//! `Send`; an explicit file copy needs a matching paste before streaming.
mod paste;
mod paths;
mod receive;
mod send;

use anyhow::{Result, bail};
use flume::{Receiver, Sender, TrySendError};
use serde_json::Value;
use std::{
    collections::VecDeque,
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub receive: bool,
    pub send: bool,
    pub copy: bool,
    pub paste: bool,
    pub directory: PathBuf,
}

#[derive(Debug)]
pub enum Command {
    Settings(Settings),
    Wire(Value),
    Send(Vec<PathBuf>),
    Copy(Vec<PathBuf>),
    Paste(String),
    Cancel,
}

#[derive(Debug)]
pub enum Event {
    Status(String),
    Paste(Option<(String, usize)>),
    Progress {
        name: String,
        received: bool,
        bytes: u64,
        total: u64,
    },
    /// A verified local receive path, never a path supplied by the peer.
    Done(PathBuf),
}

const MAX_FILES: usize = 10_000;
const MAX_SIZE: u64 = 16 * 1024_u64.pow(4);
const IDLE: Duration = Duration::from_secs(120);

// Called on core-generated or core-verified standard base64 chunks only.
fn decoded_len(data: &str) -> u64 {
    (data.trim_end_matches('=').len() * 3 / 4) as u64
}

fn identifier(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| {
        !s.is_empty()
            && s.len() <= 512
            && s.encode_utf16().count() <= 128
            && !s.chars().any(char::is_control)
    })
}

struct Output {
    events: Sender<Event>,
    completed: VecDeque<PathBuf>,
    wire: VecDeque<Value>,
    stalled: Option<Instant>,
}

impl Output {
    fn status(&self, text: impl Into<String>) {
        let _ = self.events.try_send(Event::Status(text.into()));
    }

    fn progress(&self, name: &str, received: bool, bytes: u64, total: u64) {
        let _ = self.events.try_send(Event::Progress {
            name: name.to_owned(),
            received,
            bytes,
            total,
        });
    }

    fn push(&mut self, message: Value) {
        self.wire.push_back(message);
    }

    // At most one unsent data frame here. Keep servicing peer traffic and
    // cancellations even if the session writer or UI has stopped draining.
    fn flush(&mut self, outgoing: &Sender<Value>) -> Result<()> {
        // A busy UI may miss intermediate progress. Preserve the actual
        // saved paths without ever blocking the session router on itself.
        while let Some(path) = self.completed.pop_front() {
            if let Err(TrySendError::Full(Event::Done(path))) =
                self.events.try_send(Event::Done(path))
            {
                self.completed.push_front(path);
                break;
            }
        }
        if self.wire.len() > 3 * MAX_FILES {
            bail!("文件传输响应队列已满");
        }
        while !self.wire.is_empty() && outgoing.len() < 12 {
            let message = self.wire.pop_front().unwrap();
            match outgoing.try_send(message) {
                Ok(()) => self.stalled = None,
                Err(TrySendError::Full(m)) => {
                    self.wire.push_front(m);
                    break;
                }
                Err(TrySendError::Disconnected(_)) => bail!("文件传输连接已断开"),
            }
        }
        if self.wire.is_empty() {
            self.stalled = None;
        } else if self.stalled.get_or_insert_with(Instant::now).elapsed() > IDLE {
            bail!("文件传输通道超时");
        }
        Ok(())
    }
}

enum Input {
    Prepared(Result<paste::Prepared, flume::RecvError>),
    Command(Result<Command, flume::RecvError>),
    Source(Result<send::Update, flume::RecvError>),
}

/// Blocking session worker. Dropping the last command sender invalidates
/// queued commands too. The source reader owns no session handles; dropping
/// its bounded receiver cancels it even when blocked on a full queue.
pub fn run(
    mut settings: Settings,
    commands: Receiver<Command>,
    events: Sender<Event>,
    outgoing: Sender<Value>,
) -> Result<()> {
    let mut output = Output {
        events,
        completed: VecDeque::new(),
        wire: VecDeque::new(),
        stalled: None,
    };
    let mut sending = send::Queue::default();
    let mut receiving = receive::Queue::default();
    let mut clipboard = paste::Clipboard::default();
    let mut tick = Instant::now();
    while !commands.is_disconnected() && !outgoing.is_disconnected() {
        if tick.elapsed() >= Duration::from_secs(1) {
            sending.expire(&mut output);
            receiving.expire(&mut output);
            clipboard.expire(&mut output);
            tick = Instant::now();
        }
        output.flush(&outgoing)?;
        let mut select = flume::Selector::new().recv(&commands, Input::Command);
        if let Some(preparing) = &clipboard.preparing {
            select = select.recv(preparing, Input::Prepared);
        }
        let wait = if output.wire.is_empty() {
            if let Some(source) = sending.source(&output) {
                select = select.recv(source, Input::Source);
            }
            if output.completed.is_empty() {
                Duration::from_secs(1)
            } else {
                Duration::from_millis(20)
            }
        } else {
            Duration::from_millis(2)
        };
        let Ok(input) = select.wait_timeout(wait) else {
            continue;
        };
        if commands.is_disconnected() {
            break;
        }
        let command = match input {
            Input::Prepared(result) => {
                clipboard.prepared(result, &mut output);
                continue;
            }
            Input::Source(update) => {
                sending.update(update, &mut output);
                continue;
            }
            Input::Command(Err(_)) => break,
            Input::Command(Ok(command)) => command,
        };
        match command {
            Command::Settings(next) => {
                if !next.send {
                    sending.cancel(&mut output);
                }
                if !next.copy {
                    sending.revoke_paste(&mut output);
                }
                clipboard.restrict(&next, &mut output);
                if next.directory != settings.directory {
                    clipboard.cancel(&mut output);
                }
                if !next.receive
                    || next.directory != settings.directory
                    || (settings.paste && !next.paste)
                {
                    receiving.cancel(&mut output);
                }
                settings = next;
            }
            Command::Cancel => {
                clipboard.cancel(&mut output);
                sending.cancel(&mut output);
                receiving.cancel(&mut output);
                output.status("已取消文件传输");
            }
            Command::Send(paths) if settings.send => sending.enqueue(paths, &output),
            Command::Send(_) => output.status("文件发送已关闭"),
            Command::Copy(paths) if settings.copy => clipboard.copy(paths, &mut output),
            Command::Paste(token) if settings.paste => clipboard.paste(token, &mut output),
            Command::Copy(_) | Command::Paste(_) => output.status("请先开启对应的文件与剪贴板权限"),
            Command::Wire(mut m) => match m["t"].as_str() {
                Some("fclip.offer" | "fclip.paste" | "fclip.gone") => {
                    clipboard.wire(&m, &settings, &mut sending, &mut output)
                }
                Some("file.offer") => {
                    if !sending.owns(&m) {
                        if m["drop"] == "paste" && settings.paste && clipboard.consume(&m) {
                            m["drop"] = Value::from("send");
                        }
                        receiving.offer(&m, &settings, &mut output);
                    }
                }
                Some("file.chunk" | "file.end") => receiving.data(m, &mut output),
                Some("file.cancel") if !sending.owns(&m) => receiving.abort(&m, &mut output),
                Some(
                    "file.accept" | "file.refuse" | "file.cancel" | "file.done" | "files.done",
                ) => {
                    sending.answer(&m, &mut output);
                }
                _ => {}
            },
        }
    }
    Ok(())
}
