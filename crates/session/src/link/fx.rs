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
use tokio::{
    sync::watch,
    time::{Instant, sleep_until, timeout},
};

const MIB: u64 = 1024 * 1024;
const MAX_SIZE: u64 = 16 * 1024_u64.pow(4);
const OPEN: Duration = Duration::from_secs(4);
const IDLE: Duration = Duration::from_secs(30);
const MAX_ACTIVE: usize = 16;
// A session has at most one parallel upload and 32 MiB of download
// reordering buffers. The original contiguous fx2 plan fits up to 32 MiB.
// Larger files require an explicit per-file agreement on both ends.
const RANGE_BUDGET: u64 = 32 * MIB;
const WINDOW_THRESHOLD: u64 = 32 * MIB;
const LANES: u64 = 4;
const WINDOW: &str = "fx2Window";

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

// Original fx2 sends one contiguous span per stream. fx2Window:1 cycles
// across the same four streams every MiB. Each request identifies the first
// offset and the total bytes on that stream, including all later rounds.
fn span(size: u64) -> u64 {
    if size > WINDOW_THRESHOLD {
        MIB
    } else if size > 8 * MIB {
        size.div_ceil(LANES * MIB) * MIB
    } else {
        size
    }
}

fn plan(id: &str, size: u64, v2: bool) -> Vec<Range> {
    if !v2 {
        return vec![streaming(id, size)];
    }
    let step = span(size);
    let window = if size > WINDOW_THRESHOLD {
        "&window=1"
    } else {
        ""
    };
    let round = (LANES * step).max(1);
    (0..LANES)
        .map(|i| (i, i * step))
        .take_while(|&(i, off)| i == 0 || off < size)
        .map(|(i, off)| {
            let len = size / round * step + (size % round).saturating_sub(off).min(step);
            Range {
                len,
                v2,
                path: format!("/twindesk/fx2/{id}?i={i}&off={off}&len={len}&total={size}{window}"),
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

// Reuse raw chunks only within one file. Taking from the cache before
// allocating keeps the total bounded by the same queue high-water mark.
// Limit retained spare chunks after a transient stall to one per lane.
#[derive(Default)]
struct Chunks(std::sync::Mutex<Vec<Vec<u8>>>);

impl Chunks {
    fn take(&self, n: usize) -> Vec<u8> {
        let spare = self.0.lock().unwrap().pop();
        spare.unwrap_or_else(|| Vec::with_capacity(n))
    }

    fn recycle(&self, buf: Vec<u8>) {
        if buf.len() == CHUNK {
            let mut spare = self.0.lock().unwrap();
            if spare.len() < LANES as usize {
                spare.push(buf);
            }
        }
    }
}

// A later lane may have to wait for a slower preceding lane before it
// receives data, or before the peer can acknowledge its PUT. Extend idle
// deadlines only from successful body I/O on this file, not from heartbeats,
// queued buffers, other transfers or the passage of time.
struct Progress(std::sync::Mutex<Instant>);

impl Progress {
    fn new() -> Self {
        Self(std::sync::Mutex::new(Instant::now()))
    }

    fn advance(&self) {
        *self.0.lock().unwrap() = Instant::now();
    }
}

async fn idle(mut deadline: Instant, progress: Option<&Progress>) {
    loop {
        sleep_until(deadline).await;
        let Some(progress) = progress else { return };
        let next = *progress.0.lock().unwrap() + IDLE;
        if next <= deadline {
            return;
        }
        deadline = next;
    }
}

async fn gated<F: Future>(hold: Option<watch::Receiver<bool>>, op: F) -> Result<F::Output> {
    gated_io(hold, None, op).await
}

// A WSS hold can overtake in-flight HTTPS bytes. Suspend the same I/O
// future until the matching release. Only active time counts toward IDLE.
async fn gated_io<F: Future>(
    mut hold: Option<watch::Receiver<bool>>,
    progress: Option<&Progress>,
    op: F,
) -> Result<F::Output> {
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
            _=idle(Instant::now() + delay, progress.filter(|_| !paused))=>anyhow::bail!("文件传输超时"),
        }
    }
    tokio::select! {
        biased;
        result=&mut op=>Ok(result),
        _=idle(Instant::now() + IDLE, progress)=>anyhow::bail!("文件传输超时"),
    }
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
    window: bool,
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
                window: msg[WINDOW] == 1,
                hold: None,
            });
        }
    }

    fn accept(&mut self, id: &str, msg: &Value) {
        if msg.get("offset").is_some_and(|v| v != 0) {
            self.0.remove(id);
        } else if let Some(offer) = self.0.get_mut(id) {
            offer.accepted = true;
            offer.window &= msg[WINDOW] == 1;
            if msg["hold"] == 1 && offer.hold.is_none() {
                offer.hold = Some(watch::channel(false).0);
            }
        }
    }

    fn size(&self, id: &str) -> Option<u64> {
        self.0.get(id).and_then(|o| o.accepted.then_some(o.size))
    }

    fn window(&self, id: &str) -> bool {
        self.0
            .get(id)
            .is_some_and(|o| o.size > WINDOW_THRESHOLD && o.window)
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

    // The session owns this extension. Never infer agreement from fx2
    // alone or echo an application-supplied flag on a resumed transfer.
    fn negotiate_window(&self, msg: &mut Value) {
        let Some(id) = msg["id"].as_str() else { return };
        let advertise = match kind(msg) {
            "file.offer" => msg["size"]
                .as_u64()
                .is_some_and(|n| n > WINDOW_THRESHOLD && n <= MAX_SIZE),
            "file.accept" => {
                self.state.borrow().downloads.window(id) && msg.get("offset").is_none_or(|v| v == 0)
            }
            _ => return,
        };
        if advertise && self.endpoint.as_ref().is_some_and(Endpoint::v2) {
            msg[WINDOW] = 1.into();
        } else if let Some(fields) = msg.as_object_mut() {
            fields.remove(WINDOW);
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
    fn chunk_cache_reuses_only_full_buffers_and_limits_spares() {
        let cache = Chunks::default();
        let bytes = vec![7; CHUNK];
        let allocation = bytes.as_ptr();
        cache.recycle(bytes);
        cache.recycle(vec![1; 8]);
        let reused = cache.take(CHUNK);
        assert_eq!(reused.as_ptr(), allocation);
        assert!(cache.0.lock().unwrap().is_empty());
        for _ in 0..10 {
            cache.recycle(vec![3; CHUNK]);
        }
        assert_eq!(cache.0.lock().unwrap().len(), LANES as usize);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn slow_sibling_extends_only_its_own_files_idle_deadline() {
        let expired = Instant::now() - Duration::from_secs(1);
        let inactive = Progress(std::sync::Mutex::new(expired - IDLE));
        let active = Progress(std::sync::Mutex::new(expired - IDLE));
        active.advance();
        let mut stalled = std::pin::pin!(idle(expired, Some(&active)));
        assert!(futures_util::poll!(&mut stalled).is_pending());
        // A distinct transfer and a non-parallel stream still time out.
        timeout(Duration::from_secs(1), idle(expired, Some(&inactive)))
            .await
            .unwrap();
        timeout(Duration::from_secs(1), idle(expired, None))
            .await
            .unwrap();
        assert!(futures_util::poll!(&mut stalled).is_pending());
    }

    #[test]
    fn aligned_fx2_ranges_and_resume_exclusion() {
        for (n, expected) in [
            (0, vec![0]),
            (8 * MIB, vec![8 * MIB]),
            (8 * MIB + 1, vec![3 * MIB, 3 * MIB, 2 * MIB + 1]),
            (30 * MIB, vec![8 * MIB, 8 * MIB, 8 * MIB, 6 * MIB]),
            (32 * MIB, vec![8 * MIB; 4]),
            (32 * MIB + 1, vec![8 * MIB + 1, 8 * MIB, 8 * MIB, 8 * MIB]),
            (35 * MIB + 7, vec![9 * MIB, 9 * MIB, 9 * MIB, 8 * MIB + 7]),
            (MAX_SIZE, vec![MAX_SIZE / 4; 4]),
        ] {
            let r = plan("id", n, true);
            assert_eq!(r.iter().map(|r| r.len).collect::<Vec<_>>(), expected);
            assert!(
                r.iter()
                    .all(|r| r.path.ends_with("&window=1") == (n > 32 * MIB))
            );
        }
        assert_eq!(
            plan("A", 30 * MIB, true)[3].path,
            "/twindesk/fx2/A?i=3&off=25165824&len=6291456&total=31457280"
        );
        assert_eq!(
            plan("A", 35 * MIB + 7, true)[3].path,
            "/twindesk/fx2/A?i=3&off=3145728&len=8388615&total=36700167&window=1"
        );
        let mut offers = Offers::default();
        offers.offer("id", &json!({"size":65537}));
        assert_eq!(offers.size("id"), None);
        offers.accept("id", &json!({"offset":65536}));
        assert_eq!(offers.size("id"), None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn large_file_requires_both_window_flags_and_preserves_streaming_fallback() {
        let (wire, rx) = flume::bounded(4);
        let (inbox, _inbox) = flume::bounded(4);
        let bridge = Bridge::new(
            Some(Endpoint::Host {
                ip: Ipv4Addr::LOCALHOST,
                token: "test".into(),
                fx2: true,
            }),
            wire,
            inbox,
        );
        let (out, bulk) = tokio::sync::mpsc::channel(4);
        let mut downloads = Downloads::default();
        let peer = async {
            out.send(json!({"t":"file.offer","id":"old","size":MAX_SIZE}))
                .await
                .unwrap();
            let offer = rx.recv_async().await.unwrap();
            assert_eq!(offer["fx2Window"], 1);
            bridge.track(&json!({"t":"file.accept","id":"old"}), false);
            out.send(json!({"t":"file.chunk","id":"old","seq":0,"data":"YWJj"}))
                .await
                .unwrap();
            let pull = rx.recv_async().await.unwrap();
            assert_eq!(pull["t"], "file.pull");
            assert!(pull.get("fx2").is_none());
            out.send(json!({"t":"file.cancel","id":"old"}))
                .await
                .unwrap();
            assert_eq!(rx.recv_async().await.unwrap()["t"], "file.cancel");

            for (id, offset, flag) in [("legacy", 0, 0), ("resumed", 65536, 1)] {
                downloads
                    .incoming(
                        &bridge,
                        json!({"t":"file.offer","id":id,"size":MAX_SIZE,"fx2Window":flag}),
                    )
                    .unwrap();
                out.send(json!({"t":"file.accept","id":id,"offset":offset,"fx2Window":1}))
                    .await
                    .unwrap();
                let accept = rx.recv_async().await.unwrap();
                assert!(accept.get("fx2Window").is_none());
                assert!(!bridge.state.borrow().downloads.window(id));
            }
        };
        tokio::select! {
            result=bridge.send(bulk)=>panic!("sender exited: {result:?}"),
            result=timeout(Duration::from_secs(1),peer)=>result.unwrap(),
        }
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
    async fn full_wire_retries_download_reply_before_stalled_https_upload() {
        let (wire, rx) = flume::bounded(1);
        let (inbox, _inbox) = flume::bounded(1);
        let peer = Endpoint::Host {
            ip: Ipv4Addr::LOCALHOST,
            token: "test".into(),
            fx2: true,
        };
        let bridge = Bridge::new(Some(peer), wire, inbox);
        bridge.track(&json!({"t":"file.offer","id":"large","size":12*MIB}), true);
        bridge.track(&json!({"t":"file.accept","id":"large","hold":1}), false);
        bridge.track(&json!({"t":"file.offer","id":"tiny","size":3}), false);
        let (out, bulk) = tokio::sync::mpsc::channel(4);
        let mut sender = std::pin::pin!(bridge.send(bulk));
        let chunk = |seq: u32| json!({"t":"file.chunk","id":"large","seq":seq,"data":"YWJj"});
        out.try_send(chunk(0)).unwrap();
        assert!(futures_util::poll!(&mut sender).is_pending());
        // The open HTTPS pull occupies the last WSS slot. No GET arrives.
        assert!(rx.is_full());
        out.try_send(chunk(1)).unwrap();
        out.try_send(json!({"t":"file.accept","id":"tiny"}))
            .unwrap();
        assert!(futures_util::poll!(&mut sender).is_pending());
        assert_eq!(rx.try_recv().unwrap()["t"], "file.pull");
        assert!(futures_util::poll!(&mut sender).is_pending());
        assert_eq!(
            rx.try_recv()
                .expect("independent reply blocked by the upload")["id"],
            "tiny"
        );
        assert_eq!(bridge.state.borrow().downloads.size("tiny"), Some(3));
        assert!(rx.is_empty());

        // A clipboard frame fills WSS again. Retire the upload immediately
        // even with the paste request in flight, without losing that request.
        out.try_send(json!({"t":"clip.text"})).unwrap();
        out.try_send(json!({"t":"fclip.paste","id":"tiny"}))
            .unwrap();
        assert!(futures_util::poll!(&mut sender).is_pending());
        assert!(rx.is_full());
        out.try_send(json!({"t":"file.hold","id":"large","on":true}))
            .unwrap();
        out.try_send(json!({"t":"file.cancel","id":"large"}))
            .unwrap();
        assert!(futures_util::poll!(&mut sender).is_pending());
        assert!(bridge.state.borrow().pull.is_empty());
        for t in ["clip.text", "fclip.paste", "file.cancel"] {
            assert_eq!(rx.try_recv().unwrap()["t"], t);
            assert!(futures_util::poll!(&mut sender).is_pending());
        }
        assert!(rx.is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn congestion_selects_streaming_fx_and_local_cancel_interrupts_open() {
        use crate::link::stats::Sampler;
        let (wire, rx) = flume::bounded(4);
        let (inbox, _inbox) = flume::bounded(4);
        let peer = Endpoint::Host {
            ip: Ipv4Addr::LOCALHOST,
            token: "test".into(),
            fx2: true,
        };
        let bridge = Bridge::new(Some(peer), wire, inbox);
        let mut sampler = Sampler::new();
        // A backed-up priority queue must affect a new upload even before
        // the first one-second diagnostics sample.
        sampler.input_queue(&bridge.traffic, 31);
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
