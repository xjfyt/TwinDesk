use crate::{IDLE, MAX_FILES, MAX_SIZE, Output, paths};
use flume::{Receiver, Sender};
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    fs, io,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use twindesk_core::transfer::{self, Frame};
use uuid::Uuid;

const ANSWER: Duration = Duration::from_secs(15);
const MAX_BATCHES: usize = 64;

struct Source {
    path: PathBuf,
    rel: String,
    size: u64,
}

#[derive(Default)]
pub(super) struct Plan {
    files: Vec<Source>,
    bytes: u64,
    entries: usize,
}

impl Plan {
    fn walk(
        &mut self,
        entries: Vec<PathBuf>,
        parent: &str,
        updates: &Sender<impl Send>,
    ) -> Result<(), &'static str> {
        let mut used = HashSet::new();
        for path in entries {
            if updates.is_disconnected() {
                return Err("已取消文件发送");
            }
            if !path.is_absolute() {
                return Err("需要本机绝对路径");
            }
            let meta = path.symlink_metadata().map_err(|_| "无法读取所选文件")?;
            if paths::linked(&meta) || !(meta.is_dir() || meta.is_file()) {
                continue;
            }
            let name = paths::portable(&path, &mut used).ok_or("文件名无效")?;
            let rel = if parent.is_empty() {
                name
            } else {
                format!("{parent}/{name}")
            };
            paths::relative(&rel).ok_or("文件路径过长或目录层级过深")?;
            let canonical = path.canonicalize().map_err(|_| "无法访问所选文件")?;
            // Children were enumerated under a canonical parent. Reject
            // redirects introduced between enumeration and the walk.
            if !parent.is_empty() && canonical.parent() != path.parent() {
                return Err("所选目录已更改");
            }
            let path = canonical;
            if meta.is_dir() {
                let mut children = Vec::new();
                for entry in fs::read_dir(path).map_err(|_| "无法打开所选目录")? {
                    if updates.is_disconnected() {
                        return Err("已取消文件发送");
                    }
                    let child = entry.map_err(|_| "无法读取目录内容")?;
                    if child.file_name() == ".DS_Store" {
                        continue;
                    }
                    self.entries += 1;
                    if self.entries > 2 * MAX_FILES {
                        return Err("选择的文件和目录过多");
                    }
                    children.push(child.path());
                }
                children.sort_unstable();
                self.walk(children, &rel, updates)?;
            } else {
                if self.files.len() == MAX_FILES {
                    return Err("每批最多发送 10000 个文件");
                }
                let size = meta.len();
                if size > MAX_SIZE {
                    return Err("单个文件不能超过 16 TiB");
                }
                self.bytes += size;
                self.files.push(Source { path, rel, size });
            }
        }
        Ok(())
    }

    pub fn build(paths: Vec<PathBuf>, updates: &Sender<impl Send>) -> Result<Self, &'static str> {
        if paths.len() > MAX_FILES {
            return Err("选择的文件过多");
        }
        let mut plan = Plan {
            entries: paths.len(),
            ..Plan::default()
        };
        plan.walk(paths, "", updates)?;
        if plan.files.is_empty() {
            return Err("没有可发送的普通文件，空目录和链接会被跳过");
        }
        Ok(plan)
    }

    pub fn manifest(&self, id: &str) -> Value {
        use std::collections::{BTreeMap, BTreeSet};
        let mut roots = BTreeMap::new();
        let mut dirs = BTreeSet::new();
        let mut list = Vec::new();
        for file in &self.files {
            let mut name = file.rel.as_str();
            while let Some((parent, _)) = name.rsplit_once('/') {
                dirs.insert(parent);
                name = parent;
            }
            let item = roots.entry(name).or_insert((name != file.rel, 0u64));
            item.1 += file.size;
            list.push(json!({"rel":file.rel,"size":file.size}));
        }
        let items: Vec<_> = roots
            .into_iter()
            .map(|(name, (dir, size))| json!({"name":name,"dir":dir,"size":size}))
            .collect();
        json!({"t":"fclip.offer","id":id,"items":items,"dirs":dirs,"list":list,"bytes":self.bytes,"files":self.files.len()})
    }
}

pub(super) struct Offer {
    id: String,
    rel: String,
    size: u64,
    index: usize,
    count: usize,
    bytes: u64,
}

