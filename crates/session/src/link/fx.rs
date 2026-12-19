//! Bridge the original desktop HTTPS protocols to the ordered Value stream.
//! No filesystem access. Only an explicit local file.accept authorizes a PUT
//! or a pull; a resumed prefix always stays on WSS.
mod flow;
mod http;
mod receive;
mod send;

use super::{binary::CHUNK, stats::Traffic, wire::kind};
use anyhow::{Context, Result, ensure};
use flume::Sender;
pub(super) use http::Request;
pub(super) use receive::Downloads;
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    net::{Ipv4Addr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::watch, time::timeout};

const MIB: u64 = 1024 * 1024;
const MAX_SIZE: u64 = 16 * 1024_u64.pow(4);
const OPEN: Duration = Duration::from_secs(4);
const IDLE: Duration = Duration::from_secs(30);
const MAX_ACTIVE: usize = 16;
// The business API is sequential: bound the total out-of-order range storage.
// Above this use streaming fx (or WSS), never spool an unbounded second copy.
const RANGE_BUDGET: u64 = 32 * MIB;

#[derive(Clone)]
pub(super) enum Endpoint {
    Host {
        ip: Ipv4Addr,
        token: String,
        fx2: bool,
    },
    Guest {
        local: Option<Ipv4Addr>,
        addr: SocketAddrV4,
        fp: [u8; 32],
        token: String,
        fx2: Option<u16>,
    },
}

impl Endpoint {
    fn host(&self) -> bool {
        matches!(self, Self::Host { .. })
    }
    pub(super) fn v2(&self) -> bool {
        match self {
            Self::Host { fx2, .. } => *fx2,
            Self::Guest { fx2, .. } => fx2.is_some(),
        }
    }
}

struct Range {
    path: String,
    len: u64,
    v2: bool,
}

fn streaming(id: &str, size: u64) -> Range {
    Range {
        path: format!("/twindesk/fx/{id}"),
        len: size,
        v2: false,
    }
}

fn plan(id: &str, size: u64, v2: bool) -> Vec<Range> {
    if !v2 {
        return vec![streaming(id, size)];
    }
    let step = if size <= 8 * MIB {
        size
    } else {
        size.div_ceil(4 * MIB) * MIB
    };
    (0..4)
        .map(|i| (i, i * step))
        .take_while(|&(i, off)| i == 0 || off < size)
        .map(|(i, off)| {
            let len = step.min(size - off);
            Range {
                len,
                v2,
                path: format!("/twindesk/fx2/{id}?i={i}&off={off}&len={len}&total={size}"),
            }
        })
        .collect()
}

