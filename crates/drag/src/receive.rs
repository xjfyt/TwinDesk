use crate::{
    Ports,
    manifest::Manifest,
    native::{Native, Writer},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::{Duration, Instant},
};
use twindesk_core::transfer::Frame;
#[cfg(not(target_os = "linux"))]
use {crate::native::private_dir, tempfile::TempDir};

pub struct Receiving {
    pub drag: String,
    // Separate local generation: a late native event cannot target a new
    // session, even if a peer reuses its drag ID.
    pub tag: String,
    manifest: Manifest,
    unoffered: HashMap<String, usize>,
    ids: HashMap<String, usize>,
    queued: VecDeque<String>,
    accepted: HashSet<usize>,
    active: HashMap<usize, Writer>,
    verified: HashSet<usize>,
    native: Native,
    #[cfg(not(target_os = "linux"))]
    root: TempDir,
    armed_at: Option<Instant>,
    last: Instant,
    release: Option<Instant>,
    dropped: bool,
    #[cfg(windows)]
    nudged: bool,
    #[cfg(all(unix, not(target_os = "linux")))]
    started: bool,
}

impl Receiving {
    pub fn new(
        drag: String,
        msg: Value,
        #[cfg(target_os = "linux")] directory: &std::path::Path,
    ) -> Result<Self> {
        let mut manifest: Manifest = serde_json::from_value(msg).context("拖放清单格式无效")?;
        manifest.validate()?;
        let unoffered = manifest
            .list
            .iter()
            .enumerate()
            .map(|(i, file)| (file.rel.clone(), i))
            .collect();
        #[cfg(not(target_os = "linux"))]
        let (root, native) = {
            let root = private_dir(&std::env::temp_dir())?;
            let native = Native::new(root.path(), &manifest)?;
            (root, native)
        };
        #[cfg(target_os = "linux")]
        let native = Native::new(directory);
        Ok(Self {
            drag,
            tag: String::new(),
            manifest,
            unoffered,
            ids: HashMap::new(),
            queued: VecDeque::new(),
            accepted: HashSet::new(),
            active: HashMap::new(),
            verified: HashSet::new(),
            #[cfg(not(target_os = "linux"))]
            root,
            native,
            armed_at: None,
            last: Instant::now(),
            release: None,
            dropped: false,
            #[cfg(windows)]
            nudged: false,
            #[cfg(all(unix, not(target_os = "linux")))]
            started: false,
        })
    }

    pub fn armed(&self) -> bool {
        self.armed_at.is_some()
    }

    pub fn arm(&mut self, tag: String, count: usize, ports: &Ports) -> Result<()> {
        ensure!(
            !self.armed() && self.manifest.items.len() == count,
            "拖放项目数不符"
        );
        self.tag = tag;
        ports.event(crate::Event::Arm {
            wire_id: self.drag.clone(),
            command: self.native.start(
                &self.tag,
                &self.manifest,
                #[cfg(not(target_os = "linux"))]
                self.root.path(),
            )?,
        })?;
        self.last = Instant::now();
        self.armed_at = Some(self.last);
        self.accept(ports)
    }

    pub fn offer(&mut self, id: &str, msg: &Value, ports: &Ports) -> Result<()> {
        let rel = msg["rel"].as_str().context("缺少拖放文件路径")?;
        let i = *self.unoffered.get(rel).context("未知或重复的拖放文件")?;
        ensure!(
            !self.ids.contains_key(id)
                && msg["size"].as_u64() == Some(self.manifest.list[i].size)
                && msg
                    .get("name")
                    .is_none_or(|v| v.as_str() == rel.rsplit('/').next())
                && msg
                    .get("index")
                    .is_none_or(|v| v.as_u64() == Some(i as u64))
                && msg
                    .get("count")
                    .is_none_or(|v| v.as_u64() == Some(self.manifest.list.len() as u64)),
            "拖放文件与清单不符"
        );
        self.unoffered.remove(rel);
        self.ids.insert(id.to_owned(), i);
        self.queued.push_back(id.to_owned());
        self.accept(ports)
    }

