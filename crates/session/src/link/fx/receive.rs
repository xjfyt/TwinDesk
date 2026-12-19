use super::*;
use aws_lc_rs::digest::{Context as Hash, SHA256};
use base64_simd::STANDARD;
use futures_util::future::try_join_all;
use serde_json::json;
use tokio::{io::AsyncReadExt, sync::oneshot, task::JoinSet};

struct Active {
    requests: Sender<Request>,
    end: Option<oneshot::Sender<Value>>,
    reserved: u64,
    v2: bool,
}

enum Done {
    Complete,
    Retry,
    Cancel,
    Failed,
}

#[derive(Default)]
pub(in crate::link) struct Downloads {
    active: HashMap<String, Active>,
    jobs: JoinSet<(String, Done)>,
    reply: Option<Value>,
}

impl Downloads {
    // Drain after select! wins, never await a queue inside a cancellable branch.
    pub fn take_reply(&mut self) -> Option<Value> {
        self.reply.take()
    }

    fn begin(&mut self, bridge: &Bridge, id: &str, v2: bool, size: u64) -> bool {
        let Some(peer) = bridge.endpoint.clone() else {
            return false;
        };
        let reserved = if v2 && size > 8 * MIB { size } else { 0 };
        if (v2 && !peer.v2())
            || self.jobs.len() >= MAX_ACTIVE
            || self.active.contains_key(id)
            || reserved + self.active.values().map(|a| a.reserved).sum::<u64>() > RANGE_BUDGET
        {
            return false;
        }
        let (end, ending) = oneshot::channel();
        let hold = bridge.state.borrow().downloads.gate(id);
        let (stop, stopped) = oneshot::channel();
        let (requests, rx) = flume::bounded(4);
        bridge.state.borrow_mut().cancel.insert(id.to_owned(), stop);
        self.active.insert(
            id.to_owned(),
            Active {
                requests,
                end: Some(end),
                reserved,
                v2,
            },
        );
        let id = id.to_owned();
        let inbox = bridge.inbox.clone();
        let traffic = bridge.traffic.clone();
        self.jobs.spawn(async move {
            let transfer = async {
                let ranges = plan(&id, size, v2);
                let fallback = (peer.host() && ranges.len() > 1).then(|| streaming(&id, size));
                let open = async {
                    if peer.host() {
                        collect(&rx, &ranges, fallback.as_ref()).await
                    } else {
                        try_join_all(ranges.iter().map(|r| http::connect(&peer, r, false))).await
                    }
                };
                let deadline = if peer.host() { OPEN } else { OPEN / 2 };
                let Ok(Ok(streams)) = timeout(deadline, open).await else {
                    return Done::Retry;
                };
                // Close admission before reading bytes. A complete collection
                // has exactly one stream per range, except on a single PUT retry.
                drop(rx);
                let ranges = match fallback {
                    Some(single) if streams.len() == 1 => vec![single],
                    _ => ranges,
                };
                let mut data = Sink::new(&inbox, &id, hold);
                let result = data.read(streams, &ranges, peer.host(), &traffic).await;
                if result.is_err() {
                    return Done::Failed;
                }
                let Ok(Ok(mut end)) = gated(data.hold.clone(), ending).await else {
                    return Done::Failed;
                };
                if ranges[0].v2 && !data.verify(&mut end) {
                    return Done::Failed;
                }
                if enqueue(&inbox, end).await.is_err() {
                    return Done::Failed;
                }
                Done::Complete
            };
            let done = tokio::select! {
                biased;
                _ = stopped => Done::Cancel,
                done = transfer => done,
            };
            (id, done)
        });
        true
    }

    pub async fn next(
        &mut self,
        bridge: &Bridge,
        requests: &flume::Receiver<Request>,
    ) -> Result<()> {
        tokio::select! {
            // Retire expired attempts before routing an already queued retry.
            biased;
            job = self.jobs.join_next(), if !self.jobs.is_empty() => {
                let (id,result) = job.context("文件任务退出")??;
                let Some(active) = self.active.remove(&id) else {return Ok(());};
                bridge.state.borrow_mut().cancel.remove(&id);
                match result {
                    Done::Complete | Done::Cancel => {}
                    Done::Retry if bridge.endpoint.as_ref().is_some_and(|p| !p.host()) => {
                        self.reply=Some(failed_pull(&id,active.v2));
                    }
                    Done::Retry => {}
                    Done::Failed => {
                        bridge.state.borrow_mut().downloads.0.remove(&id);
                        self.reply=Some(json!({"t":"file.cancel","id":id}));
                    }
                }
            }
            req = requests.recv_async() => {
                let req = req.context("文件端点已关闭")?;
                self.request(bridge,req).await;
            }
        }
        Ok(())
    }

