//! Let an active input route progress during short disk stalls. Only ordinary
//! data chunks may be overtaken. Never speculate across a new take, a drag,
//! or another control message. This buffer belongs to exactly one session.
use super::{Request, input};
use anyhow::{Result, bail, ensure};
use flume::{Receiver, SendTimeoutError, Sender, TrySendError};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

const WINDOW: usize = 16;
const RETRY: Duration = Duration::from_millis(2);

#[derive(PartialEq)]
enum Pending {
    Empty,
    Chunks,
    Barrier,
}

pub(super) struct Ahead<'a> {
    wire: &'a Receiver<Value>,
    requests: &'a Receiver<Request>,
    store: Sender<Value>,
    replay: Receiver<Value>,
    pending: Pending,
}

impl<'a> Ahead<'a> {
    pub(super) fn new(wire: &'a Receiver<Value>, requests: &'a Receiver<Request>) -> Self {
        let (store, replay) = flume::bounded(WINDOW);
        Self {
            wire,
            requests,
            store,
            replay,
            pending: Pending::Empty,
        }
    }

    pub(super) fn next(&mut self) -> &Receiver<Value> {
        // The common path never locks the extra queue.
        if self.pending == Pending::Empty || self.replay.is_empty() {
            self.pending = Pending::Empty;
            self.wire
        } else {
            &self.replay
        }
    }

    pub(super) fn chunk<C>(
        &mut self,
        output: &Sender<C>,
        chunk: C,
        input: &Sender<input::Command>,
        drags: &HashMap<String, HashSet<String>>,
    ) -> Result<()> {
        let mut chunk = match output.try_send(chunk) {
            Ok(()) => return Ok(()),
            Err(TrySendError::Disconnected(_)) => bail!("共享队列已不可用"),
            Err(TrySendError::Full(chunk)) => chunk,
        };
        let deadline = Instant::now() + super::QUEUE_TIMEOUT;
        loop {
            ensure!(
                !self.wire.is_disconnected() && !self.requests.is_disconnected(),
                "会话已关闭"
            );
            let now = Instant::now();
            ensure!(now < deadline, "共享队列已不可用");
            // Never extend the original send budget, even under continuous
            // input. Stop reading at a barrier or a local settings change.
            let until = if self.pending == Pending::Barrier
                || self.store.is_full()
                || !self.requests.is_empty()
            {
                deadline
            } else if let Ok(m) = self.wire.try_recv() {
                self.stage(m, input, deadline, drags)?;
                // Retry without parking between messages in an available burst.
                match output.try_send(chunk) {
                    Ok(()) => return Ok(()),
                    Err(TrySendError::Disconnected(_)) => bail!("共享队列已不可用"),
                    Err(TrySendError::Full(unsent)) => chunk = unsent,
                }
                continue;
            } else {
                deadline.min(now + RETRY)
            };
            match output.send_deadline(chunk, until) {
                Ok(()) => return Ok(()),
                Err(SendTimeoutError::Timeout(unsent)) => chunk = unsent,
                Err(SendTimeoutError::Disconnected(_)) => bail!("共享队列已不可用"),
            }
        }
    }

    fn stage(
        &mut self,
        m: Value,
        input: &Sender<input::Command>,
        deadline: Instant,
        drags: &HashMap<String, HashSet<String>>,
    ) -> Result<()> {
        let kind = m["t"].as_str().unwrap_or_default();
        if kind.starts_with("k.")
            || matches!(
                kind,
                "kvm.keepalive" | "kvm.caps" | "kvm.release" | "ping" | "pong"
            )
        {
            return input
                .send_deadline(input::Command::Wire(m), deadline)
                .map_err(|_| anyhow::anyhow!("键鼠队列已不可用"));
        }
        self.pending = match kind {
            "folder.chunk" => Pending::Chunks,
            "file.chunk"
                if m["id"]
                    .as_str()
                    .is_some_and(|id| !drags.values().any(|ids| ids.contains(id))) =>
            {
                Pending::Chunks
            }
            _ => Pending::Barrier,
        };
        self.store
            .try_send(m)
            .map_err(|_| anyhow::anyhow!("共享队列已不可用"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn key_up_and_release_reach_input_before_a_blocked_disk_resumes() {
        let (tx, wire) = flume::bounded(WINDOW);
        let (_controller, requests) = flume::bounded(1);
        let (input, keys) = flume::bounded(4);
        let (disk, chunks) = flume::bounded(1);
        disk.try_send(1).unwrap();
        let mut ahead = Ahead::new(&wire, &requests);
        let files = json!({"t":"file.chunk","id":"regular","seq":3});
        let folder = json!({"t":"folder.chunk","seq":4});
        for m in [
            files.clone(),
            json!({"t":"k.kd","code":"KeyA"}),
            folder.clone(),
            json!({"t":"k.ku","code":"KeyA"}),
            json!({"t":"kvm.release","route":1}),
        ] {
            tx.try_send(m).unwrap();
        }
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for kind in ["k.kd", "k.ku", "kvm.release"] {
                    let input::Command::Wire(m) =
                        keys.recv_timeout(Duration::from_secs(1)).unwrap()
                    else {
                        panic!("expected input from the wire");
                    };
                    assert_eq!(m["t"], kind);
                }
                // Only the release can unblock this simulated disk.
                assert_eq!(chunks.recv().unwrap(), 1);
            });
            ahead.chunk(&disk, 2, &input, &HashMap::new()).unwrap();
        });
        assert_eq!(chunks.try_recv().unwrap(), 2);
        assert_eq!(ahead.next().try_recv().unwrap(), files);
        assert_eq!(ahead.next().try_recv().unwrap(), folder);
        assert!(ahead.next().is_empty());
    }

    #[test]
    fn control_and_drag_frames_stop_lookahead_until_replayed() {
        let (tx, wire) = flume::bounded(WINDOW);
        let (_controller, requests) = flume::bounded(1);
        let (input, keys) = flume::bounded(4);
        let mut ahead = Ahead::new(&wire, &requests);
        let drags = HashMap::from([("tag".to_owned(), HashSet::from(["drag".to_owned()]))]);
        for control in [
            json!({"t":"file.chunk","id":"drag"}),
            json!({"t":"kvm.take"}),
            json!({"t":"file.cancel"}),
        ] {
            let deadline = Instant::now() + super::super::QUEUE_TIMEOUT;
            ahead
                .stage(control.clone(), &input, deadline, &drags)
                .unwrap();
            assert!(ahead.pending == Pending::Barrier);
            tx.try_send(json!({"t":"k.ku"})).unwrap();
            assert_eq!(ahead.next().try_recv().unwrap(), control);
            assert_eq!(ahead.next().try_recv().unwrap()["t"], "k.ku");
            assert!(ahead.pending == Pending::Empty && keys.is_empty());
        }
    }
}