pub(super) enum Update {
    Offer(Offer),
    Data(Frame),
    Error(&'static str),
}

// One reader per batch, with at most two frames of read-ahead. It never
// opens a source before accept and never writes directly to the session.
enum Work {
    Paths(Vec<PathBuf>),
    Paste(String, Plan),
}

fn produce(work: Work, updates: Sender<Update>, accepted: Receiver<bool>) {
    let plan = match work {
        Work::Paths(paths) => match Plan::build(paths, &updates) {
            Ok(plan) => plan,
            Err(e) => {
                let _ = updates.send(Update::Error(e));
                return;
            }
        },
        Work::Paste(_, plan) => plan,
    };
    let count = plan.files.len();
    for (index, source) in plan.files.into_iter().enumerate() {
        let id = Uuid::new_v4().to_string();
        let offer = Offer {
            id: id.clone(),
            rel: source.rel,
            size: source.size,
            index,
            count,
            bytes: plan.bytes,
        };
        if updates.send(Update::Offer(offer)).is_err() {
            return;
        }
        match accepted.recv() {
            Ok(true) if !updates.is_disconnected() => {}
            Ok(false) => continue,
            _ => return,
        }
        let result = paths::open_source(&source.path, source.size).and_then(|file| {
            transfer::stream(file, &id, source.size, |frame| {
                updates
                    .send(Update::Data(frame))
                    .map_err(|_| io::ErrorKind::Interrupted.into())
            })
        });
        if result.is_err()
            && updates
                .send(Update::Error("读取失败或文件大小已更改"))
                .is_err()
        {
            return;
        }
    }
}

#[derive(PartialEq)]
enum Phase {
    Next,
    Offered,
    Streaming,
    Confirming,
}

struct Batch {
    id: String,
    kind: &'static str,
    updates: Receiver<Update>,
    accepted: Sender<bool>,
    phase: Phase,
    file: Option<Offer>,
    touched: Instant,
    progress: Instant,
    sent: u64,
    failed: usize,
}

impl Batch {
    fn start(work: Work) -> io::Result<Self> {
        let (kind, id) = match &work {
            Work::Paths(_) => ("send", Uuid::new_v4().to_string()),
            Work::Paste(id, _) => ("paste", id.clone()),
        };
        let (tx, updates) = flume::bounded(2);
        let (accepted, rx) = flume::bounded(1);
        thread::Builder::new()
            .name("twindesk-files-read".into())
            .spawn(move || produce(work, tx, rx))?;
        Ok(Self {
            id,
            kind,
            updates,
            accepted,
            phase: Phase::Next,
            file: None,
            touched: Instant::now(),
            progress: Instant::now(),
            sent: 0,
            failed: 0,
        })
    }

