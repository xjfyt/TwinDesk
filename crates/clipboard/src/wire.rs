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
pub const TIMEOUT: Duration = Duration::from_secs(60);

pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 512 && id.encode_utf16().count() <= 128
}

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
    pub started: Instant,
}

impl Incoming {
    pub fn header(m: &Value, origin: Origin) -> ClipResult<Self> {
        let (size, png) = if let Some(data) = m.get("png") {
            let png = decode(data, MAX_PNG)?;
            (png.len(), png)
        } else {
            let size = m["bytes"]
                .as_u64()
                .filter(|n| (9..=MAX_PNG as u64).contains(n))
                .ok_or(INVALID)? as usize;
            if m["parts"].as_u64() != Some(size.div_ceil(PART) as u64) {
                return Err(INVALID);
            }
            (size, Vec::new())
        };
        Ok(Self {
            size,
            origin,
            png,
            started: Instant::now(),
        })
    }

    pub fn complete(&self) -> bool {
        self.png.len() == self.size
    }

    pub fn part(&mut self, m: &Value) -> ClipResult<()> {
        if m["id"].as_str() != self.origin.image_id.as_deref() {
            return Ok(()); // straggler from a cancelled transfer
        }
        if self.started.elapsed() > TIMEOUT
            || m["i"].as_u64() != Some((self.png.len() / PART) as u64)
        {
            return Err(INVALID);
        }
        let n = PART.min(self.size - self.png.len());
        let part = decode(&m["data"], n)?;
        if part.len() != n {
            return Err(INVALID);
        }
        if self.png.is_empty() {
            // Only reserve after validating actual payload. Reuse the decoded
            // first part, and avoid geometric growth beyond the wire limit.
            self.png = part;
            self.png.reserve_exact(self.size - n);
        } else {
            self.png.extend_from_slice(&part);
        }
        Ok(())
    }
}

pub struct Outgoing {
    next: Option<Value>,
    id: String,
    png: Option<Arc<Vec<u8>>>,
    offset: usize,
    pub started: Instant,
}

impl Outgoing {
    pub fn text(text: String, stamp: Stamp) -> Self {
        let mut msg = json!({"t":"clip", "ts":stamp.ts, "o":stamp.o});
        msg["text"] = Value::String(text);
        Self {
            next: Some(msg),
            id: String::new(),
            png: None,
            offset: 0,
            started: Instant::now(),
        }
    }

    pub fn image((png, w, h): (Arc<Vec<u8>>, u32, u32), stamp: Stamp) -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let header = json!({
            "t":"clip.image", "id":id, "w":w, "h":h, "bytes":png.len(),
            "parts":png.len().div_ceil(PART), "ts":stamp.ts, "o":stamp.o
        });
        Self {
            next: Some(header),
            id,
            png: Some(png),
            offset: 0,
            started: Instant::now(),
        }
    }

    pub fn is_image(&self) -> bool {
        self.png.is_some()
    }

    // Only skip the retry timer after a successful send with room in
    // the two-frame window. A failed try_send always keeps its backoff.
    pub fn ready_for_part(&self, tx: &flume::Sender<Value>) -> bool {
        self.next.is_none()
            && self.png.as_ref().is_some_and(|png| self.offset < png.len())
            && tx.len() < 2
            && !tx.is_full()
    }

    // At most one part per worker turn. Retain an unsent frame if the
    // transport is full, without ever blocking shutdown or a newer copy.
    pub fn pump(&mut self, tx: &flume::Sender<Value>) -> bool {
        if self.is_image() && tx.len() >= 2 {
            return false;
        }
        let msg = self.next.take().unwrap_or_else(|| {
            let png = self.png.as_ref().expect("pending image part");
            let end = (self.offset + PART).min(png.len());
            let mut part = json!({"t":"clip.image.part", "id":self.id, "i":self.offset / PART});
            part["data"] = Value::String(STANDARD.encode_to_string(&png[self.offset..end]));
            self.offset = end;
            part
        });
        match tx.try_send(msg) {
            Ok(()) => self.png.as_ref().is_none_or(|p| self.offset == p.len()),
            Err(e) => {
                self.next = Some(e.into_inner());
                false
            }
        }
    }
}

#[test]
fn image_window_reopens_on_drain_and_reassembles_without_growth() {
    let bytes = Arc::new(vec![9; PART * 2 + 1]);
    let mut outgoing = Outgoing::image(
        (bytes.clone(), 1, 1),
        Stamp {
            ts: 1,
            o: "local".into(),
        },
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
    assert!(!outgoing.pump(&tx));
    assert!(outgoing.pump(&tx));
    assert!(!outgoing.ready_for_part(&tx));
    for _ in 0..2 {
        incoming.part(&rx.try_recv().unwrap()).unwrap();
    }
    assert!(incoming.complete());
    assert_eq!(incoming.png.capacity(), capacity);
    assert_eq!(&incoming.png, bytes.as_ref());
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
