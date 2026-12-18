use crate::{ClipResult, picture::MAX_PNG};
use base64_simd::STANDARD;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use twindesk_core::clipboard::Stamp;

const PART: usize = 256 * 1024;
const INVALID: &str = "剪贴板图片分片无效或已过期";
const TIMEOUT: Duration = Duration::from_secs(60);
const FLOW_PART: usize = 32 * 1024;
const WINDOW: usize = 3;
const IDLE: Duration = Duration::from_secs(15);
const FLOW_TIMEOUT: Duration = Duration::from_secs(180);

fn chunk(flow: bool) -> usize {
    if flow { FLOW_PART } else { PART }
}

// TwinDesk 3.3.5 shared/clipqueue.js. Borrow only validated text from
// the envelope; no other field can become a local action.
pub const QUEUE_ITEMS: usize = 50;
pub const QUEUE_BYTES: usize = 1024 * 1024;
pub fn queued_text(m: &Value, now: u64) -> ClipResult<Vec<(&str, u64)>> {
    const INVALID_QUEUE: &str = "离线文字无效或超出容量";
    let items = m["items"]
        .as_array()
        .filter(|items| (1..=QUEUE_ITEMS).contains(&items.len()))
        .ok_or(INVALID_QUEUE)?;
    let mut total = 0;
    let mut result = Vec::with_capacity(items.len());
    for item in items {
        let text = item["text"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= crate::MAX_TEXT && !s.contains('\0'))
            .ok_or(INVALID_QUEUE)?;
        total += text.len();
        if total > QUEUE_BYTES {
            return Err(INVALID_QUEUE);
        }
        let at = item["at"]
            .as_u64()
            .filter(|&t| t > 0 && t <= now.saturating_add(60_000))
            .unwrap_or(now);
        result.push((text, at));
    }
    Ok(result)
}

#[test]
fn queue_bounds_cover_utf8_and_invalid_entries() {
    let valid = json!({"items":[{"text":"first", "at":1},{"text":"next","at":1_000_000}]});
    assert_eq!(
        queued_text(&valid, 10).unwrap(),
        [("first", 1), ("next", 10)]
    );
    for invalid in [
        json!({"items":[{"text":"ok"},{"text":"bad\u{0}"}]}),
        json!({"items":vec![json!({"text":"x"});QUEUE_ITEMS+1]}),
        json!({"items":[{"text":"界".repeat(crate::MAX_TEXT/3+1)}]}),
        json!({"items":vec![json!({"text":"x".repeat(crate::MAX_TEXT)});5]}),
    ] {
        assert!(queued_text(&invalid, 10).is_err());
    }
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 512 && id.encode_utf16().count() <= 128
}

#[derive(Clone)]
pub struct Origin {
    pub stamp: Option<Stamp>,
    pub from: Option<String>,
    image_id: Option<String>,
}

impl Origin {
    pub fn parse(m: &Value) -> Option<Self> {
        // Older one-to-one clients omit both fields. A malformed stamp must
        // never get upgraded to a fresh legacy copy on arrival.
        let stamp = match (m.get("ts"), m.get("o")) {
            (None, None) => None,
            (Some(ts), Some(o)) => Some(Stamp {
                ts: ts.as_u64().filter(|t| (1..1 << 53).contains(t))?,
                o: o.as_str().filter(|s| valid_id(s))?.to_owned(),
            }),
            _ => return None,
        };
        let from = match m.get("from") {
            None => None,
            Some(s) => Some(s.as_str().filter(|s| valid_id(s))?.to_owned()),
        };
        let image_id = if m["t"] == "clip.image" {
            Some(m["id"].as_str().filter(|s| valid_id(s))?.to_owned())
        } else {
            None
        };
        Some(Self {
            stamp,
            from,
            image_id,
        })
    }

    pub fn identifiable(&self) -> bool {
        self.stamp.is_some() || self.image_id.is_some()
    }

    pub fn repeats(&self, previous: &Origin) -> bool {
        (self.stamp.is_some() && self.stamp == previous.stamp)
            || (self.image_id.is_some() && self.image_id == previous.image_id)
    }
}

fn decode(v: &Value, limit: usize) -> ClipResult<Vec<u8>> {
    let s = v
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= limit.div_ceil(3) * 4)
        .ok_or(INVALID)?;
    let bytes = STANDARD.decode_to_vec(s).map_err(|_| INVALID)?;
    if bytes.len() > limit {
        return Err(INVALID);
    }
    Ok(bytes)
}

pub struct Incoming {
    size: usize,
    pub origin: Origin,
    pub png: Vec<u8>,
    pub flow: bool,
    started: Instant,
    progress: Instant,
}

impl Incoming {
    pub fn percent(&self) -> Option<u8> {
        (self.started.elapsed() >= Duration::from_millis(300))
            .then(|| (100 * self.png.len() / self.size) as u8)
    }

