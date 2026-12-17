use super::super::store::sha256;
use super::*;
use aws_lc_rs::digest::{Context as Hash, SHA256};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::future::try_join_all;
use serde_json::json;
use tokio::{io::AsyncWriteExt, task::JoinSet, time::Instant};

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
    traffic: Arc<Traffic>,
    ranges: Vec<Range>,
    writers: JoinSet<Result<()>>,
    buf: Vec<u8>,
    hash: Hash,
    hashes: Vec<String>,
    host: bool,
}

impl Parallel {
    fn push(&mut self, streams: &mut Vec<http::Stream>, mut bytes: &[u8]) -> Result<()> {
        self.hash.update(bytes);
        while !bytes.is_empty() {
            let len = self
                .ranges
                .get(self.hashes.len())
                .context("多余的文件分段")?
                .len as usize;
            let n = bytes.len().min(len - self.buf.len());
            self.buf.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            if self.buf.len() == len {
                let mut stream = streams.pop().context("缺少文件分段连接")?;
                let buf = std::mem::take(&mut self.buf);
                self.hashes.push(hex::encode(sha256(&buf)));
                let host = self.host;
                let traffic = self.traffic.clone();
                self.writers.spawn(async move {
                    for part in buf.chunks(CHUNK) {
                        timeout(IDLE, stream.write_all(part)).await??;
                        traffic.https(true, part.len(), true);
                    }
                    finish_stream(&mut stream, host).await
                });
            }
        }
        Ok(())
    }
}

async fn finish_stream(stream: &mut http::Stream, host: bool) -> Result<()> {
    timeout(IDLE, stream.flush()).await??;
    if !host {
        timeout(IDLE, http::response(stream, None)).await??;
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
        let mut streams = collect(&rx, ranges).await?;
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
        retry: &mut [Instant; 2],
    ) -> Option<Upload> {
        let peer = self.endpoint.as_ref()?;
        for v2 in [true, false] {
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
                        traffic: self.traffic.clone(),
                        ranges,
                        writers: JoinSet::new(),
                        buf: Vec::new(),
                        hash: Hash::new(&SHA256),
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

    async fn while_active<F: Future>(&self, id: &str, work: F) -> Option<F::Output> {
        let mut work = std::pin::pin!(work);
        while self.state.borrow().uploads.size(id).is_some() {
            tokio::select! {
                _=self.changed.notified()=>{},
                result=&mut work=>return Some(result)
            }
        }
        None
    }

    /// File I/O is polled separately from input, heartbeats and the WSS reader.
    /// Before the first byte we can replay the original frame on WSS. After
    /// that point a failure cancels only this file, never duplicates a prefix.
    pub async fn send(&self, mut bulk: tokio::sync::mpsc::Receiver<Value>) -> Result<()> {
        let mut sending = HashMap::<String, Upload>::new();
        let mut retry = [Instant::now(); 2];
        loop {
            sending.retain(|id, _| self.state.borrow().uploads.size(id).is_some());
            let mut msg = tokio::select! {
                _=self.changed.notified()=>continue,
                msg=bulk.recv()=>msg.context("文件发送通道已关闭")?,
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
                            .while_active(&id, self.start(&id, size, multi, &mut retry))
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
                        .while_active(&id, upload.chunk(&msg, &self.traffic))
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
                    match self.while_active(&id, upload.finish(&mut msg, host)).await {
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
    async fn chunk(&mut self, msg: &Value, traffic: &Traffic) -> Result<()> {
        ensure!(msg["seq"] == self.seq, "文件分块顺序无效");
        let raw = msg["data"].as_str().context("缺少文件数据")?;
        ensure!(raw.len() <= CHUNK.div_ceil(3) * 4, "文件分块过大");
        let bytes = STANDARD.decode(raw)?;
        ensure!(
            (1..=CHUNK).contains(&bytes.len()) && bytes.len() as u64 <= self.remaining,
            "文件分块大小无效"
        );
        if let Some(parallel) = &mut self.parallel {
            parallel.push(&mut self.streams, &bytes)?;
        } else {
            timeout(IDLE, self.streams[0].write_all(&bytes)).await??;
            traffic.https(true, bytes.len(), self.v2);
        }
        self.remaining -= bytes.len() as u64;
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
            finish_stream(&mut self.streams[0], host).await?;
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
