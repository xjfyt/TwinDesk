//! Session-only direct messages. No store, background forwarding or implicit
//! clipboard writes. The original Drop protocol syncs history across a mesh,
//! so these narrower grants use their own message types.
use flume::Sender;
use serde_json::{Value, json};
use std::{collections::VecDeque, sync::Arc};
use uuid::Uuid;

const KEEP: usize = 64;
pub const MAX_BYTES: usize = 8192;

pub fn local(v: &super::View) -> bool {
    v.peer.is_some()
        && !v.tablet
        && !v.via_service
        && !v.professional.busy
        && !v.alternate_input
        && v.mode == super::Mode::Home
        && v.presentation_until.is_none()
}

pub fn valid(text: &str) -> bool {
    text.len() <= MAX_BYTES
        && !text.trim().is_empty()
        && !text.chars().any(|c| {
            (c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

#[derive(Clone)]
pub struct Message {
    pub key: u64,
    pub text: Arc<str>,
    pub at: std::time::SystemTime,
    sent: Option<u64>,
}

impl Message {
    pub fn outgoing(&self) -> bool {
        self.sent.is_some()
    }
}

#[derive(Clone, Default)]
pub struct View {
    pub supported: bool,
    pub items: Arc<VecDeque<Message>>,
    pub unread: usize,
    pub busy: bool,
    local: Option<Uuid>,
    peer: Option<Uuid>,
    acknowledged: u64,
    read_through: u64,
    posted: u64,
    last_key: u64,
    draft_revision: u64,
}

#[derive(Clone)]
pub enum Command {
    Open,
    Close,
    Post(String),
    Copy(u64),
    Clear,
    Read,
}

#[derive(Clone)]
pub struct Action {
    command: Command,
    local: Option<Uuid>,
    peer: Option<Uuid>,
    last_key: u64,
    posted: u64,
}

impl View {
    pub fn open(&self) -> bool {
        self.local.is_some()
    }
    pub fn invited(&self) -> bool {
        self.peer.is_some()
    }
    pub fn ready(&self) -> bool {
        self.open() && self.invited()
    }
    pub fn delivered(&self, item: &Message) -> bool {
        item.sent.is_some_and(|seq| seq <= self.acknowledged)
    }
    pub fn draft_revision(&self) -> u64 {
        self.draft_revision
    }
    pub fn same_draft(&self, other: &Self) -> bool {
        self.ready()
            && self.local == other.local
            && self.peer == other.peer
            && self.posted == other.posted
    }
    pub fn action(&self, command: Command) -> Action {
        Action {
            command,
            local: self.local,
            peer: self.peer,
            last_key: self.last_key,
            posted: self.posted,
        }
    }
    fn push(&mut self, text: &str, sent: Option<u64>) {
        self.last_key += 1;
        let items = Arc::make_mut(&mut self.items);
        if items.len() == KEEP
            && let Some(old) = items.pop_back()
            && !old.outgoing()
            && old.key > self.read_through
        {
            self.unread = self.unread.saturating_sub(1);
        }
        items.push_front(Message {
            key: self.last_key,
            text: text.into(),
            at: std::time::SystemTime::now(),
            sent,
        });
        self.unread = (self.unread + usize::from(sent.is_none())).min(KEEP);
    }
    fn clear(&mut self) {
        self.items = Arc::default();
        self.unread = 0;
        self.busy = false;
        self.draft_revision += 1;
    }
}

#[derive(Default)]
pub(crate) struct Room {
    pub view: View,
    hello_pending: bool,
    announce: bool,
    receipt: bool,
    received: u64,
}

fn id(m: &Value, field: &str) -> Option<Uuid> {
    let s = m[field].as_str()?;
    (s.len() == 32)
        .then(|| Uuid::parse_str(s).ok())
        .flatten()
        .filter(|x| !x.is_nil())
}

impl Room {
    // Coalesce unsent control frames. Heartbeats retry them without waking
    // another thread. User text never goes into an automatic retry queue.
    pub fn flush(&mut self, tx: &Sender<Value>) {
        if self.hello_pending {
            self.hello_pending = tx
                .try_send(json!({"t":"td.chat.hello","version":1}))
                .is_err();
            if self.hello_pending {
                return;
            }
        }
        if self.announce {
            let token = self.view.local.map(|id| id.simple().to_string());
            self.announce = tx
                .try_send(json!({"t":"td.chat.ready","id":token}))
                .is_err();
        }
        if !self.announce
            && self.receipt
            && let (Some(local), Some(peer)) = (self.view.local, self.view.peer)
        {
            self.receipt = tx
                .try_send(json!({"t":"td.chat.ack","from":local.simple().to_string(),
                "to":peer.simple().to_string(),"seq":self.received}))
                .is_err();
        }
    }

    // Piggyback on ordinary desktop greetings. A login or tablet channel
    // never grants access merely by receiving an unsolicited chat packet.
    pub fn hello(&mut self, m: &Value) -> bool {
        if self.view.supported || m["tdChat"] != 1 {
            return false;
        }
        let supported = match m["t"].as_str() {
            Some("device.hello") => m["desktop"] == 1,
            Some("notify.hello") => m["version"] == 1 && m["sender"] == false,
            _ => false,
        };
        self.view.supported = supported;
        supported
    }

    pub fn tablet(&mut self, m: &Value, tx: &Sender<Value>) -> bool {
        if m["t"] != "td.chat.hello" {
            return self.incoming(m, tx);
        }
        if self.view.supported || m["version"] != 1 {
            return false;
        }
        self.hello_pending = true;
        self.flush(tx);
        self.view.supported = true;
        true
    }

    pub fn incoming(&mut self, m: &Value, tx: &Sender<Value>) -> bool {
        let v = &mut self.view;
        if !v.supported {
            return false;
        }
        let kind = m["t"].as_str().unwrap_or_default();
        if kind == "td.chat.ready" {
            let peer = match m.get("id") {
                Some(Value::Null) => None,
                Some(Value::String(_)) => {
                    let Some(token) = id(m, "id") else {
                        return false;
                    };
                    Some(token)
                }
                _ => return false,
            };
            if v.peer == peer {
                return false;
            }
            // A new remote grant cannot inherit permission from a retired chat.
            if v.peer.is_some() && v.local.take().is_some() {
                self.announce = true;
            }
            v.peer = peer;
            v.clear();
            self.received = 0;
            self.receipt = false;
            self.flush(tx);
            return true;
        }
        if !v.ready() || id(m, "from") != v.peer || id(m, "to") != v.local {
            return false;
        }
        let Some(seq) = m["seq"].as_u64().filter(|&seq| seq > 0) else {
            return false;
        };
        match kind {
            "td.chat.ack" if seq > v.acknowledged && seq <= v.posted => {
                v.acknowledged = seq;
                true
            }
            "td.chat.text" if seq > self.received => {
                let Some(text) = m["text"].as_str().filter(|s| valid(s)) else {
                    return false;
                };
                self.received = seq;
                v.push(text, None);
                self.receipt = true;
                self.flush(tx);
                true
            }
            _ => false,
        }
    }

    pub fn act(&mut self, action: Action, home: bool, tx: &Sender<Value>) -> Option<String> {
        let v = &mut self.view;
        if !v.supported || action.local != v.local || !home {
            return None;
        }
        match action.command {
            Command::Open if !v.open() => {
                v.local = Some(Uuid::new_v4());
                self.announce = true;
            }
            Command::Close if v.open() => {
                v.local = None;
                v.clear();
                self.announce = true;
                self.receipt = false;
            }
            _ if !v.ready() || v.peer != action.peer => return None,
            Command::Read | Command::Clear => {
                // A click on an old snapshot must not erase an unseen message.
                v.read_through = v.read_through.max(action.last_key);
                if matches!(action.command, Command::Clear) {
                    Arc::make_mut(&mut v.items).retain(|item| item.key > action.last_key);
                }
                v.unread = v
                    .items
                    .iter()
                    .take_while(|item| item.key > v.read_through)
                    .filter(|item| !item.outgoing())
                    .count()
                    .min(v.unread);
            }
            Command::Copy(key) => {
                return v
                    .items
                    .iter()
                    .find(|i| i.key == key)
                    .map(|i| i.text.to_string());
            }
            Command::Post(text) if action.posted == v.posted && valid(&text) => {
                let seq = v.posted + 1;
                let packet = json!({"t":"td.chat.text","from":v.local.unwrap().simple().to_string(),
                    "to":v.peer.unwrap().simple().to_string(),"seq":seq,"text":text});
                v.busy = self.announce || tx.try_send(packet).is_err();
                if !v.busy {
                    v.posted = seq;
                    v.draft_revision += 1;
                    v.push(&text, Some(seq));
                }
            }
            _ => return None,
        }
        self.flush(tx);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flume::{Receiver, bounded};

    fn connected() -> (Room, Room, Sender<Value>, Receiver<Value>) {
        let (mut a, mut b) = (Room::default(), Room::default());
        let (tx, rx) = bounded(1);
        assert!(!a.hello(&json!({"t":"device.hello","desktop":1})));
        a.act(a.view.action(Command::Open), true, &tx);
        assert!(!a.view.open() && rx.is_empty());
        assert!(a.hello(&json!({"t":"device.hello","desktop":1,"tdChat":1})));
        assert!(b.hello(&json!({"t":"notify.hello","version":1,"sender":false,"tdChat":1})));
        a.act(a.view.action(Command::Open), true, &tx);
        assert!(b.incoming(&rx.try_recv().unwrap(), &tx));
        b.act(b.view.action(Command::Post("too early".into())), true, &tx);
        assert!(rx.is_empty() && !b.view.ready());
        b.act(b.view.action(Command::Open), true, &tx);
        assert!(a.incoming(&rx.try_recv().unwrap(), &tx));
        assert!(a.view.ready() && b.view.ready());
        (a, b, tx, rx)
    }

    #[test]
    fn tablet_hello_is_ordered_before_consent_and_isolated_from_primary() {
        let (tx, rx) = bounded(1);
        let mut tablet = Room::default();
        let mut primary = Room::default();
        let greeting = json!({"t":"td.chat.hello","version":1});
        let peer = json!({"t":"td.chat.ready","id":"ab".repeat(16)});
        assert!(!tablet.tablet(&peer, &tx));
        assert!(!primary.incoming(&greeting, &tx));
        tx.try_send(Value::Null).unwrap();
        assert!(tablet.tablet(&greeting, &tx));
        assert!(!tablet.tablet(&greeting, &tx));
        tablet.act(tablet.view.action(Command::Open), true, &tx);
        assert_eq!(rx.try_recv().unwrap(), Value::Null);
        tablet.flush(&tx);
        assert_eq!(rx.try_recv().unwrap(), greeting);
        tablet.flush(&tx);
        assert_eq!(rx.try_recv().unwrap()["t"], "td.chat.ready");
        assert!(!tablet.view.ready() && tablet.tablet(&peer, &tx));
        assert!(tablet.view.ready() && !primary.view.supported);
        tablet.act(tablet.view.action(Command::Post("hi".into())), true, &tx);
        let text = rx.try_recv().unwrap();
        assert_eq!(text["to"], peer["id"]);
        assert!(!primary.incoming(&text, &tx));
        assert!(tablet.tablet(&json!({"t":"td.chat.ready","id":null}), &tx));
        assert!(tablet.view.items.is_empty() && !tablet.view.open());
    }

    #[test]
    fn two_permissions_are_required_and_delivery_is_not_a_read_receipt() {
        let (mut a, mut b, tx, rx) = connected();
        let post = a.view.action(Command::Post("hello\n链接".into()));
        a.act(post.clone(), false, &tx);
        assert!(rx.is_empty());
        a.act(post.clone(), true, &tx);
        let packet = rx.try_recv().unwrap();
        a.act(post, true, &tx);
        assert!(rx.is_empty());
        assert!(!a.view.delivered(&a.view.items[0]));
        let mut wrong = packet.clone();
        wrong["to"] = json!(Uuid::new_v4().simple().to_string());
        assert!(!b.incoming(&wrong, &tx));
        assert!(b.incoming(&packet, &tx));
        assert!(!b.incoming(&packet, &tx));
        assert!(a.incoming(&rx.try_recv().unwrap(), &tx));
        assert!(a.view.delivered(&a.view.items[0]));
        assert_eq!(b.view.unread, 1);
        let copy = b.view.action(Command::Copy(b.view.items[0].key));
        assert_eq!(
            b.act(copy.clone(), true, &tx).as_deref(),
            Some("hello\n链接")
        );
        b.act(b.view.action(Command::Read), true, &tx);
        assert_eq!(b.view.unread, 0);
        assert!(rx.is_empty());
        b.act(b.view.action(Command::Clear), true, &tx);
        assert!(b.act(copy, true, &tx).is_none());
        assert_eq!(a.view.items.len(), 1);
    }

    #[test]
    fn saturated_wire_retries_only_controls_and_revocation_retires_drafts() {
        let (mut a, mut b, tx, rx) = connected();
        let old = a.view.clone();
        tx.try_send(json!({})).unwrap();
        let send = a.view.action(Command::Post("abc".into()));
        a.act(send.clone(), true, &tx);
        assert!(a.view.busy && old.same_draft(&a.view));
        rx.try_recv().unwrap();
        a.flush(&tx);
        assert!(rx.is_empty());
        a.act(send, true, &tx);
        let packet = rx.try_recv().unwrap();
        let stale = a.view.action(Command::Post("later".into()));
        tx.try_send(json!({})).unwrap();
        assert!(b.incoming(&packet, &tx));
        b.act(b.view.action(Command::Close), true, &tx);
        assert!(b.view.items.is_empty() && !b.incoming(&packet, &tx));
        rx.try_recv().unwrap();
        b.flush(&tx);
        assert!(a.incoming(&rx.try_recv().unwrap(), &tx));
        assert!(!a.view.open() && a.view.items.is_empty());
        assert!(b.incoming(&rx.try_recv().unwrap(), &tx));
        a.act(stale, true, &tx);
        assert!(rx.is_empty());
    }

    #[test]
    fn clear_keeps_messages_received_after_click_and_history_is_bounded() {
        let (mut a, _, tx, _) = connected();
        a.view.push("first", None);
        let clear = a.view.action(Command::Clear);
        a.view.push("second", None);
        a.act(clear, true, &tx);
        assert_eq!(a.view.items.len(), 1);
        assert_eq!(a.view.unread, 1);
        for _ in 0..KEEP {
            a.view.push("out", Some(42));
        }
        assert_eq!(a.view.items.len(), KEEP);
        assert_eq!(a.view.unread, 0);
        for _ in 0..KEEP + 1 {
            a.view.push("in", None);
        }
        assert_eq!(a.view.unread, KEEP);
        assert!(valid(&"x".repeat(MAX_BYTES)));
        for text in [" \t\n", "bad\u{202E}", "nul\0", &"字".repeat(MAX_BYTES)] {
            assert!(!valid(text));
        }
    }
    #[test]
    fn session_reset_and_input_changes_hide_messages_and_retire_commands() {
        let (a, _, _, _) = connected();
        let mut state = crate::View {
            peer: Some("host".into()),
            chat: a.view,
            ..Default::default()
        };
        assert!(local(&state));
        state.alternate_input = true;
        assert!(!local(&state));
        state.alternate_input = false;
        state.presentation_until = Some(std::time::Instant::now());
        assert!(!local(&state));
        state.presentation_until = None;
        state.mode = crate::Mode::Driven;
        assert!(!local(&state));
        state.reset_session();
        assert!(!state.chat.supported && !state.chat.open() && !local(&state));
    }
}
