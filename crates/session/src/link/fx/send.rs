use super::super::{schedule::priority_clip, store::sha256};
use super::*;
use aws_lc_rs::digest::{Context as Hash, SHA256};
use base64_simd::STANDARD;
use flow::Flow;
use futures_util::future::{BoxFuture, Fuse, FusedFuture, FutureExt, try_join_all};
use serde_json::json;
use tokio::{io::AsyncWriteExt, task::JoinSet, time::Instant};

// A local cancellation can arrive while a connect, write or final HTTPS
// acknowledgement is pending. Count any in-flight WSS send in the same
// four-message look-ahead as queued frames.
struct Outgoing<'a> {
    bulk: tokio::sync::mpsc::Receiver<Value>,
    pending: VecDeque<Value>,
    forward: Fuse<BoxFuture<'a, Result<()>>>,
}

impl Outgoing<'_> {
    fn new(bulk: tokio::sync::mpsc::Receiver<Value>) -> Self {
        Self {
            bulk,
            pending: VecDeque::new(),
            forward: Fuse::terminated(),
        }
    }

    // Never cross another transfer, pause, offer, grant or cancellation.
    // Independent download replies have a shorter deadline than HTTPS.
    fn bypass(&mut self, id: &str, clips: &mut u8) -> Option<Value> {
        let i = self
            .pending
            .iter()
            .position(|m| kind(m) != "file.chunk" || m["id"] != id)?;
        let m = &self.pending[i];
        let other = m["id"].as_str().is_some_and(|peer| peer != id);
        let t = kind(m);
        if other && matches!(t, "file.accept" | "file.refuse" | "file.done") {
            return self.pending.remove(i);
        }
        if *clips > 0 && (priority_clip(t) || (other && t == "fclip.paste")) {
            *clips -= 1;
            return self.pending.remove(i);
        }
        None
    }

    async fn next(&mut self) -> Result<Value> {
        // A cancelled HTTPS operation drops its streams immediately. Its
        // unrelated WSS reply still goes out ahead of the next queued item.
        if !self.forward.is_terminated() {
            (&mut self.forward).await?;
        }
        match self.pending.pop_front() {
            Some(msg) => Ok(msg),
            None => self.bulk.recv().await.context("文件发送通道已关闭"),
        }
    }
}

struct Upload {
    streams: Vec<http::Stream>,
    parallel: Option<Box<Parallel>>,
    v2: bool,
    remaining: u64,
    seq: u64,
}

// One span per lane, including the writer. The producer can hold one
// additional business chunk. A windowed upload uses <= 4 MiB + 64 KiB,
// and a contiguous upload still uses at most the original file size.
struct Parallel {
    lanes: Vec<Sender<Vec<u8>>>,
    writers: JoinSet<Result<()>>,
    spare: Arc<Chunks>,
    buf: Vec<u8>,
    size: u64,
    submitted: u64,
    step: u64,
    hash: Hash,
    hashes: Vec<Hash>,
}

impl Parallel {
    fn new(
        streams: Vec<http::Stream>,
        ranges: &[Range],
        flow: &Arc<Flow>,
        hold: Option<watch::Receiver<bool>>,
        host: bool,
    ) -> Self {
        let mut writers = JoinSet::new();
        let mut lanes = Vec::with_capacity(streams.len());
        let size = ranges.iter().map(|r| r.len).sum();
        let step = span(size);
        let capacity = step as usize / CHUNK - 1;
        let spare = Arc::new(Chunks::default());
        let progress = Arc::new(Progress::new());
        for (mut stream, range) in streams.into_iter().zip(ranges) {
            let mut remaining = range.len;
            let (tx, rx) = flume::bounded::<Vec<u8>>(capacity);
            lanes.push(tx);
            let flow = flow.clone();
            let progress = progress.clone();
            let spare = spare.clone();
            let hold = hold.clone();
            writers.spawn(async move {
                while remaining != 0 {
                    let buf = rx.recv_async().await?;
                    ensure!(buf.len() as u64 <= remaining, "文件分块超出分段");
                    remaining -= buf.len() as u64;
                    flow.write(&mut stream, &buf, true, hold.as_ref(), Some(&progress))
                        .await?;
                    spare.recycle(buf);
                }
                finish_stream(&mut stream, host, hold, Some(&progress)).await
            });
        }
        Self {
            hashes: lanes.iter().map(|_| Hash::new(&SHA256)).collect(),
            lanes,
            writers,
            spare,
            buf: Vec::new(),
            size,
            submitted: 0,
            step,
            hash: Hash::new(&SHA256),
        }
    }

