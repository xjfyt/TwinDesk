//! A metadata-only, per-invitation channel. The tablet owns the player
//! and makes a new local decision for each randomly identified request.
//! No artwork, audio, URLs, player IDs or generic commands cross this API.
use flume::Sender;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Clone, Default)]
pub enum Status {
    #[default]
    Off,
    Requesting,
    Permission,
    Waiting,
    Idle,
    Playing(Arc<Track>),
    Ended,
    Expired,
    Busy,
}

pub struct Track {
    pub title: String,
    pub app: String,
    pub artist: String,
    pub playing: bool,
    pub toggle: bool,
    pub prev: bool,
    pub next: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Open,
    Stop,
    Toggle,
    Next,
    Previous,
}

#[derive(Clone, Copy)]
pub struct Action {
    ticket: Option<Uuid>,
    rev: u64,
    button: Button,
}

#[derive(Clone, Default)]
pub struct View {
    pub status: Status,
    pub congested: bool,
    ticket: Option<Uuid>,
    rev: u64,
}

impl Action {
    pub(crate) fn is_stop(&self) -> bool {
        self.button == Button::Stop
    }
}

impl View {
    pub fn requested(&self) -> bool {
        self.ticket.is_some()
    }

    pub fn action(&self, button: Button) -> Action {
        Action {
            ticket: self.ticket,
            rev: self.rev,
            button,
        }
    }
}

#[derive(Default)]
pub(crate) struct Player {
    pub view: View,
    pub deadline: Option<Instant>,
}

impl Player {
    fn clear(&mut self, status: Status) {
        *self = Self::default();
        self.view.status = status;
    }

    pub fn close(&mut self, wire: &Sender<Value>, expired: bool) -> anyhow::Result<()> {
        if let Some(ticket) = self.view.ticket {
            self.clear(if expired {
                Status::Expired
            } else {
                Status::Off
            });
            // A failed revocation must close the scoped tablet session.
            wire.try_send(json!({"t":"phone.playback.close","id":ticket.simple().to_string()}))?;
        }
        Ok(())
    }

    pub fn act(&mut self, action: Action, wire: &Sender<Value>) -> anyhow::Result<()> {
        if action.ticket != self.view.ticket {
            return Ok(());
        }
        match action.button {
            Button::Open if !self.view.requested() => {
                let ticket = Uuid::new_v4();
                if wire
                    .try_send(json!({"t":"phone.playback.open","id":ticket.simple().to_string()}))
                    .is_err()
                {
                    self.clear(Status::Busy);
                    return Ok(());
                }
                self.view.ticket = Some(ticket);
                self.view.status = Status::Requesting;
                self.deadline = Some(Instant::now() + Duration::from_secs(60));
            }
            Button::Stop => self.close(wire, false)?,
            _ => {
                let (Status::Playing(track), Some(ticket)) = (&self.view.status, self.view.ticket)
                else {
                    return Ok(());
                };
                if self.view.rev != action.rev {
                    return Ok(());
                }
                let op = match action.button {
                    Button::Toggle if track.toggle => {
                        if track.playing {
                            "pause"
                        } else {
                            "play"
                        }
                    }
                    Button::Next if track.next => "next",
                    Button::Previous if track.prev => "prev",
                    _ => return Ok(()),
                };
                // Don't let a congested channel queue up player actions.
                let message = json!({
                    "t": "phone.playback.control",
                    "id": ticket.simple().to_string(),
                    "rev": action.rev,
                    "action": op,
                });
                self.view.congested = wire.try_send(message).is_err();
            }
        }
        Ok(())
    }