    async fn request(&mut self, bridge: &Bridge, req: Request) {
        if let Some(Endpoint::Host { ip, token, .. }) = &bridge.endpoint
            && req.authorized(*ip, token)
        {
            let tx = if req.put {
                let size = bridge.state.borrow().downloads.size(&req.id);
                if let Some(size) = size
                    && !self.active.contains_key(&req.id)
                {
                    self.begin(bridge, &req.id, req.v2, size);
                }
                self.active
                    .get(&req.id)
                    .filter(|a| {
                        a.v2 == req.v2 || !req.v2 && a.reserved != 0 && size == Some(a.reserved)
                    })
                    .map(|a| a.requests.clone())
            } else {
                bridge
                    .state
                    .borrow()
                    .pull
                    .get(&req.id)
                    .filter(|(v2, _)| *v2 == req.v2)
                    .map(|(_, tx)| tx.clone())
            };
            if let Some(tx) = tx {
                let _ = tx.try_send(req);
                return;
            }
        }
        let _ = timeout(Duration::from_millis(200), req.reject()).await;
    }

    pub fn incoming(&mut self, bridge: &Bridge, msg: Value) -> Result<Option<Value>> {
        bridge.track(&msg, false);
        let Some(id) = msg["id"].as_str() else {
            return Ok(Some(msg));
        };
        match kind(&msg) {
            "file.pull" if bridge.endpoint.is_some() => {
                let v2 = msg["fx2"] == 1;
                if msg["failed"] == true {
                    let mut state = bridge.state.borrow_mut();
                    if state.pull.get(id).is_some_and(|(want, _)| *want == v2) {
                        state.pull.remove(id);
                    }
                } else if bridge.endpoint.as_ref().is_some_and(|p| !p.host()) {
                    let size = bridge.state.borrow().downloads.size(id);
                    if !size
                        .is_some_and(|n| (!v2 || msg["size"] == n) && self.begin(bridge, id, v2, n))
                    {
                        ensure!(id.len() <= 128, "文件拉取标识过长");
                        self.reply = Some(failed_pull(id, v2));
                    }
                }
                Ok(None)
            }
            "file.end" if bridge.state.borrow().cancel.contains_key(id) => {
                if let Some(end) = self.active.get_mut(id).and_then(|a| a.end.take()) {
                    let _ = end.send(msg);
                }
                Ok(None)
            }
            "file.chunk" if self.active.contains_key(id) => {
                // A host that never got our GET can fall back on WSS.
                bridge.state.borrow_mut().cancel.remove(id);
                Ok(Some(msg))
            }
            _ => Ok(Some(msg)),
        }
    }
}

fn failed_pull(id: &str, v2: bool) -> Value {
    let mut msg = json!({"t":"file.pull","id":id,"failed":true});
    if v2 {
        msg["fx2"] = 1.into();
    }
    msg
}

// The idle timeout applies to a lack of progress, not to the entire
// 64 KiB business chunk. Short reads never change its framing.
async fn read_chunk(
    stream: &mut (impl tokio::io::AsyncRead + Unpin),
    mut buf: &mut [u8],
    hold: Option<&watch::Receiver<bool>>,
    traffic: &Traffic,
    v2: bool,
) -> Result<()> {
    while !buf.is_empty() {
        let n = gated(hold.cloned(), stream.read(buf)).await??;
        ensure!(n > 0, "文件数据不完整");
        traffic.https(false, n, v2);
        buf = &mut buf[n..];
    }
    Ok(())
}

struct Sink<'a> {
    inbox: &'a Sender<Value>,
    id: &'a str,
    seq: u64,
    hash: Hash,
    hashes: Vec<String>,
    hold: Option<watch::Receiver<bool>>,
}

impl<'a> Sink<'a> {
    fn new(inbox: &'a Sender<Value>, id: &'a str, hold: Option<watch::Receiver<bool>>) -> Self {
        Self {
            inbox,
            id,
            seq: 0,
            hash: Hash::new(&SHA256),
            hashes: vec![],
            hold,
        }
    }