    pub fn header(m: &Value, origin: Origin) -> ClipResult<Self> {
        let flow = m["flow"] == 1;
        let (size, png) = if let Some(data) = m.get("png") {
            if flow {
                return Err(INVALID);
            }
            let png = decode(data, MAX_PNG)?;
            (png.len(), png)
        } else {
            let size = m["bytes"]
                .as_u64()
                .filter(|n| (9..=MAX_PNG as u64).contains(n))
                .ok_or(INVALID)? as usize;
            if m["parts"].as_u64() != Some(size.div_ceil(chunk(flow)) as u64) {
                return Err(INVALID);
            }
            (size, Vec::new())
        };
        Ok(Self {
            size,
            origin,
            png,
            flow,
            started: Instant::now(),
            progress: Instant::now(),
        })
    }

    pub fn expired(&self) -> bool {
        self.progress.elapsed() >= IDLE
            || self.started.elapsed() >= if self.flow { FLOW_TIMEOUT } else { TIMEOUT }
    }

    pub fn matches(&self, m: &Value) -> bool {
        m["id"].as_str() == self.origin.image_id.as_deref()
    }

    pub fn reply(&self, stopped: bool) -> Option<Value> {
        self.flow.then(|| {
            json!({"t":"clip.image.ack", "id":self.origin.image_id,
            "count":self.png.len().div_ceil(FLOW_PART), "stopped":stopped})
        })
    }

    pub fn complete(&self) -> bool {
        self.png.len() == self.size
    }

    pub fn part(&mut self, m: &Value) -> ClipResult<()> {
        if !self.matches(m) {
            return Ok(()); // straggler from a cancelled transfer
        }
        let part = chunk(self.flow);
        if self.complete()
            || self.expired()
            || m["i"].as_u64() != Some((self.png.len() / part) as u64)
        {
            return Err(INVALID);
        }
        let n = part.min(self.size - self.png.len());
        let encoded = m["data"].as_str().ok_or(INVALID)?;
        if encoded.len() != n.div_ceil(3) * 4
            || STANDARD.decoded_length(encoded.as_bytes()).ok() != Some(n)
        {
            return Err(INVALID);
        }
        // Decode into the final buffer. Validate the exact decoded length
        // before appending so a wrongly padded tail cannot grow it.
        STANDARD
            .decode_append(encoded, &mut self.png)
            .map_err(|_| INVALID)?;
        if self.png.len() == n && n < self.size {
            // Only reserve the full size after a valid first part.
            crate::picture::check_header(&self.png)?;
            self.png.reserve_exact(self.size - n);
        }
        self.progress = Instant::now();
        Ok(())
    }
}

pub struct Outgoing {
    next: Option<Value>,
    id: String,
    png: Option<Arc<Vec<u8>>>,
    offset: usize,
    flow: bool,
    sent_header: bool,
    acknowledged: usize,
    started: Instant,
    progress: Instant,
}

impl Outgoing {
    pub fn percent(&self) -> Option<u8> {
        let size = self.png.as_ref()?.len();
        let received = if self.flow {
            (self.acknowledged * FLOW_PART).min(size)
        } else {
            self.offset
        };
        (self.started.elapsed() >= Duration::from_millis(300))
            .then(|| (100 * received / size) as u8)
    }

    pub fn text(text: String, stamp: Stamp) -> Self {
        let mut msg = json!({"t":"clip", "ts":stamp.ts, "o":stamp.o});
        msg["text"] = Value::String(text);
        Self {
            next: Some(msg),
            id: String::new(),
            png: None,
            offset: 0,
            sent_header: false,
            acknowledged: 0,
            started: Instant::now(),
            progress: Instant::now(),
            flow: false,
        }
    }