    pub fn incoming(&mut self, m: &Value) -> bool {
        let (Some(ticket), Some(rev)) = (self.view.ticket, m["rev"].as_u64()) else {
            return false;
        };
        if rev <= self.view.rev
            || m["id"] != ticket.simple().to_string()
            || m["t"] != "phone.playback.state"
        {
            return false;
        }
        let text =
            |key: &str| twindesk_session::display_name(m[key].as_str().unwrap_or_default(), "");
        let status = match m["state"].as_str() {
            Some("ended") => {
                self.clear(Status::Ended);
                return true;
            }
            Some("permission") if self.deadline.is_some() => Status::Permission,
            Some("waiting") if self.deadline.is_some() => Status::Waiting,
            Some("idle") => {
                self.deadline = None;
                Status::Idle
            }
            Some("track") => {
                let title = text("title");
                let Some(playing) = m["playing"].as_bool() else {
                    return false;
                };
                if title.is_empty() {
                    return false;
                }
                self.deadline = None;
                Status::Playing(Arc::new(Track {
                    title,
                    playing,
                    artist: text("artist"),
                    app: text("app"),
                    toggle: m["toggle"] == true,
                    prev: m["prev"] == true,
                    next: m["next"] == true,
                }))
            }
            _ => return false,
        };
        self.view.status = status;
        self.view.congested = false;
        self.view.rev = rev;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_current_tablet_and_track_can_authorize_playback_actions() {
        let (tx, rx) = flume::bounded(4);
        let mut p = Player::default();
        let mut frame = json!({"t":"phone.playback.state","id":"unsolicited","rev":1,"state":"track",
            "title":"\u{202e}Title","artist":"a".repeat(700),"playing":true,"toggle":true,"next":true});
        assert!(!p.incoming(&frame));
        p.act(p.view.action(Button::Open), &tx).unwrap();
        let open = rx.try_recv().unwrap();
        assert_eq!(open["t"], "phone.playback.open");
        assert!(!p.incoming(&frame));
        p.act(p.view.action(Button::Toggle), &tx).unwrap();
        assert!(rx.is_empty());
        frame["id"] = open["id"].clone();
        assert!(p.incoming(&frame));
        let Status::Playing(ref track) = p.view.status else {
            panic!()
        };
        assert_eq!(track.title, "Title");
        assert_eq!(track.artist.len(), 64);
        let old = p.view.action(Button::Next);
        p.act(p.view.action(Button::Previous), &tx).unwrap();
        assert!(rx.is_empty());
        p.act(p.view.action(Button::Toggle), &tx).unwrap();
        assert_eq!(rx.try_recv().unwrap()["action"], "pause");
        assert!(!p.incoming(&frame));
        frame["rev"] = 2.into();
        assert!(p.incoming(&frame));
        p.act(old, &tx).unwrap();
        assert!(rx.is_empty());
        let stop = p.view.action(Button::Stop);
        p.act(stop, &tx).unwrap();
        assert_eq!(rx.try_recv().unwrap()["t"], "phone.playback.close");
        assert!(!p.view.requested());
        p.act(p.view.action(Button::Open), &tx).unwrap();
        assert_ne!(rx.try_recv().unwrap()["id"], open["id"]);
        p.act(stop, &tx).unwrap();
        assert!(p.view.requested());
        assert!(!p.incoming(&frame));
    }

    #[test]
    fn missing_or_legacy_permission_expires_without_rearming() {
        let (tx, rx) = flume::bounded(1);
        let mut p = Player::default();
        p.act(p.view.action(Button::Open), &tx).unwrap();
        let id = rx.try_recv().unwrap()["id"].clone();
        assert!(!p.incoming(&json!({"t":"phone.media","title":"legacy"})));
        let deadline = p.deadline.unwrap();
        assert!(
            p.incoming(&json!({"t":"phone.playback.state","id":id,"rev":1,"state":"permission"}))
        );
        assert_eq!(p.deadline, Some(deadline));
        p.close(&tx, true).unwrap();
        assert_eq!(rx.try_recv().unwrap()["id"], id);
        assert!(matches!(p.view.status, Status::Expired));
        assert!(!p.incoming(&json!({"t":"phone.playback.state","id":id,"rev":2,"state":"idle"})));
    }
}
