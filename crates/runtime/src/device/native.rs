//! Private JSONL connection to the ordinary user helper. No service pipe,
//! capture configuration, arbitrary command names, or forwarding of replies.
use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, Stdio},
};

pub(super) enum Event {
    Audio {
        volume: Option<u8>,
        muted: Option<bool>,
        adjusting: bool,
    },
    Done(bool),
    Readable(bool),
    Notification(String, String),
}

// Skip icon, microphone, device names, error strings and all
// unrelated events while deserializing, before crossing the reader queue.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Reply {
    id: Value,
    event: String,
    state: String,
    app: String,
    title: String,
    body: String,
    ok: bool,
    readable: bool,
    volume: Option<f64>,
    muted: Option<bool>,
}

fn decode(line: &[u8], include_text: bool) -> Option<Event> {
    let r = serde_json::from_slice::<Reply>(line).ok()?;
    match r.event.as_str() {
        "notif" if app_id(&r.app) => Some(Event::Notification(
            r.app,
            if include_text {
                preview(&format!("{} {}", r.title, r.body))
                    .trim()
                    .to_owned()
            } else {
                String::new()
            },
        )),
        "notifState" => Some(Event::Readable(r.state == "ok")),
        "" => match r.id.as_u64()? {
            id @ (1 | 4) => Some(Event::Audio {
                volume: r
                    .volume
                    .filter(|_| r.ok)
                    .filter(|v| (0.0..=1.0).contains(v))
                    .map(|v| (v * 100.).round() as u8),
                muted: r.muted.filter(|_| r.ok),
                adjusting: id == 4,
            }),
            2 => Some(Event::Readable(r.ok && r.readable)),
            3 => Some(Event::Done(r.ok)),
            _ => None,
        },
        _ => None,
    }
}

pub(super) struct Helper {
    child: Child,
    tx: Sender<Value>,
    pub events: Receiver<Event>,
}

impl Drop for Helper {
    fn drop(&mut self) {
        // Discard the pipe and queued actions even if the helper is hung.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Helper {
    pub fn open(watch: bool, include_text: bool) -> Result<Self> {
        let mut cmd = std::process::Command::new(settings::helper());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // This worker must not install a second set of keyboard/mouse
            // hooks or launch a cursor guard when it queries system status.
            cmd.arg("--device-only").creation_flags(0x0800_0000);
        }
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let (tx, rx) = flume::bounded(8);
        let (output, events) = flume::bounded(64);
        let mut h = Self { child, tx, events };
        let mut stdin = h.child.stdin.take().context("助手输入不可用")?;
        let mut stdout = BufReader::new(h.child.stdout.take().context("助手输出不可用")?);
        thread::Builder::new()
            .name("device-stdin".into())
            .spawn(move || {
                while let Ok(msg) = rx.recv() {
                    if rx.is_disconnected() || writeln!(stdin, "{msg}").is_err() {
                        break;
                    }
                }
            })?;
        thread::Builder::new()
            .name("device-stdout".into())
            .spawn(move || {
                let mut line = Vec::new();
                loop {
                    line.clear();
                    if (&mut stdout)
                        .take(256 * 1024)
                        .read_until(b'\n', &mut line)
                        .is_err()
                        || !line.ends_with(b"\n")
                    {
                        break;
                    }
                    if let Some(e) = decode(&line, include_text)
                        && output.try_send(e).is_err()
                    {
                        break;
                    }
                }
            })?;
        if watch {
            h.tx.try_send(json!({"cmd":"notifWatch","on":true,"id":2,"self":["org.twindesk.rust","TwinDesk"]}))?;
        }
        Ok(h)
    }

    pub fn audio(&self, adjusting: bool) -> bool {
        let id = if adjusting { 4 } else { 1 };
        self.tx.try_send(json!({"cmd":"deckAudio","id":id})).is_ok()
    }

    pub fn execute(&self, action: Action, status: Status) -> bool {
        request(action, status).is_some_and(|m| self.tx.try_send(m).is_ok())
    }
}

fn request(action: Action, status: Status) -> Option<Value> {
    Some(match action {
        Action::Quieter | Action::Louder => {
            let v = status.volume?;
            let level = if action == Action::Louder {
                (v + 5).min(100)
            } else {
                v.saturating_sub(5)
            };
            let mut message =
                json!({"cmd":"deckVolume","id":3,"input":false,"level":f64::from(level)/100.0});
            // The macOS helper otherwise unmutes when setting a positive level.
            if status.muted == Some(true) {
                message["mute"] = true.into();
            }
            message
        }
        Action::Mute | Action::Unmute => {
            status.muted?;
            json!({"cmd":"deckVolume","id":3,"input":false,"mute":action == Action::Mute})
        }
        Action::ScreenOff => json!({"cmd":"deckSys","id":3,"what":"screenoff"}),
        Action::Lock => json!({"cmd":"deckSys","id":3,"what":"lock"}),
        Action::Sleep => json!({"cmd":"deckSys","id":3,"what":"sleep"}),
    })
}

// No peer data reaches a script, command line or lock-screen banner.
pub(super) fn popup(_helper: Option<&Helper>) -> bool {
    #[cfg(windows)]
    return _helper.is_some_and(|h| {
        h.tx.try_send(json!({
            "cmd":"toastDone","aumid":"org.twindesk.rust","tag":"remote-alert",
            "title":"TwinDesk","text":"对方有新通知，请在 TwinDesk 中查看来源。"
        }))
        .is_ok()
    });
    #[cfg(target_os = "macos")]
    return system::output("/usr/bin/osascript", &[
        "-e", r#"display notification "对方有新通知，请在 TwinDesk 中查看来源。" with title "TwinDesk""#
    ]).is_some();
    #[cfg(not(any(windows, target_os = "macos")))]
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_output_level_and_mute_are_controllable() {
        let mut status = Status::default();
        assert!(request(Action::Louder, status).is_none());
        status.volume = Some(99);
        assert_eq!(
            request(Action::Louder, status).unwrap(),
            json!({"cmd":"deckVolume","id":3,"input":false,"level":1.0})
        );
        assert!(request(Action::Mute, status).is_none());
        assert_eq!(
            request(Action::Lock, status).unwrap(),
            json!({"cmd":"deckSys","id":3,"what":"lock"})
        );
    }

    #[test]
    fn notification_id_is_not_a_command_reply() {
        let line = br#"{"event":"notif","id":"3","title":"private","body":"secret","app":"com.example.chat"}"#;
        assert!(
            matches!(decode(line, false), Some(Event::Notification(id, body)) if body.is_empty() && id == "com.example.chat")
        );
        assert!(
            decode(
                br#"{"event":"notif","app":"C:\\Users\\name\\App.exe"}"#,
                false
            )
            .is_none()
        );
        assert!(decode(br#"{"event":"notif","app":"org.twindesk.rust"}"#, false).is_none());
    }
}