    pub fn image((png, w, h): (Arc<Vec<u8>>, u32, u32), stamp: Stamp, flow: bool) -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let mut header = json!({
            "t":"clip.image", "id":id, "w":w, "h":h, "bytes":png.len(),
            "parts":png.len().div_ceil(chunk(flow)), "ts":stamp.ts, "o":stamp.o
        });
        if flow {
            header["flow"] = Value::from(1);
        }
        Self {
            next: Some(header),
            id,
            png: Some(png),
            offset: 0,
            sent_header: false,
            acknowledged: 0,
            started: Instant::now(),
            progress: Instant::now(),
            flow,
        }
    }

    pub fn is_image(&self) -> bool {
        self.png.is_some()
    }

    pub fn expired(&self) -> bool {
        if self.flow {
            self.progress.elapsed() >= IDLE || self.started.elapsed() >= FLOW_TIMEOUT
        } else {
            self.started.elapsed() >= TIMEOUT
        }
    }

    pub fn cancel(&self) -> Option<Value> {
        (self.flow && self.sent_header).then(|| json!({"t":"clip.image.cancel","id":self.id}))
    }

    // A duplicate, stale or premature ACK grants no credit and cannot reset
    // the idle deadline. Return true only for an explicit receiver stop.
    pub fn acknowledge(&mut self, m: &Value) -> bool {
        if !self.flow || !self.sent_header || m["id"].as_str() != Some(self.id.as_str()) {
            return false;
        }
        if m["stopped"] == true {
            return true;
        }
        if let Some(count) = m["count"].as_u64()
            && count > self.acknowledged as u64
            && count <= self.offset.div_ceil(FLOW_PART) as u64
        {
            self.acknowledged = count as usize;
            self.progress = Instant::now();
        }
        false
    }

    fn complete(&self) -> bool {
        self.png.as_ref().is_none_or(|png| {
            self.offset == png.len()
                && (!self.flow || self.acknowledged == png.len().div_ceil(FLOW_PART))
        })
    }

    pub fn waiting(&self) -> bool {
        self.flow
            && !self.complete()
            && (self.offset.div_ceil(FLOW_PART) >= self.acknowledged + WINDOW
                || self
                    .png
                    .as_ref()
                    .is_some_and(|png| self.offset == png.len()))
    }

    // With flow control the receiver also limits the number of queued
    // parts. Let these small frames coexist with up to 12 file frames.
    fn room(&self, tx: &flume::Sender<Value>) -> bool {
        tx.len() < (if self.flow { 16 } else { 2 }) && !tx.is_full()
    }

    pub fn ready_for_part(&self, tx: &flume::Sender<Value>) -> bool {
        self.next.is_none()
            && self.is_image()
            && !self.waiting()
            && !self.complete()
            && self.room(tx)
    }

    // Only advance the cursor when the exact frame entered the queue.
    pub fn pump(&mut self, tx: &flume::Sender<Value>) -> bool {
        if self.is_image() && self.complete() {
            return true;
        }
        if self.waiting() || (self.is_image() && !self.room(tx)) {
            return false;
        }
        let part = chunk(self.flow);
        let msg = self.next.take().unwrap_or_else(|| {
            let png = self.png.as_ref().expect("pending image part");
            let end = (self.offset + part).min(png.len());
            let mut m = json!({"t":"clip.image.part", "id":self.id, "i":self.offset / part});
            m["data"] = Value::String(STANDARD.encode_to_string(&png[self.offset..end]));
            m
        });
        match tx.try_send(msg) {
            Ok(()) => {
                if let Some(png) = &self.png {
                    if self.sent_header {
                        self.offset = (self.offset + part).min(png.len());
                    }
                    self.sent_header = true;
                }
                self.complete()
            }
            Err(e) => {
                self.next = Some(e.into_inner());
                false
            }
        }
    }
}

#[cfg(test)]
pub fn test_prefix(len: usize) -> Vec<u8> {
    let mut bytes = crate::picture::for_system(&image::RgbaImage::new(1, 1)).unwrap();
    bytes.resize(len, 0);
    bytes
}

#[test]
fn invalid_png_never_reserves_the_whole_image() {
    let m = json!({"t":"clip.image", "id":"image", "flow":1, "bytes":MAX_PNG, "parts":MAX_PNG/FLOW_PART});
    let mut incoming = Incoming::header(&m, Origin::parse(&m).unwrap()).unwrap();
    assert!(
        incoming
            .part(&json!({"id":"image","i":0,"data":STANDARD.encode_to_string(vec![0;FLOW_PART])}))
            .is_err()
    );
    assert!(incoming.png.capacity() < MAX_PNG);
}

#[test]
fn image_window_reopens_on_drain_and_reassembles_without_growth() {
    let bytes = Arc::new(test_prefix(PART * 2 + 1));
    let mut outgoing = Outgoing::image(
        (bytes.clone(), 1, 1),
        Stamp {
            ts: 1,
            o: "local".into(),
        },
        false,
    );
    let (tx, rx) = flume::bounded(5);
    assert!(!outgoing.pump(&tx));
    assert!(outgoing.ready_for_part(&tx));
    assert!(!outgoing.pump(&tx));
    assert!(!outgoing.ready_for_part(&tx));
    assert!(!outgoing.pump(&tx));
    let header = rx.recv().unwrap();
    assert!(outgoing.ready_for_part(&tx));
    let mut incoming = Incoming::header(&header, Origin::parse(&header).unwrap()).unwrap();
    assert_eq!(incoming.png.capacity(), 0);
    incoming.part(&rx.recv().unwrap()).unwrap();
    let capacity = incoming.png.capacity();
    let data = incoming.png.as_ptr();
    assert!(!outgoing.pump(&tx));
    assert!(outgoing.pump(&tx));
    assert!(!outgoing.ready_for_part(&tx));
    for _ in 0..2 {
        incoming.part(&rx.try_recv().unwrap()).unwrap();
    }
    assert!(incoming.complete());
    assert_eq!(incoming.png.capacity(), capacity);
    assert_eq!(incoming.png.as_ptr(), data);
    assert_eq!(&incoming.png, bytes.as_ref());
}