    fn discard(&self, output: &mut Output, notify: bool) {
        if let Some(f) = &self.file {
            output.wire.retain(|m| m["id"] != f.id);
            if notify {
                output.push(json!({"t":"file.cancel", "id":f.id}));
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Queue {
    pending: VecDeque<Work>,
    current: Option<Batch>,
}

impl Queue {
    pub fn enqueue(&mut self, paths: Vec<PathBuf>, output: &Output) {
        if paths.is_empty() {
            return;
        }
        if self.pending.len() >= MAX_BATCHES || paths.len() > MAX_FILES {
            output.status("发送队列已满或选择的文件过多");
            return;
        }
        self.pending.push_back(Work::Paths(paths));
        output.status("文件已加入发送队列");
    }

    pub fn paste(&mut self, id: String, plan: Plan, output: &mut Output) {
        if self.current.is_some() || !self.pending.is_empty() {
            output.push(json!({"t":"fclip.gone","id":id}));
            output.status("正在传输其他文件，请稍后再复制");
        } else {
            self.pending.push_back(Work::Paste(id, plan));
        }
    }

    pub fn revoke_paste(&mut self, output: &mut Output) {
        self.pending.retain(|w| matches!(w, Work::Paths(_)));
        if self.current.as_ref().is_some_and(|b| b.kind == "paste")
            && let Some(b) = self.current.take()
        {
            b.discard(output, true);
            output.push(json!({"t":"fclip.gone","id":b.id}));
        }
    }

    pub fn source(&mut self, output: &Output) -> Option<&Receiver<Update>> {
        while self.current.is_none() {
            let paths = self.pending.pop_front()?;
            match Batch::start(paths) {
                Ok(batch) => self.current = Some(batch),
                Err(_) => output.status("无法启动文件读取任务"),
            }
        }
        let b = self.current.as_ref()?;
        matches!(b.phase, Phase::Next | Phase::Streaming).then_some(&b.updates)
    }

    pub fn owns(&self, message: &Value) -> bool {
        self.current
            .as_ref()
            .and_then(|b| b.file.as_ref())
            .is_some_and(|f| message["id"] == f.id)
    }

    pub fn update(&mut self, result: Result<Update, flume::RecvError>, output: &mut Output) {
        let Some(b) = &mut self.current else { return };
        b.touched = Instant::now();
        match result {
            Ok(Update::Offer(f)) => {
                let name = f.rel.rsplit('/').next().unwrap();
                output.push(json!({
                    "t":"file.offer", "id":f.id, "name":name, "size":f.size,
                    "drop":b.kind, "batch":b.id, "rel":f.rel, "index":f.index,
                    "count":f.count, "bytes":f.bytes,
                }));
                output.status(format!(
                    "等待对方接收（{}/{}）：{}",
                    f.index + 1,
                    f.count,
                    f.rel
                ));
                b.phase = Phase::Offered;
                b.file = Some(f);
                b.sent = 0;
            }
            Ok(Update::Data(frame)) => {
                let f = b.file.as_ref().unwrap();
                match &frame {
                    Frame::Chunk { data, .. } => {
                        b.sent += crate::decoded_len(data);
                        if b.progress.elapsed() >= Duration::from_millis(100) || b.sent == f.size {
                            output.progress(&f.rel, false, b.sent, f.size);
                            b.progress = b.touched;
                        }
                    }
                    Frame::End { .. } => b.phase = Phase::Confirming,
                }
                output.push(json!(frame));
            }
            Ok(Update::Error(reason)) => {
                b.discard(output, true);
                if b.file.is_some() {
                    self.advance(false, reason, output);
                } else {
                    output.status(reason);
                    self.current = None;
                }
            }
            Err(_) => {
                b.discard(output, true);
                output.status("文件读取任务已中断");
                self.current = None;
            }
        }
    }

    pub fn answer(&mut self, message: &Value, output: &mut Output) {
        let owns = self.owns(message);
        let Some(b) = &mut self.current else { return };
        let ok = message["ok"] == true;
        if message["t"] == "files.done" {
            // Some v1 receivers report the final batch before file.done.
            if message["batch"] == b.id {
                if b.phase == Phase::Confirming
                    && b.file.as_ref().is_some_and(|f| f.index + 1 == f.count)
                {
                    self.advance(ok, "对方未能保存整批文件", output);
                } else if !ok {
                    b.discard(output, true);
                    output.status("对方已停止接收此批文件");
                    self.current = None;
                }
            }
            return;
        }
        if !owns {
            return;
        }
        let Some(f) = b.file.as_ref() else { return };
        match message["t"].as_str() {
            Some("file.accept") if b.phase == Phase::Offered => {
                if b.accepted.try_send(true).is_err() {
                    b.discard(output, true);
                    output.status("文件读取任务已中断");
                    self.current = None;
                    return;
                }
                b.phase = Phase::Streaming;
                b.touched = Instant::now();
                b.progress = b.touched;
                output.progress(&f.rel, false, 0, f.size);
            }
            Some("file.refuse") if b.phase == Phase::Offered => {
                if message["why"] == "not_allowed" {
                    output.status("对方不允许接收文件");
                    self.current = None;
                    return;
                }
                let reason = match message["why"].as_str() {
                    Some("too_big") => "文件超出对方的大小限制",
                    Some("busy") => "对方正在接收其他文件",
                    _ => "对方拒绝接收",
                };
                let _ = b.accepted.try_send(false);
                self.advance(false, reason, output);
            }
            Some("file.done") if b.phase == Phase::Confirming => {
                self.advance(ok, "对方保存文件失败", output);
            }
            Some("file.done") if !ok && b.phase == Phase::Streaming => {
                b.discard(output, false);
                output.status("对方接收失败，已停止发送此批文件");
                self.current = None;
            }
            Some("file.cancel") => {
                b.discard(output, false);
                output.status("对方已取消接收");
                self.current = None;
            }
            _ => {}
        }
    }

    fn advance(&mut self, ok: bool, reason: &str, output: &Output) {
        let b = self.current.as_mut().unwrap();
        let f = b.file.take().unwrap();
        if !ok {
            b.failed += 1;
            output.status(format!("{reason}：{}", f.rel));
        }
        if f.index + 1 == f.count {
            if b.failed == 0 {
                output.status(format!("已发送 {} 个文件", f.count));
            } else if f.count > 1 {
                output.status(format!("本批 {} 个文件，{} 个发送失败", f.count, b.failed));
            }
            self.current = None;
        } else {
            b.phase = Phase::Next;
            b.touched = Instant::now();
        }
    }

    pub fn cancel(&mut self, output: &mut Output) {
        self.pending.clear();
        if let Some(b) = self.current.take() {
            b.discard(output, true);
            output.status("已停止文件发送");
        }
    }

    pub fn expire(&mut self, output: &mut Output) {
        if let Some(b) = &self.current {
            let limit = if b.phase == Phase::Offered {
                ANSWER
            } else {
                IDLE
            };
            if b.touched.elapsed() >= limit {
                b.discard(output, true);
                output.status("文件发送超时，已取消此批文件");
                self.current = None;
            }
        }
    }
}