    // Bound the number of concurrent streams even when the peer offers its
    // whole tree in one burst. Preserve offer order for OLE's sequential reads.
    fn accept(&mut self, ports: &Ports) -> Result<()> {
        while self.armed_at.is_some() && self.accepted.len() < 8 {
            let Some(id) = self.queued.pop_front() else {
                break;
            };
            ports.wire(json!({"t":"file.accept", "id":id}))?;
            self.accepted.insert(self.ids[&id]);
            self.last = Instant::now();
        }
        Ok(())
    }

    pub fn frame(&mut self, msg: Value, ports: &Ports) -> Result<()> {
        let Some(id) = msg["id"].as_str() else {
            return Ok(());
        };
        let Some(&i) = self.ids.get(id) else {
            return Ok(());
        };
        ensure!(self.accepted.contains(&i), "拖放文件传输状态无效");
        #[cfg(windows)]
        {
            self.native.receiving = Some(i);
        }
        ensure!(msg["t"] != "file.cancel", "对方取消了文件传输");
        let writer = match self.active.remove(&i) {
            Some(writer) => writer,
            #[cfg(target_os = "linux")]
            None => self.native.writer(&self.manifest, i, id.to_owned())?,
            #[cfg(not(target_os = "linux"))]
            None => Native::writer(self.root.path(), &self.manifest, i, id.to_owned())?,
        };
        let frame: Frame = serde_json::from_value(msg).context("拖放文件分块格式无效")?;
        if let Some(writer) = writer.receive(frame).context("拖放文件写入或校验失败")? {
            self.active.insert(i, writer);
        } else {
            self.accepted.remove(&i);
            self.verified.insert(i);
            #[cfg(not(target_os = "linux"))]
            self.native.verified(i, &self.tag, ports)?;
            self.accept(ports)?;
        }
        self.last = Instant::now();
        Ok(())
    }

    pub fn release(&mut self) {
        if self.armed_at.is_some() && self.release.is_none() {
            self.release = Some(Instant::now());
        }
    }

    pub fn released(&self) -> bool {
        self.release.is_some() || self.dropped
    }

    pub fn event(&mut self, msg: &Value, ports: &Ports) -> Result<bool> {
        ensure!(self.armed_at.is_some(), "拖放会话尚未启动");
        match msg["event"].as_str() {
            #[cfg(all(unix, not(target_os = "linux")))]
            Some("dragStarted") => self.started = true,
            #[cfg(all(unix, not(target_os = "linux")))]
            Some("dragWrite") => {
                if let Err(e) = self.native.request(msg) {
                    reject_write(msg, ports);
                    return Err(e);
                }
                self.dropped = true;
            }
            #[cfg(windows)]
            Some("dragDone") => {
                ensure!(msg["ok"] == true, "Windows 未能完成拖放");
                self.native.done = true;
                self.dropped = true;
            }
            Some("dragEnded" | "dragState") => match msg["result"].as_str() {
                Some("dropped") => self.dropped = true,
                Some("failed") => bail!("系统无法完成文件拖放"),
                _ => return Ok(true),
            },
            _ => return Ok(false),
        }
        #[cfg(any(windows, target_os = "linux"))]
        let _ = ports;
        self.last = Instant::now();
        Ok(false)
    }

    pub fn busy(&self) -> bool {
        #[cfg(all(unix, not(target_os = "linux")))]
        {
            self.native.busy()
        }
        #[cfg(any(windows, target_os = "linux"))]
        {
            false
        }
    }

