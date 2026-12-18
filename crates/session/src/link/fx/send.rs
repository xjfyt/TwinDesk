use super::super::store::sha256;
use super::*;
use aws_lc_rs::digest::{Context as Hash, SHA256};
use base64_simd::STANDARD;
use flow::Flow;
use futures_util::future::try_join_all;
use serde_json::json;
use tokio::{io::AsyncWriteExt, task::JoinSet, time::Instant};

// A local cancellation can arrive while a connect, write or final HTTPS
// acknowledgement is pending. Keep a small look-ahead. Only independent
// download replies may bypass the blocked upload's data chunks.
struct Outgoing {
    bulk: tokio::sync::mpsc::Receiver<Value>,
    pending: VecDeque<Value>,
}

impl Outgoing {
    async fn next(&mut self) -> Option<Value> {
        match self.pending.pop_front() {
            Some(msg) => Some(msg),
            None => self.bulk.recv().await,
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

// A sequential producer can fill the next aligned range while the previous
// PUT/GET response is draining. One such upload per session, <= RANGE_BUDGET
// total outstanding bytes. Dropping the set aborts every range writer.
struct Parallel {
    flow: Arc<Flow>,
    hold: Option<watch::Receiver<bool>>,
    ranges: Vec<Range>,
    writers: JoinSet<Result<()>>,
    buf: Vec<u8>,
    hash: Hash,
    range_hash: Hash,
    hashes: Vec<String>,
    host: bool,
}

impl Parallel {
    fn range_len(&self) -> Result<usize> {
        Ok(self
            .ranges
            .get(self.hashes.len())
            .context("多余的文件分段")?
            .len as usize)
    }

    fn push(
        &mut self,
        streams: &mut Vec<http::Stream>,
        encoded: &mut [u8],
        n: usize,
    ) -> Result<()> {
        let len = self.range_len()?;
        let start = self.buf.len();
        let room = len - start;
        self.buf.reserve_exact(room);
        if n <= room {
            STANDARD.decode_append(encoded, &mut self.buf)?;
            return self.finish_chunk(streams, start, len);
        }

        // A short earlier chunk can leave a range boundary inside this one.
        // All ranges except the last are larger than CHUNK.
        let (head, tail) = STANDARD.decode_inplace(encoded)?.split_at(room);
        self.buf.extend_from_slice(head);
        self.finish_chunk(streams, start, len)?;
        let next = self.range_len()?;
        ensure!(tail.len() <= next, "文件分块超出分段");
        self.buf.reserve_exact(next);
        self.buf.extend_from_slice(tail);
        self.finish_chunk(streams, 0, next)
    }

    fn finish_chunk(
        &mut self,
        streams: &mut Vec<http::Stream>,
        start: usize,
        len: usize,
    ) -> Result<()> {
        self.hash.update(&self.buf[start..]);
        self.range_hash.update(&self.buf[start..]);
        if self.buf.len() == len {
            let mut stream = streams.pop().context("缺少文件分段连接")?;
            let buf = std::mem::take(&mut self.buf);
            let digest = std::mem::replace(&mut self.range_hash, Hash::new(&SHA256)).finish();
            self.hashes.push(hex::encode(digest));
            let host = self.host;
            let flow = self.flow.clone();
            let hold = self.hold.clone();
            self.writers.spawn(async move {
                for part in buf.chunks(CHUNK) {
                    flow.write(&mut stream, part, true, hold.as_ref()).await?;
                }
                finish_stream(&mut stream, host, hold).await
            });
        }
        Ok(())
    }
}

async fn finish_stream(
    stream: &mut http::Stream,
    host: bool,
    hold: Option<watch::Receiver<bool>>,
) -> Result<()> {
    // A held peer can still have bytes queued when the local TLS stream
    // has already accepted the entire range. Suspend the final ACK as well.
    gated(hold.clone(), stream.flush()).await??;
    if !host {
        gated(hold, http::response(stream, None)).await??;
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
            if v2 && (!peer.v2() || size > RANGE_BUDGET || (size > 8 * MIB && !multi)) {
                continue;
            }
            let ranges = plan(id, size, v2);
            let result = timeout(OPEN, self.open(peer, id, &ranges, size)).await;
            self.state.borrow_mut().pull.remove(id);
            if let Ok(Ok(mut streams)) = result {
                streams.reverse();
                let parallel = (ranges.len() > 1).then(|| {
                    Box::new(Parallel {
                        flow: flow.clone(),
                        hold: self.state.borrow().uploads.gate(id),
                        ranges,
                        writers: JoinSet::new(),
                        buf: Vec::new(),
                        hash: Hash::new(&SHA256),
                        range_hash: Hash::new(&SHA256),
                        hashes: Vec::new(),
                        host: peer.host(),
                    })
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

    async fn while_active<F: Future>(
        &self,
        id: &str,
        outgoing: &mut Outgoing,
        work: F,
    ) -> Option<F::Output> {
        let mut work = std::pin::pin!(work);
        while self.state.borrow().uploads.size(id).is_some() {
            tokio::select! {
                biased;
                _=self.changed.notified()=>{},
                result=&mut work=>return Some(result),
                Some(msg) = outgoing.bulk.recv(), if outgoing.pending.len() < 4 => {
                    // The peer may be waiting for an answer to an opposite-
                    // direction offer. Its 15 s deadline is shorter than the
                    // HTTPS write timeout. Never cross other control messages.
                    if matches!(kind(&msg), "file.accept" | "file.refuse" | "file.done")
                        && msg["id"].as_str().is_some_and(|other| other != id)
                        && outgoing.pending.iter().all(|m| kind(m) == "file.chunk" && m["id"] == id)
                        && self.wire.try_send(msg.clone()).is_ok()
                    {
                        self.track(&msg, true);
                        continue;
                    }
                    if kind(&msg) == "file.cancel" && msg["id"] == id {
                        self.state.borrow_mut().retire(id);
                    }
                    outgoing.pending.push_back(msg);
                }
            }
        }
        None
    }

    /// File I/O is polled separately from input, heartbeats and the WSS reader.
    /// Before the first byte we can replay the original frame on WSS. After
    /// that point a failure cancels only this file, never duplicates a prefix.
    pub async fn send(&self, bulk: tokio::sync::mpsc::Receiver<Value>) -> Result<()> {
        let mut outgoing = Outgoing {
            bulk,
            pending: VecDeque::new(),
        };
        let flow = Arc::new(Flow::new(self.traffic.clone()));
        let mut sending = HashMap::<String, Upload>::new();
        let mut retry = [Instant::now(); 2];
        loop {
            sending.retain(|id, _| self.state.borrow().uploads.size(id).is_some());
            let mut msg = tokio::select! {
                _=self.changed.notified()=>continue,
                msg=outgoing.next()=>msg.context("文件发送通道已关闭")?,
            };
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
                                self.start(&id, size, multi, &flow, &mut retry),
                            )
                            .await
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
                        .while_active(&id, &mut outgoing, upload.chunk(&mut msg, &flow))
                        .await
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
                        .while_active(&id, &mut outgoing, upload.finish(&mut msg, host))
                        .await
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
            parallel.push(&mut self.streams, &mut encoded, n)?;
        } else {
            let bytes = STANDARD.decode_inplace(&mut encoded)?;
            flow.write(&mut self.streams[0], bytes, self.v2, None)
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
                self.streams.is_empty() && msg["sha256"] == hex::encode(p.hash.finish()),
                "文件校验失败"
            );
            while let Some(done) = p.writers.join_next().await {
                done??;
            }
            p.hashes
        } else {
            finish_stream(&mut self.streams[0], host, None).await?;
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