#[test]
fn image_rejects_bad_tail_before_appending() {
    let m = json!({"t":"clip.image", "id":"image", "bytes":PART+1, "parts":2});
    let mut incoming = Incoming::header(&m, Origin::parse(&m).unwrap()).unwrap();
    incoming
        .part(&json!({"id":"image","i":0,"data":STANDARD.encode_to_string(test_prefix(PART))}))
        .unwrap();
    let capacity = incoming.png.capacity();
    for data in ["AQI=", "A!==", ""] {
        assert!(
            incoming
                .part(&json!({"id":"image","i":1,"data":data}))
                .is_err()
        );
        assert_eq!(incoming.png.len(), PART);
        assert_eq!(incoming.png.capacity(), capacity);
    }
}

#[test]
fn busy_link_reuses_png_and_retries_the_same_part() {
    let bytes = Arc::new(vec![42; PART + 1]);
    let mut outgoing = Outgoing::image(
        (bytes.clone(), 1, 1),
        Stamp {
            ts: 1,
            o: "local".into(),
        },
        false,
    );
    assert!(Arc::ptr_eq(outgoing.png.as_ref().unwrap(), &bytes));
    let (tx, rx) = flume::bounded(1);
    assert!(!outgoing.pump(&tx));
    assert!(!outgoing.pump(&tx));
    assert_eq!(rx.recv().unwrap()["parts"], 2);
    assert!(!outgoing.pump(&tx));
    let part = rx.recv().unwrap();
    assert_eq!(part["i"], 0);
    assert_eq!(decode(&part["data"], PART).unwrap(), bytes[..PART]);
    assert!(outgoing.pump(&tx));
    assert_eq!(rx.recv().unwrap()["i"], 1);
}

#[test]
fn flow_control_requires_real_progress_and_final_receipt() {
    let data = Arc::new(test_prefix(FLOW_PART * WINDOW + 9));
    let mut offer = Outgoing::image(
        (data.clone(), 40, 40),
        Stamp {
            ts: 5,
            o: "local".into(),
        },
        true,
    );
    let (tx, rx) = flume::bounded(20);
    for _ in 0..12 {
        tx.try_send(json!({"t":"file.chunk"})).unwrap();
    }
    assert!(!offer.pump(&tx));
    for _ in 0..WINDOW {
        assert!(offer.ready_for_part(&tx));
        assert!(!offer.pump(&tx));
    }
    assert_eq!(tx.len(), 16);
    for _ in 0..12 {
        assert_eq!(rx.try_recv().unwrap()["t"], "file.chunk");
    }
    let header = rx.try_recv().unwrap();
    assert_eq!(header["flow"], 1);
    assert_eq!(header["parts"], 4);
    let mut incoming = Incoming::header(&header, Origin::parse(&header).unwrap()).unwrap();
    for _ in 0..WINDOW {
        incoming.part(&rx.try_recv().unwrap()).unwrap();
    }
    let mut ack = incoming.reply(false).unwrap();
    let saved = offer.progress;
    ack["count"] = Value::from(4);
    assert!(!offer.acknowledge(&ack));
    assert_eq!(offer.progress, saved);
    assert!(offer.waiting() && !offer.pump(&tx) && rx.is_empty());
    ack["count"] = Value::from(3);
    assert!(!offer.acknowledge(&ack));
    assert!(!offer.pump(&tx));
    assert!(offer.waiting());
    incoming.part(&rx.try_recv().unwrap()).unwrap();
    assert!(incoming.complete());
    assert_eq!(&incoming.png, data.as_ref());
    let saved = offer.progress;
    assert!(!offer.acknowledge(&ack));
    assert_eq!(offer.progress, saved);
    assert!(!offer.acknowledge(&incoming.reply(false).unwrap()));
    assert!(offer.pump(&tx));
    assert!(rx.is_empty());
}

#[test]
fn stale_parts_do_not_extend_idle_deadline() {
    let header = json!({"t":"clip.image","id":"live","flow":1,"bytes":FLOW_PART+1,"parts":2});
    let mut incoming = Incoming::header(&header, Origin::parse(&header).unwrap()).unwrap();
    incoming.progress -= IDLE;
    incoming.part(&json!({"id":"stale","i":1})).unwrap();
    assert!(incoming.expired());
    assert!(incoming.part(&json!({"id":"live","i":0})).is_err());
    assert!(incoming.png.is_empty());
}