    async fn push(&mut self, encoded: &mut [u8], n: usize) -> Result<()> {
        // A span is an integral number of business chunks. Submit the first
        // 64 KiB immediately, keeping the original range layout on the wire.
        let len = (self.size - self.submitted).min(CHUNK as u64) as usize;
        let start = self.buf.len();
        let room = len - start;
        if start == 0 {
            self.buf = self.spare.take(len);
            self.buf.clear();
        }
        if n <= room {
            STANDARD.decode_append(encoded, &mut self.buf)?;
            return self.finish_chunk(start, len).await;
        }

        // An unaligned producer can cross a business chunk or lane boundary.
        let (head, tail) = STANDARD.decode_inplace(encoded)?.split_at(room);
        self.buf.extend_from_slice(head);
        self.finish_chunk(start, len).await?;
        let next = (self.size - self.submitted).min(CHUNK as u64) as usize;
        ensure!(tail.len() <= next, "文件分块超出分段");
        self.buf = self.spare.take(next);
        self.buf.clear();
        self.buf.extend_from_slice(tail);
        self.finish_chunk(0, next).await
    }

    async fn finish_chunk(&mut self, start: usize, len: usize) -> Result<()> {
        self.hash.update(&self.buf[start..]);
        let lane = (self.submitted / self.step % self.lanes.len() as u64) as usize;
        self.hashes[lane].update(&self.buf[start..]);
        if self.buf.len() == len {
            let buf = std::mem::take(&mut self.buf);
            // The worker times out on stalled writes. Backpressure here must
            // not add a deadline for a whole span on a slow connection.
            self.lanes[lane]
                .send_async(buf)
                .await
                .map_err(|_| anyhow::anyhow!("文件分段连接已关闭"))?;
            self.submitted += len as u64;
        }
        Ok(())
    }
}

async fn finish_stream(
    stream: &mut http::Stream,
    host: bool,
    hold: Option<watch::Receiver<bool>>,
    progress: Option<&Progress>,
) -> Result<()> {
    // A held peer can still have bytes queued when the local TLS stream
    // has already accepted the entire range. Suspend the final ACK as well.
    gated_io(hold.clone(), progress, stream.flush()).await??;
    if !host {
        gated_io(hold, progress, http::response(stream, None)).await??;
    }
    Ok(())
}

impl Bridge {
    async fn open(
        &self,
        peer: &Endpoint,
        id: &str,
        ranges: &[Range],
        size: u64,
    ) -> Result<Vec<http::Stream>> {
        if !peer.host() {
            return try_join_all(ranges.iter().map(|r| http::connect(peer, r, true))).await;
        }
        let v2 = ranges[0].v2;
        let mut msg = json!({"t":"file.pull","id":id});
        if v2 {
            msg["fx2"] = 1.into();
            msg["size"] = size.into();
        }
        let (tx, rx) = flume::bounded(4);
        self.state.borrow_mut().pull.insert(id.to_owned(), (v2, tx));
        enqueue(&self.wire, msg).await?;
        let mut streams = collect(&rx, ranges, None).await?;
        for (s, r) in streams.iter_mut().zip(ranges) {
            http::ok(s, r.len).await?;
        }
        Ok(streams)
    }

    async fn start(
        &self,
        id: &str,
        size: u64,
        multi: bool,
        flow: &Arc<Flow>,
        retry: &mut [Instant; 2],
    ) -> Option<Upload> {
        let peer = self.endpoint.as_ref()?;
        // Prefer one HTTPS stream under pressure. If it cannot be opened,
        // keep the negotiated parallel fallback ahead of shared WSS.
        let order = if size > 8 * MIB && self.traffic.pressure() != 0 {
            [false, true]
        } else {
            [true, false]
        };
        for v2 in order {
            if retry[v2 as usize] > Instant::now() {
                continue;
            }
            if v2
                && (!peer.v2()
                    || (size > WINDOW_THRESHOLD && !self.state.borrow().uploads.window(id))
                    || (size > 8 * MIB && !multi))
            {
                continue;
            }
            let ranges = plan(id, size, v2);
            let result = timeout(OPEN, self.open(peer, id, &ranges, size)).await;
            self.state.borrow_mut().pull.remove(id);
            if let Ok(Ok(mut streams)) = result {
                let parallel = (ranges.len() > 1).then(|| {
                    Box::new(Parallel::new(
                        std::mem::take(&mut streams),
                        &ranges,
                        flow,
                        self.state.borrow().uploads.gate(id),
                        peer.host(),
                    ))
                });
                return Some(Upload {
                    streams,
                    parallel,
                    v2,
                    remaining: size,
                    seq: 0,
                });
            }
            if self.state.borrow().uploads.size(id).is_none() {
                break;
            }
            retry[v2 as usize] = Instant::now() + Duration::from_secs(60);
        }
        None
    }