    /// True only when the native target and every network stream finished.
    pub fn step(&mut self, ports: &Ports) -> Result<bool> {
        let Some(armed_at) = self.armed_at else {
            ensure!(
                self.last.elapsed() < Duration::from_millis(1500),
                "等待对方接管鼠标超时"
            );
            return Ok(false);
        };
        // Incoming bytes are progress for a copy, not evidence that the
        // native drag still has an owner (e.g. a lost physical release).
        ensure!(
            self.last.elapsed() < Duration::from_secs(120)
                && (self.released() || armed_at.elapsed() < Duration::from_secs(120)),
            "文件拖放超时"
        );
        #[cfg(target_os = "linux")]
        {
            let _ = ports;
            if self.release.is_none() || self.verified.len() != self.manifest.list.len() {
                return Ok(false);
            }
            self.native.publish()?;
            Ok(true)
        }
        #[cfg(windows)]
        {
            if !self.dropped
                && !self.nudged
                && self
                    .release
                    .is_some_and(|t| t.elapsed() >= Duration::from_millis(400))
            {
                ports.helper(json!({"cmd":"dragDrop", "drag":self.tag}))?;
                self.nudged = true;
            }
            Ok(self.native.done && self.verified.len() == self.manifest.list.len())
        }
        #[cfg(all(unix, not(target_os = "linux")))]
        {
            if !self.started && !self.dropped {
                ensure!(
                    armed_at.elapsed() < Duration::from_secs(5),
                    "等待系统开始拖放超时"
                );
            }
            if !self.dropped
                && self
                    .release
                    .is_some_and(|t| t.elapsed() > Duration::from_secs(5))
            {
                bail!("等待系统接收拖放超时");
            }
            if self.native.busy() {
                self.native.step(&self.tag, ports)?;
                self.last = Instant::now();
            }
            Ok(self.native.done() && self.verified.len() == self.manifest.list.len())
        }
    }

    pub fn finish(self, result: &str, ports: &Ports) {
        let _ = ports.event(crate::Event::Retired(self.drag.clone()));
        let success = result == "dropped";
        if self.armed_at.is_some() && !success {
            let _ = ports.helper(json!({"cmd":"dragCancel", "drag":self.tag}));
            #[cfg(not(target_os = "linux"))]
            self.native.abort(&self.tag, ports);
        }
        if ports
            .wire(json!({"t":"drag.end", "drag":self.drag, "result":result}))
            .is_err()
        {
            return;
        }
        for (id, &i) in &self.ids {
            let msg = if !self.accepted.contains(&i) && !self.verified.contains(&i) {
                json!({"t":"file.refuse", "id":id, "why":"not_allowed"})
            } else if success || self.native.delivered(i) {
                json!({"t":"file.done", "id":id, "ok":true})
            } else {
                json!({"t":"file.done", "id":id, "ok":false, "error":"文件拖放未完成"})
            };
            if ports.wire(msg).is_err() {
                break;
            }
        }
    }
}

pub fn reject_write(msg: &Value, ports: &Ports) {
    if msg["event"] == "dragWrite" {
        let _ = ports.helper(json!({
            "cmd":"dragWritten", "drag":msg["drag"], "index":msg["index"],
            "error":"文件拖放请求无效或已取消"
        }));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn finder_promise_waits_for_both_verified_data_and_local_destination() -> Result<()> {
    let target = tempfile::tempdir()?;
    for request_first in [true, false] {
        let (outgoing, _wire) = flume::bounded(8);
        let (events, replies) = flume::bounded(8);
        let ports = Ports { events, outgoing };
        let item = json!({"rel":"测试.txt", "size":3});
        let mut rx = Receiving::new(
            "peer".into(),
            json!({"items":[{"name":"测试.txt","dir":false,"size":3}],"list":[item]}),
        )?;
        rx.arm("local".into(), 1, &ports)?;
        rx.offer("id", &item, &ports)?;
        rx.event(&json!({"event":"dragStarted"}), &ports)?;
        let path = target.path().join(format!("Finder {request_first}.txt"));
        let request = json!({"event":"dragWrite","index":0,"path":path});
        if request_first {
            rx.event(&request, &ports)?;
            assert!(!rx.step(&ports)?);
            assert!(!path.exists());
        }
        let mut frames = Vec::new();
        twindesk_core::transfer::stream(&b"abc"[..], "id", 3, |frame| {
            frames.push(serde_json::to_value(frame)?);
            Ok(())
        })?;
        for frame in frames {
            rx.frame(frame, &ports)?;
        }
        if !request_first {
            assert!(!rx.step(&ports)?);
            assert!(!path.exists());
            rx.event(&request, &ports)?;
        }
        assert!(rx.step(&ports)?);
        assert_eq!(std::fs::read(path)?, b"abc");
        assert!(replies.drain().any(|e| matches!(e, crate::Event::Helper(m)
            if m["cmd"] == "dragWritten" && m["drag"] == "local" && m["index"] == 0)));
    }
    Ok(())
}