    async fn chunk(&mut self, buf: &[u8], v2: bool) -> Result<()> {
        if v2 {
            self.hash.update(buf);
        }
        let mut msg = json!({"t":"file.chunk","seq":self.seq,"id":self.id});
        msg["data"] = STANDARD.encode_to_string(buf).into();
        gated(self.hold.clone(), self.inbox.send_async(msg)).await??;
        self.seq += 1;
        Ok(())
    }

    async fn read(
        &mut self,
        streams: Vec<http::Stream>,
        ranges: &[Range],
        host: bool,
        traffic: &Traffic,
    ) -> Result<()> {
        let mut pairs = streams.into_iter().zip(ranges);
        let (stream, first) = pairs.next().context("缺少文件连接")?;
        if ranges.len() == 1 {
            return self.first(stream, first, host, traffic).await;
        }
        // Publish the first range as it arrives, while later ranges drain
        // concurrently. Waiting for the entire file before the first progress
        // update can expire the business receiver on a slow connection.
        let hold = self.hold.clone();
        let later = try_join_all(pairs.map(|(mut s, r)| {
            let hold = hold.as_ref();
            async move {
                let mut buf = vec![0; r.len as usize];
                let mut hash = Hash::new(&SHA256);
                for chunk in buf.chunks_mut(CHUNK) {
                    read_chunk(&mut s, chunk, hold, traffic, r.v2).await?;
                    hash.update(chunk);
                }
                if host {
                    timeout(OPEN, http::ok(&mut s, 0)).await??;
                }
                Ok::<_, anyhow::Error>((buf, hex::encode(hash.finish())))
            }
        }));
        let (_, data) = tokio::try_join!(self.first(stream, first, host, traffic), later)?;
        for (buf, digest) in data {
            self.hashes.push(digest);
            for chunk in buf.chunks(CHUNK) {
                self.chunk(chunk, true).await?;
            }
        }
        Ok(())
    }

    async fn first(
        &mut self,
        mut stream: http::Stream,
        range: &Range,
        host: bool,
        traffic: &Traffic,
    ) -> Result<()> {
        let mut remaining = range.len;
        let mut buf = vec![0; CHUNK];
        while remaining > 0 {
            let n = remaining.min(CHUNK as u64) as usize;
            read_chunk(
                &mut stream,
                &mut buf[..n],
                self.hold.as_ref(),
                traffic,
                range.v2,
            )
            .await?;
            self.chunk(&buf[..n], range.v2).await?;
            remaining -= n as u64;
        }
        if range.v2 {
            self.hashes.push(hex::encode(self.hash.clone().finish()));
        }
        if host {
            timeout(OPEN, http::ok(&mut stream, 0)).await??;
        }
        Ok(())
    }