    async fn while_active<'a, F: Future>(
        &'a self,
        id: &str,
        outgoing: &mut Outgoing<'a>,
        allow_clip: bool,
        work: F,
    ) -> Result<Option<F::Output>> {
        let mut work = std::pin::pin!(work);
        let mut result = None;
        // Keep file.end ordered and cap clipboard overtakes per wait.
        let mut clips = if allow_clip { 3 } else { 0 };
        while self.state.borrow().uploads.size(id).is_some() {
            if outgoing.forward.is_terminated() {
                if result.is_some() {
                    return Ok(result);
                }
                if let Some(mut msg) = outgoing.bypass(id, &mut clips) {
                    self.negotiate_window(&mut msg);
                    self.track(&msg, true);
                    // Keep the same send across wakeups. A one-shot try_send
                    // strands the reply behind a stalled upload if WSS fills.
                    match self.wire.try_send(msg) {
                        Ok(()) => continue,
                        Err(err) => {
                            outgoing.forward = enqueue(&self.wire, err.into_inner()).boxed().fuse()
                        }
                    }
                }
            }
            let forwarding = !outgoing.forward.is_terminated();
            tokio::select! {
                biased;
                _=self.changed.notified()=>{},
                done=&mut work, if result.is_none()=>result=Some(done),
                sent=&mut outgoing.forward, if forwarding=>sent?,
                Some(msg) = outgoing.bulk.recv(), if outgoing.pending.len() + usize::from(forwarding) < 4 => {
                    if kind(&msg) == "file.cancel" && msg["id"] == id {
                        self.state.borrow_mut().retire(id);
                    }
                    outgoing.pending.push_back(msg);
                }
            }
        }
        Ok(None)
    }

    /// File I/O is polled separately from input, heartbeats and the WSS reader.
    /// Before the first byte we can replay the original frame on WSS. After
    /// that point a failure cancels only this file, never duplicates a prefix.
    pub async fn send(&self, bulk: tokio::sync::mpsc::Receiver<Value>) -> Result<()> {
        let mut outgoing = Outgoing::new(bulk);
        let flow = Arc::new(Flow::new(self.traffic.clone()));
        let mut sending = HashMap::<String, Upload>::new();
        let mut retry = [Instant::now(); 2];
        loop {
            sending.retain(|id, _| self.state.borrow().uploads.size(id).is_some());
            let mut msg = tokio::select! {
                _=self.changed.notified()=>continue,
                msg=outgoing.next()=>msg?,
            };
            self.negotiate_window(&mut msg);
            let t = kind(&msg);
            let id = msg["id"].as_str().unwrap_or("").to_owned();
            self.track(&msg, true);
            if t == "file.cancel" || t == "file.offer" {
                sending.remove(&id);
            }
            if matches!(t, "file.chunk" | "file.end" | "file.hold")
                && self.state.borrow().retired.contains(&id)
            {
                continue;
            }
            if t == "file.chunk" {
                if msg["seq"] == 0
                    && msg.as_object().is_some_and(|m| m.len() == 4)
                    && sending.len() < MAX_ACTIVE
                    && !sending.contains_key(&id)
                {
                    let size = self.state.borrow().uploads.size(&id);
                    let multi = sending.values().all(|s| s.parallel.is_none());
                    if let Some(size) = size.filter(|n| *n > 0) {
                        match self
                            .while_active(
                                &id,
                                &mut outgoing,
                                true,
                                self.start(&id, size, multi, &flow, &mut retry),
                            )
                            .await?
                        {
                            Some(Some(upload)) => {
                                sending.insert(id.clone(), upload);
                            }
                            Some(None) => {} // Try the original frame on WSS.
                            None => continue,
                        }
                    }
                }
                if let Some(upload) = sending.get_mut(&id) {
                    if let Some(Err(_)) = self
                        .while_active(&id, &mut outgoing, true, upload.chunk(&mut msg, &flow))
                        .await?
                    {
                        sending.remove(&id);
                        self.fail(&id).await?;
                    }
                    continue;
                }
            }
            if t == "file.end" {
                if let Some(upload) = sending.remove(&id) {
                    let host = self.endpoint.as_ref().is_some_and(Endpoint::host);
                    match self
                        .while_active(&id, &mut outgoing, false, upload.finish(&mut msg, host))
                        .await?
                    {
                        Some(Ok(())) => {}
                        Some(Err(_)) => {
                            self.fail(&id).await?;
                            continue;
                        }
                        None => continue,
                    }
                }
                self.state.borrow_mut().uploads.0.remove(&id);
            }
            enqueue(&self.wire, msg).await?;
        }
    }

    async fn fail(&self, id: &str) -> Result<()> {
        self.state.borrow_mut().retire(id);
        let cancel = json!({"t":"file.cancel","id":id});
        enqueue(&self.wire, cancel.clone()).await?;
        enqueue(&self.inbox, cancel).await
    }
}