fn valid_id(id: &str) -> bool {
    (1..=100).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

// A WSS hold can overtake in-flight HTTPS bytes. Suspend the same I/O
// future until the matching release. Only active time counts toward IDLE.
async fn gated<F: Future>(mut hold: Option<watch::Receiver<bool>>, op: F) -> Result<F::Output> {
    let mut op = std::pin::pin!(op);
    while let Some(gate) = hold.as_mut() {
        let paused = *gate.borrow_and_update();
        let delay = if paused {
            Duration::from_secs(24 * 3600)
        } else {
            IDLE
        };
        tokio::select! {
            biased;
            changed=gate.changed()=> if changed.is_err() { break; },
            result=&mut op, if !paused =>return Ok(result),
            _=tokio::time::sleep(delay)=>anyhow::bail!("文件传输超时"),
        }
    }
    Ok(timeout(IDLE, op).await?)
}

async fn enqueue(q: &Sender<Value>, msg: Value) -> Result<()> {
    timeout(IDLE, q.send_async(msg))
        .await?
        .context("文件队列已关闭")
}

#[derive(Default)]
struct Offers(HashMap<String, Offer>);

struct Offer {
    size: u64,
    accepted: bool,
    hold: Option<watch::Sender<bool>>,
}

impl Offers {
    fn offer(&mut self, id: &str, msg: &Value) {
        if self.0.len() < 10_000
            && valid_id(id)
            && let Some(n) = msg["size"].as_u64().filter(|n| *n <= MAX_SIZE)
        {
            self.0.entry(id.to_owned()).or_insert_with(|| Offer {
                size: n,
                accepted: false,
                hold: None,
            });
        }
    }

    fn accept(&mut self, id: &str, msg: &Value) {
        if msg.get("offset").is_some_and(|v| v != 0) {
            self.0.remove(id);
        } else if let Some(offer) = self.0.get_mut(id) {
            offer.accepted = true;
            if msg["hold"] == 1 && offer.hold.is_none() {
                offer.hold = Some(watch::channel(false).0);
            }
        }
    }

    fn size(&self, id: &str) -> Option<u64> {
        self.0.get(id).and_then(|o| o.accepted.then_some(o.size))
    }

    fn gate(&self, id: &str) -> Option<watch::Receiver<bool>> {
        Some(self.0.get(id)?.hold.as_ref()?.subscribe())
    }
}

#[derive(Default)]
struct State {
    uploads: Offers,
    downloads: Offers,
    pull: HashMap<String, (bool, Sender<Request>)>,
    cancel: HashMap<String, tokio::sync::oneshot::Sender<()>>,
    retired: VecDeque<String>,
}

impl State {
    fn retire(&mut self, id: &str) {
        if self.uploads.0.remove(id).is_some() {
            self.pull.remove(id);
            if self.retired.len() == 64 {
                self.retired.pop_front();
            }
            self.retired.push_back(id.to_owned());
        }
    }
}

pub(super) struct Bridge {
    pub traffic: Arc<Traffic>,
    endpoint: Option<Endpoint>,
    // Both halves run on the same task. Never hold this borrow across I/O.
    state: RefCell<State>,
    changed: tokio::sync::Notify,
    wire: Sender<Value>,
    inbox: Sender<Value>,
}

impl Bridge {
    pub fn new(endpoint: Option<Endpoint>, wire: Sender<Value>, inbox: Sender<Value>) -> Self {
        Self {
            traffic: Arc::default(),
            endpoint,
            wire,
            inbox,
            state: RefCell::default(),
            changed: tokio::sync::Notify::new(),
        }
    }

    fn track(&self, msg: &Value, outgoing: bool) {
        if self.endpoint.is_none() {
            return;
        }
        let Some(id) = msg["id"].as_str() else {
            return;
        };
        let mut s = self.state.borrow_mut();
        match (kind(msg), outgoing) {
            ("file.offer", true) => {
                s.retired.retain(|old| old != id);
                s.uploads.offer(id, msg);
            }
            ("file.offer", false) => s.downloads.offer(id, msg),
            ("file.accept", true) => s.downloads.accept(id, msg),
            ("file.accept", false) => s.uploads.accept(id, msg),
            ("file.hold", _) => {
                let offers = if outgoing { &s.uploads } else { &s.downloads };
                if let Some(on) = msg["on"].as_bool()
                    && let Some(gate) = offers.0.get(id).and_then(|f| f.hold.as_ref())
                {
                    gate.send_if_modified(|old| std::mem::replace(old, on) != on);
                }
            }
            ("file.refuse" | "file.done", true) | ("file.chunk" | "file.end", false) => {
                s.downloads.0.remove(id);
                if outgoing {
                    s.cancel.remove(id);
                }
            }
            ("file.refuse" | "file.done", false) => {
                s.retire(id);
                self.changed.notify_one();
            }
            ("file.cancel", _) => {
                s.retire(id);
                self.changed.notify_one();
                s.downloads.0.remove(id);
                s.cancel.remove(id);
            }
            _ => {}
        }
    }
}

/// Collect exactly the negotiated ranges. Reject duplicates and mismatched
/// offsets/lengths, including mismatched size on a single PUT.
async fn collect(
    rx: &flume::Receiver<Request>,
    ranges: &[Range],
    fallback: Option<&Range>,
) -> Result<Vec<http::Stream>> {
    let mut ordered: Vec<_> = ranges.iter().map(|_| None).collect();
    for _ in ranges {
        let request = rx.recv_async().await?;
        // A guest can lose one of its parallel connections and retry with
        // a single PUT before our open timeout. No body has been consumed
        // while collecting, so drop all partial streams on this exact retry.
        if request.put && fallback.is_some_and(|single| request.matches(single)) {
            return Ok(vec![request.stream]);
        }
        let Some(i) = ranges.iter().position(|r| request.matches(r)) else {
            request.reject().await;
            anyhow::bail!("文件分段无效")
        };
        ensure!(ordered[i].is_none(), "重复的文件分段");
        ordered[i] = Some(request.stream);
    }
    Ok(ordered.into_iter().flatten().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn aligned_fx2_ranges_and_resume_exclusion() {
        for (n, expected) in [
            (0, vec![0]),
            (8 * MIB, vec![8 * MIB]),
            (8 * MIB + 1, vec![3 * MIB, 3 * MIB, 2 * MIB + 1]),
            (30 * MIB, vec![8 * MIB, 8 * MIB, 8 * MIB, 6 * MIB]),
        ] {
            let r = plan("id", n, true);
            assert_eq!(r.iter().map(|r| r.len).collect::<Vec<_>>(), expected);
        }
        assert_eq!(
            plan("A", 30 * MIB, true)[3].path,
            "/twindesk/fx2/A?i=3&off=25165824&len=6291456&total=31457280"
        );
        let mut offers = Offers::default();
        offers.offer("id", &json!({"size":65537}));
        assert_eq!(offers.size("id"), None);
        offers.accept("id", &json!({"offset":65536}));
        assert_eq!(offers.size("id"), None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejected_pulls_replay_first_chunk_once_and_retire_on_cancel() {
        let (wire, rx) = flume::bounded(4);
        let (inbox, _) = flume::bounded(4);
        let peer = Endpoint::Host {
            ip: Ipv4Addr::LOCALHOST,
            token: "test".into(),
            fx2: true,
        };
        let bridge = Bridge::new(Some(peer), wire, inbox);
        let (out, bulk) = tokio::sync::mpsc::channel(4);
        let mut downloads = Downloads::default();
        let peer = async {
            out.send(json!({"t":"file.offer","id":"abc","size":6}))
                .await
                .unwrap();
            assert_eq!(rx.recv_async().await.unwrap()["t"], "file.offer");
            downloads
                .incoming(&bridge, json!({"t":"file.accept","id":"abc"}))
                .unwrap();
            let chunk = json!({"t":"file.chunk","id":"abc","seq":0,"data":"YWJj"});
            out.send(chunk.clone()).await.unwrap();
            for v2 in [true, false] {
                let mut pull = rx.recv_async().await.unwrap();
                assert_eq!(pull["t"], "file.pull");
                assert_eq!(pull["fx2"] == 1, v2);
                pull["failed"] = true.into();
                assert!(downloads.incoming(&bridge, pull).unwrap().is_none());
            }
            assert_eq!(rx.recv_async().await.unwrap(), chunk);
            downloads
                .incoming(&bridge, json!({"t":"file.cancel","id":"abc"}))
                .unwrap();
            out.send(json!({"t":"file.chunk","id":"abc","seq":1,"data":"ZGVm"}))
                .await
                .unwrap();
            out.send(json!({"t":"file.end","id":"abc"})).await.unwrap();
            out.send(json!({"t":"files.done","batch":"b"}))
                .await
                .unwrap();
            assert_eq!(rx.recv_async().await.unwrap()["t"], "files.done");
        };
        tokio::select! {
            result=bridge.send(bulk)=>panic!("sender exited: {result:?}"),
            result=timeout(Duration::from_secs(1),peer)=>result.unwrap(),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn congestion_selects_streaming_fx_and_local_cancel_interrupts_open() {
        use crate::link::stats::{Heartbeat, Sampler};
        let (wire, rx) = flume::bounded(4);
        let (inbox, _inbox) = flume::bounded(4);
        let peer = Endpoint::Host {
            ip: Ipv4Addr::LOCALHOST,
            token: "test".into(),
            fx2: true,
        };
        let bridge = Bridge::new(Some(peer), wire, inbox);
        let mut sampler = Sampler::new();
        sampler.input_peak = 32;
        let (events, _events) = flume::bounded(1);
        sampler.publish(
            &events,
            &bridge.traffic,
            &Heartbeat::default(),
            None,
            Some("fx2"),
        );
        assert_eq!(bridge.traffic.pressure(), 2);
        let (out, bulk) = tokio::sync::mpsc::channel(4);
        let peer = async {
            out.send(json!({"t":"file.offer","id":"abc","size":12*MIB}))
                .await
                .unwrap();
            assert_eq!(rx.recv_async().await.unwrap()["t"], "file.offer");
            bridge.track(&json!({"t":"file.accept","id":"abc","hold":1}), false);
            out.send(json!({"t":"file.chunk","id":"abc","seq":0,"data":"YWJj"}))
                .await
                .unwrap();
            let pull = rx.recv_async().await.unwrap();
            assert_eq!(pull["t"], "file.pull");
            assert!(pull.get("fx2").is_none());
            // A concurrent download should not time out waiting for this
            // unrelated upload's HTTPS connection.
            bridge.track(&json!({"t":"file.offer","id":"other","size":42}), false);
            out.send(json!({"t":"file.accept","id":"other"}))
                .await
                .unwrap();
            assert_eq!(rx.recv_async().await.unwrap()["t"], "file.accept");
            assert_eq!(bridge.state.borrow().downloads.size("other"), Some(42));
            // Never supply the requested GET. The normal open timeout is four seconds.
            out.send(json!({"t":"files.done","batch":"unrelated"}))
                .await
                .unwrap();
            out.send(json!({"t":"file.cancel","id":"abc"}))
                .await
                .unwrap();
            assert_eq!(rx.recv_async().await.unwrap()["t"], "files.done");
            assert_eq!(rx.recv_async().await.unwrap()["t"], "file.cancel");
            assert!(bridge.state.borrow().pull.is_empty());
        };
        tokio::select! {
            result=bridge.send(bulk)=>panic!("sender exited: {result:?}"),
            result=timeout(Duration::from_secs(1),peer)=>result.unwrap(),
        }
    }
}