    fn verify(self, end: &mut Value) -> bool {
        if end["fx2"] != json!(self.hashes)
            || end["sha256"]
                != hex::encode(super::super::store::sha256(
                    self.hashes.join(",").as_bytes(),
                ))
        {
            return false;
        }
        // fx2 sha256 hashes the comma-separated range hashes, whereas the
        // business receiver independently checks the SHA-256 of file bytes.
        end["sha256"] = hex::encode(self.hash.finish()).into();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::store::sha256;

    #[tokio::test(flavor = "current_thread")]
    async fn hold_blocks_delivery_and_fx2_requires_ordered_digests() {
        let (tx, rx) = flume::bounded(2);
        let (gate, hold) = watch::channel(true);
        let mut sink = Sink::new(&tx, "test", Some(hold));
        {
            let mut chunk = std::pin::pin!(sink.chunk(b"abc", true));
            assert!(futures_util::poll!(&mut chunk).is_pending());
            assert!(rx.is_empty());
            gate.send(false).unwrap();
            chunk.await.unwrap();
        }
        assert_eq!(
            rx.try_recv().unwrap(),
            json!({"t":"file.chunk","seq":0,"id":"test","data":"YWJj"})
        );
        sink.chunk(b"def", true).await.unwrap();
        let hashes = vec![hex::encode(sha256(b"abc")), hex::encode(sha256(b"def"))];
        let summary = hex::encode(sha256(hashes.join(",").as_bytes()));
        let mut end =
            json!({"t":"file.end","id":"test","sha256":summary,"fx2":hashes,"extension":3});
        let mut wrong = Sink::new(&tx, "test", None);
        wrong.hashes = hashes.iter().rev().cloned().collect();
        assert!(!wrong.verify(&mut end));
        sink.hashes = hashes;
        assert!(sink.verify(&mut end));
        assert_eq!(end["sha256"], hex::encode(sha256(b"abcdef")));
        assert_eq!(end["extension"], 3);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn partial_reads_survive_pause_and_reject_early_eof() {
        use tokio::io::AsyncWriteExt;
        let (mut tx, mut rx) = tokio::io::duplex(6);
        let (gate, hold) = watch::channel(false);
        let traffic = Traffic::default();
        let mut buf = [0; 6];
        {
            let mut read =
                std::pin::pin!(read_chunk(&mut rx, &mut buf, Some(&hold), &traffic, true));
            tx.write_all(b"abc").await.unwrap();
            assert!(futures_util::poll!(&mut read).is_pending());
            gate.send(true).unwrap();
            tx.write_all(b"def").await.unwrap();
            assert!(futures_util::poll!(&mut read).is_pending());
            gate.send(false).unwrap();
            read.await.unwrap();
        }
        assert_eq!(&buf, b"abcdef");
        tx.write_all(b"short").await.unwrap();
        drop(tx);
        assert!(
            read_chunk(&mut rx, &mut buf, None, &traffic, true)
                .await
                .is_err()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn incomplete_parallel_put_allows_the_authorized_streaming_retry() {
        retry_put(false).await;
        retry_put(true).await;
    }

    async fn retry_put(complete: bool) {
        use crate::link::{store::Store, wire::Listener};
        use tokio::io::AsyncWriteExt;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let mut listener = Listener::bind(0, &store).await.unwrap();
        let port = listener.port().unwrap();
        let host = Endpoint::Host {
            ip: Ipv4Addr::LOCALHOST,
            token: "secret".into(),
            fx2: true,
        };
        let guest = Endpoint::Guest {
            local: Some(Ipv4Addr::LOCALHOST),
            addr: SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
            token: "secret".into(),
            fp: store.fp,
            fx2: Some(port),
        };
        let (incoming, requests) = flume::bounded(4);
        let (wire, _wire) = flume::bounded(4);
        let (inbox, data) = flume::bounded(4);
        let bridge = Bridge::new(Some(host), wire, inbox);
        let mut downloads = Downloads::default();
        let size = 12 * MIB;
        bridge.track(&json!({"t":"file.offer","id":"x","size":size}), false);
        bridge.track(&json!({"t":"file.accept","id":"x"}), true);
        let transfer = async {
            // One PUT reached the host before another connection failed.
            let partial = http::connect(&guest, &plan("x", size, true)[0], true)
                .await
                .unwrap();
            downloads.next(&bridge, &requests).await.unwrap();
            drop(partial);
            let mut single = http::connect(&guest, &plan("x", size, false)[0], true)
                .await
                .unwrap();
            downloads.next(&bridge, &requests).await.unwrap();
            let bytes = vec![7; CHUNK];
            let encoded = STANDARD.encode_to_string(&bytes);
            let mut hash = Hash::new(&SHA256);
            for seq in 0..if complete { size / CHUNK as u64 } else { 1 } {
                hash.update(&bytes);
                single.write_all(&bytes).await.unwrap();
                single.flush().await.unwrap();
                let frame = data.recv_async().await.unwrap();
                assert_eq!(frame["t"], "file.chunk");
                assert_eq!(frame["seq"], seq);
                assert_eq!(frame["data"], encoded);
            }
            if complete {
                http::response(&mut single, None).await.unwrap();
                let end = json!({"t":"file.end","id":"x","sha256":hex::encode(hash.finish())});
                assert!(downloads.incoming(&bridge, end.clone()).unwrap().is_none());
                downloads.next(&bridge, &requests).await.unwrap();
                assert!(downloads.take_reply().is_none());
                assert_eq!(data.try_recv().unwrap(), end);
            } else {
                drop(single);
                // After delivery starts, a second failure cancels, never replays.
                downloads.next(&bridge, &requests).await.unwrap();
                assert_eq!(downloads.take_reply().unwrap()["t"], "file.cancel");
            }
            assert!(data.is_empty());
        };
        tokio::select! {
            _ = listener.busy(incoming) => unreachable!(),
            result = timeout(Duration::from_secs(5), transfer) => result.unwrap(),
        }
    }
}