impl Upload {
    async fn chunk(&mut self, msg: &mut Value, flow: &Flow) -> Result<()> {
        ensure!(msg["seq"] == self.seq, "文件分块顺序无效");
        // The HTTPS stream is established. This message will never be
        // replayed on WSS, so the upload owns the original string storage.
        let Value::String(raw) = msg["data"].take() else {
            anyhow::bail!("缺少文件数据");
        };
        ensure!(raw.len() <= CHUNK.div_ceil(3) * 4, "文件分块过大");
        let mut encoded = raw.into_bytes();
        let n = STANDARD.decoded_length(&encoded)?;
        ensure!(
            (1..=CHUNK).contains(&n) && n as u64 <= self.remaining,
            "文件分块大小无效"
        );
        if let Some(parallel) = &mut self.parallel {
            parallel.push(&mut encoded, n).await?;
        } else {
            let bytes = STANDARD.decode_inplace(&mut encoded)?;
            flow.write(&mut self.streams[0], bytes, self.v2, None, None)
                .await?;
        }
        self.remaining -= n as u64;
        self.seq += 1;
        Ok(())
    }

    async fn finish(mut self, msg: &mut Value, host: bool) -> Result<()> {
        ensure!(self.remaining == 0, "文件数据不完整");
        let hashes = if let Some(mut p) = self.parallel {
            ensure!(
                p.submitted == p.size && msg["sha256"] == hex::encode(p.hash.finish()),
                "文件校验失败"
            );
            // Also bind the reconstructed order across the four streams.
            if p.size > WINDOW_THRESHOLD {
                msg["fx2Whole"] = msg["sha256"].take();
            }
            drop(p.lanes);
            while let Some(done) = p.writers.join_next().await {
                done??;
            }
            p.hashes
                .into_iter()
                .map(|h| hex::encode(h.finish()))
                .collect()
        } else {
            finish_stream(&mut self.streams[0], host, None, None).await?;
            if !self.v2 {
                return Ok(());
            }
            vec![msg["sha256"].as_str().context("缺少文件校验值")?.to_owned()]
        };
        msg["sha256"] = hex::encode(sha256(hashes.join(",").as_bytes())).into();
        msg["fx2"] = hashes.into();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn cancellation_drops_https_work_before_full_wire_drains() {
        let (wire, rx) = flume::bounded(1);
        wire.try_send(json!({"t":"busy"})).unwrap();
        let bridge = Bridge::new(None, wire, flume::bounded(1).0);
        {
            let mut state = bridge.state.borrow_mut();
            state.uploads.offer("a", &json!({"size":42}));
            state.uploads.accept("a", &json!({}));
        }
        let (out, bulk) = tokio::sync::mpsc::channel(4);
        let mut q = Outgoing::new(bulk);
        out.try_send(json!({"t":"clip.text"})).unwrap();
        out.try_send(json!({"t":"file.cancel","id":"a"})).unwrap();
        let blocked = std::future::pending::<()>();
        let mut work = std::pin::pin!(bridge.while_active("a", &mut q, true, blocked));
        assert!(matches!(
            futures_util::poll!(&mut work),
            std::task::Poll::Ready(Ok(None))
        ));
        assert_eq!(rx.try_recv().unwrap()["t"], "busy");
    }

    #[test]
    fn bypass_respects_controls_other_transfers_and_clip_budget() {
        let mut q = Outgoing::new(tokio::sync::mpsc::channel(1).1);
        for (t, id) in [
            ("file.hold", "a"),
            ("file.cancel", "a"),
            ("file.end", "a"),
            ("file.accept", "a"),
            ("file.chunk", "b"),
            ("fclip.offer", "b"),
            ("fclip.gone", "b"),
        ] {
            q.pending = [
                json!({"t":"file.chunk","id":"a"}),
                json!({"t":t,"id":id}),
                json!({"t":"clip.text"}),
                json!({"t":"file.accept","id":"b"}),
            ]
            .into();
            assert!(q.bypass("a", &mut 3).is_none(), "{t}");
        }
        q.pending = [
            json!({"t":"file.chunk","id":"a"}),
            json!({"t":"clip.text"}),
            json!({"t":"fclip.paste","id":"b"}),
        ]
        .into();
        let mut clips = 1;
        assert_eq!(kind(&q.bypass("a", &mut clips).unwrap()), "clip.text");
        assert!(q.bypass("a", &mut clips).is_none());
        assert_eq!(q.pending.len(), 2);
    }
}
