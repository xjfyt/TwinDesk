//! TD-164. The desktop chooses the four tiles and the action for each.
//! Android only echoes an opaque tile ID valid for this specific grant.
use crate::device::{
    SUPPORTED,
    deck::{Output, Volume},
};
use flume::{Sender, TryRecvError};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

const HELLO: Duration = Duration::from_secs(30);
const COOLDOWN: Duration = Duration::from_millis(400);
const TIMEOUT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(40);
const BUTTONS: [(Volume, &str, &str); 4] = [
    (Volume::Down, "down", "#5e5ce6"),
    (Volume::Up, "up", "#0a84ff"),
    (Volume::Mute, "mute", "#ff3b30"),
    (Volume::Unmute, "unmute", "#30b94d"),
];

#[derive(Clone, Copy, Default, Eq, PartialEq, Debug)]
pub enum Status {
    #[default]
    Off,
    Waiting,
    Ready,
    OutputError,
    Expired,
    Busy,
}

#[derive(Clone, Default)]
pub struct View {
    pub status: Status,
    revision: u64,
}

impl View {
    pub fn requested(&self) -> bool {
        matches!(
            self.status,
            Status::Waiting | Status::Ready | Status::OutputError
        )
    }

    pub fn action(&self, english: bool) -> Action {
        Action {
            stop: self.requested(),
            revision: self.revision,
            english,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Action {
    stop: bool,
    revision: u64,
    english: bool,
}

impl Action {
    pub(crate) fn is_stop(&self) -> bool {
        self.stop
    }
}

struct Grant {
    ids: [String; BUTTONS.len()],
    output: Option<Output>,
    pending: Option<(usize, Instant)>,
}

impl Grant {
    fn layout(&self, english: bool) -> Value {
        // The pinned Android catalog supplies the icons, but has no Chinese
        // translations for these actions. Match the desktop's grant dialog.
        let labels = if english {
            ["Volume −5%", "Volume +5%", "Mute", "Unmute"]
        } else {
            ["音量 −5%", "音量 +5%", "静音", "取消静音"]
        };
        let tiles: Vec<_> = BUTTONS
            .iter()
            .enumerate()
            .map(|(i, (_, what, color))| {
                json!({"id":self.ids[i],"x":i%2,"y":i/2,"w":1,"h":1,"color":color,"label":labels[i],
                "action":{"k":"volume","what":what,"step":5}})
            })
            .collect();
        json!({
            "t":"deck.layout","can":["volume"],"caps":{"audio":true},
            "platform":if cfg!(windows) {"windows"} else {"mac"},
            "layout":{"spaces":[{"id":"volume","name":"TwinDesk","kind":"tiles",
                "pages":[{"id":"output","name":"TwinDesk","cols":2,"rows":2,"tiles":tiles}]}]}
        })
    }
}

#[derive(Default)]
pub(crate) struct Deck {
    pub view: View,
    pub deadline: Option<Instant>,
    grant: Option<Grant>,
    last_tap: Option<Instant>,
    english: bool,
}

impl Deck {
    pub fn act(&mut self, action: Action, wire: &Sender<Value>) {
        if action.revision != self.view.revision {
            return;
        }
        if action.stop {
            self.close(wire);
        } else if SUPPORTED && !self.view.requested() {
            self.english = action.english;
            self.offer(wire);
        }
    }

    fn offer(&mut self, wire: &Sender<Value>) {
        self.view.revision = self.view.revision.wrapping_add(1);
        if wire.try_send(json!({"t":"deck.offer"})).is_err() {
            self.view.status = Status::Busy;
            return;
        }
        self.view.status = Status::Waiting;
        self.deadline = Some(Instant::now() + HELLO);
    }

    pub fn close(&mut self, wire: &Sender<Value>) {
        let visible = self.grant.take().is_some();
        self.deadline = None;
        self.view.status = Status::Off;
        self.view.revision = self.view.revision.wrapping_add(1);
        // Revocation is local and unconditional. Clearing the Android UI is
        // best effort, even if the connection is congested or already lost.
        if visible {
            let _ = wire.try_send(json!({"t":"deck.layout","layout":{"spaces":[]},
                "can":[],"caps":{"audio":false}}));
        }
    }

    pub fn incoming(&mut self, m: &Value, wire: &Sender<Value>) {
        let Some(obj) = m.as_object() else { return };
        match m["t"].as_str() {
            Some("deck.hello") if obj.len() == 1 && self.view.status == Status::Waiting => {
                if self.deadline.is_none_or(|until| Instant::now() >= until) {
                    self.close(wire);
                    self.view.status = Status::Expired;
                    return;
                }
                let grant = Grant {
                    ids: std::array::from_fn(|_| Uuid::new_v4().simple().to_string()),
                    output: None,
                    pending: None,
                };
                self.deadline = None;
                if wire.try_send(grant.layout(self.english)).is_err() {
                    self.close(wire);
                    self.view.status = Status::Busy;
                    return;
                }
                self.grant = Some(grant);
                self.view.status = Status::Ready;
            }
            Some("deck.run") if obj.len() == 2 => {
                let Some(id) = m["id"].as_str().filter(|id| id.len() == 32) else {
                    return;
                };
                self.tap(id, wire);
            }
            _ => {}
        }
    }

    fn tap(&mut self, id: &str, wire: &Sender<Value>) {
        let Some(grant) = &mut self.grant else { return };
        let Some(i) = grant.ids.iter().position(|key| key == id) else {
            return;
        };
        let now = Instant::now();
        if grant.pending.is_some()
            || self
                .last_tap
                .is_some_and(|last| now.duration_since(last) < COOLDOWN)
        {
            return;
        }
        self.last_tap = Some(now);
        let until = now + TIMEOUT;
        grant.pending = Some((i, until));
        if grant.output.is_none() {
            grant.output = Output::open();
        }
        if grant
            .output
            .as_ref()
            .is_some_and(|output| output.requests.try_send((BUTTONS[i].0, until)).is_ok())
        {
            self.deadline = Some(now + POLL);
        } else {
            self.tick(wire);
        }
    }

    pub fn tick(&mut self, wire: &Sender<Value>) {
        self.deadline = None;
        if self.view.status == Status::Waiting {
            self.close(wire);
            self.view.status = Status::Expired;
            return;
        }
        let Some(grant) = &mut self.grant else { return };
        let Some((i, until)) = grant.pending else {
            return;
        };
        let ok = match grant
            .output
            .as_ref()
            .map(|output| output.replies.try_recv())
        {
            Some(Ok(ok)) => ok,
            Some(Err(TryRecvError::Empty)) if Instant::now() < until => {
                self.deadline = Some((Instant::now() + POLL).min(until));
                return;
            }
            _ => false,
        };
        grant.pending = None;
        self.view.status = if ok {
            Status::Ready
        } else {
            grant.output = None;
            Status::OutputError
        };
        let mut done = json!({"t":"deck.done","id":grant.ids[i],"ok":ok});
        if !ok {
            done["why"] = if self.english {
                "Volume control unavailable"
            } else {
                "无法调节电脑音量"
            }
            .into();
        }
        let _ = wire.try_send(done);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_output(deck: &mut Deck) -> (flume::Receiver<(Volume, Instant)>, Sender<bool>) {
        let (requests, actions) = flume::bounded(1);
        let (result, replies) = flume::bounded(1);
        deck.grant.as_mut().unwrap().output = Some(Output { requests, replies });
        (actions, result)
    }

    fn authorize(deck: &mut Deck, wire: &Sender<Value>, frames: &flume::Receiver<Value>) -> Value {
        deck.offer(wire);
        assert_eq!(frames.try_recv().unwrap(), json!({"t":"deck.offer"}));
        deck.incoming(&json!({"t":"deck.hello"}), wire);
        let layout = frames.try_recv().unwrap();
        assert_eq!(layout["t"], "deck.layout");
        assert_eq!(layout["can"], json!(["volume"]));
        assert_eq!(layout["caps"], json!({"audio":true}));
        assert!(deck.deadline.is_none());
        layout["layout"]["spaces"][0]["pages"][0]["tiles"].clone()
    }

    #[test]
    fn only_a_local_offer_can_authorize_a_fresh_fixed_layout() {
        let (wire, frames) = flume::bounded(4);
        let mut deck = Deck::default();
        let stale = deck.view.action(false);
        let hello = json!({"t":"deck.hello"});
        deck.incoming(&hello, &wire);
        assert!(!deck.view.requested());
        assert!(frames.is_empty());
        let tiles = authorize(&mut deck, &wire, &frames);
        assert_eq!(tiles.as_array().unwrap().len(), 4);
        for (i, what) in ["down", "up", "mute", "unmute"].iter().enumerate() {
            assert_eq!(
                tiles[i]["action"],
                json!({"k":"volume","what":what,"step":5})
            );
            let id = tiles[i]["id"].as_str().unwrap();
            assert_eq!(id.len(), 32);
            assert!(
                id.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            );
        }
        deck.incoming(&hello, &wire);
        assert!(frames.is_empty());
        let stop = deck.view.action(false);
        deck.act(stop, &wire);
        assert_eq!(frames.try_recv().unwrap()["layout"]["spaces"], json!([]));
        deck.act(stale, &wire);
        assert!(!deck.view.requested());
        let fresh = authorize(&mut deck, &wire, &frames);
        deck.act(stop, &wire);
        assert!(deck.view.requested());
        assert_ne!(tiles[0]["id"], fresh[0]["id"]);
        let (actions, _result) = mock_output(&mut deck);
        deck.incoming(&json!({"t":"deck.run","id":tiles[0]["id"]}), &wire);
        assert!(actions.is_empty());
        assert!(deck.last_tap.is_none());
    }

    #[test]
    fn only_current_ids_run_once_and_never_accept_arguments_or_queue_more() {
        let (wire, frames) = flume::bounded(4);
        let mut deck = Deck::default();
        let tiles = authorize(&mut deck, &wire, &frames);
        let (actions, result) = mock_output(&mut deck);
        let id = &tiles[1]["id"];
        for invalid in [
            json!({"t":"deck.run","id":id,"cmd":"lock"}),
            json!({"t":"deck.run","id":id,"action":{"k":"volume","what":"set"}}),
            json!({"t":"deck.set","id":id}),
            json!({"t":"deck.save","id":id}),
            json!({"t":"deck.run","id":"00000000000000000000000000000000"}),
        ] {
            deck.incoming(&invalid, &wire);
        }
        assert!(actions.is_empty());
        let run = json!({"t":"deck.run","id":id});
        deck.incoming(&run, &wire);
        assert_eq!(actions.try_recv().unwrap().0, Volume::Up);
        deck.last_tap = None;
        deck.incoming(&run, &wire);
        assert!(actions.is_empty());
        result.try_send(true).unwrap();
        deck.tick(&wire);
        assert_eq!(
            frames.try_recv().unwrap(),
            json!({"t":"deck.done","id":id,"ok":true})
        );
        assert!(deck.deadline.is_none());
        deck.incoming(&run, &wire);
        assert_eq!(actions.try_recv().unwrap().0, Volume::Up);
        result.try_send(false).unwrap();
        deck.tick(&wire);
        assert_eq!(deck.view.status, Status::OutputError);
        assert_eq!(frames.try_recv().unwrap()["ok"], false);
        let (actions, _result) = mock_output(&mut deck);
        deck.last_tap = Some(Instant::now());
        deck.incoming(&run, &wire);
        assert!(actions.is_empty());
        assert!(deck.deadline.is_none());
    }

    #[test]
    fn revoke_and_timeout_cancel_the_output_worker() {
        for revoke in [true, false] {
            let (wire, frames) = flume::bounded(1);
            let mut deck = Deck::default();
            let tiles = authorize(&mut deck, &wire, &frames);
            let (actions, result) = mock_output(&mut deck);
            deck.incoming(&json!({"t":"deck.run","id":tiles[2]["id"]}), &wire);
            assert_eq!(actions.try_recv().unwrap().0, Volume::Mute);
            if revoke {
                deck.close(&wire);
                assert!(!deck.view.requested());
            } else {
                deck.grant.as_mut().unwrap().pending = Some((2, Instant::now()));
                deck.tick(&wire);
                assert_eq!(deck.view.status, Status::OutputError);
            }
            assert!(actions.is_disconnected());
            assert!(result.try_send(true).is_err());
            assert!(deck.deadline.is_none());
        }
    }

    #[test]
    fn late_hello_and_full_outbox_fail_closed() {
        let (wire, frames) = flume::bounded(1);
        let mut deck = Deck::default();
        deck.offer(&wire);
        deck.deadline = Some(Instant::now());
        deck.incoming(&json!({"t":"deck.hello"}), &wire);
        assert_eq!(deck.view.status, Status::Expired);
        deck.offer(&wire);
        assert_eq!(deck.view.status, Status::Busy);
        assert!(!deck.view.requested());
        frames.try_recv().unwrap();
        authorize(&mut deck, &wire, &frames);
        wire.try_send(json!({})).unwrap();
        deck.close(&wire);
        assert!(deck.grant.is_none());
        assert!(deck.deadline.is_none());
        assert!(!deck.view.requested());
    }
}
