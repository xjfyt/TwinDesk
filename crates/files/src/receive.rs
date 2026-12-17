use crate::{IDLE, MAX_FILES, MAX_SIZE, Output, Settings, identifier, paste, paths};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    time::{Duration, Instant},
};
use twindesk_core::transfer::{Frame, Incoming};

// mac/filesend offers the entire list before pumping accepted files. Keep
// these offers cheap: create a temporary file only on first chunk (or end
// for a zero-byte file). The v1 control channel normally pumps one at a time.
const MAX_OPEN: usize = 8;
const MAX_BATCHES: usize = 64;

struct Writing {
    target: PathBuf,
    sink: Incoming,
    touched: Instant,
}

struct File {
    batch: Option<String>,
    can_hold: bool,
    held: bool,
    rel: PathBuf,
    size: u64,
    bytes: u64,
    progress: Instant,
    writing: Option<Writing>,
}

struct Batch {
    grant: Option<paste::Manifest>,
    cont: Option<String>,
    count: usize,
    indices: HashSet<usize>,
    finished: usize,
    saved: usize,
    last_step: Instant,
    last_id: Option<String>,
    tree: paths::Tree,
}

enum Stop {
    Local,
    Peer,
    Pause,
}

impl Batch {
    fn report(&self, key: &str, output: &mut Output) {
        output.push(json!({
            "t":"files.done", "batch":key, "ok":self.saved == self.count, "files":self.saved
        }));
        if self.count > 1 {
            output.status(format!("本批已接收 {} / {} 个文件", self.saved, self.count));
        }
    }
}

#[derive(Default)]
pub(super) struct Queue {
    root: Option<PathBuf>,
    files: HashMap<String, File>,
    batches: HashMap<String, Batch>,
    // JS pauses end the old batch. Keep only directory mappings, never
    // temporary files or grants, and only within this connection and root.
    kept: VecDeque<(String, paths::Tree)>,
    stopped: VecDeque<String>,
    reserved: HashSet<PathBuf>,
    activity: Option<Instant>,
}

impl Drop for Queue {
    fn drop(&mut self) {
        // Temp files must go before attempting to remove empty directories.
        self.files.clear();
        if let Some(root) = &self.root {
            for b in self.batches.values() {
                b.tree.cleanup(root);
            }
        }
    }
}

impl Queue {
    pub fn offer(
        &mut self,
        m: &Value,
        settings: &Settings,
        clipboard: &mut paste::Clipboard,
        output: &mut Output,
    ) {
        let Some(id) = identifier(&m["id"]) else {
            return;
        };
        if self.files.contains_key(id) {
            // Never let a second offer replace an existing sink.
            return;
        }
        let is_batch = m["drop"] == "send" || m["drop"] == "paste";
        let batch = is_batch.then(|| identifier(&m["batch"])).flatten();
        let grant = batch.and_then(|key| clipboard.take_grant(key));
        // Offers already in transit must not restart a cancelled Mac batch.
        if batch.is_some_and(|key| self.stopped.iter().any(|s| s == key)) {
            output.push(json!({"t":"file.refuse", "id":id, "why":"not_allowed"}));
            return;
        }
        let result = if self.files.len() + output.completed.len() >= MAX_FILES {
            Err("busy")
        } else {
            self.prepare(m, settings, is_batch, batch, grant)
        };
        match result {
            Ok(file) => {
                let mut accept = json!({"t":"file.accept", "id":id});
                if file.can_hold {
                    accept["hold"] = json!(1);
                }
                self.files.insert(id.to_owned(), file);
                self.activity = Some(Instant::now());
                output.push(accept);
            }
            Err(why) => {
                output.push(json!({"t":"file.refuse", "id":id, "why":why}));
                // The original Mac sender clears batch UI on files.done,
                // including when its first offer was refused.
                if let Some(key) = batch {
                    if self.batches.contains_key(key) {
                        self.stop_batch(key, Stop::Local, output);
                    } else {
                        self.remember_stop(key);
                        output.push(json!({"t":"files.done","batch":key,"ok":false,"files":0}));
                    }
                }
                let text = match why {
                    "not_allowed" if !settings.receive => "已关闭文件接收",
                    "not_allowed" => "无法接收文件，请检查接收目录或传输类型",
                    "too_big" => "文件大小无效或超过 16 TiB",
                    "busy" => "文件接收队列已满",
                    _ => "文件名、路径或批次信息无效",
                };
                output.status(text);
            }
        }
    }

    fn prepare(
        &mut self,
        m: &Value,
        settings: &Settings,
        is_batch: bool,
        batch: Option<&str>,
        grant: Option<paste::Manifest>,
    ) -> Result<File, &'static str> {
        if !settings.receive || !(is_batch || m.get("drop").is_none() || m["drop"] == "point") {
            return Err("not_allowed");
        }
        let size = m["size"]
            .as_u64()
            .filter(|&n| n <= MAX_SIZE)
            .ok_or("too_big")?;
        let name = m["name"].as_str().ok_or("bad_message")?;
        if name.contains('/') || paths::relative(name).is_none() {
            return Err("bad_message");
        }
        let rel = match m.get("rel") {
            Some(v) if is_batch => v.as_str().ok_or("bad_message")?,
            Some(_) => return Err("bad_message"),
            None => name,
        };
        let rel = paths::relative(rel).ok_or("bad_message")?;
        if rel.file_name() != Some(name.as_ref()) {
            return Err("bad_message");
        }
        if is_batch {
            let key = batch.ok_or("bad_message")?;
            let pasting = m["drop"] == "paste";
            let manifest = self
                .batches
                .get(key)
                .and_then(|b| b.grant.as_ref())
                .or(grant.as_ref());
            if pasting != manifest.is_some()
                || pasting && !settings.paste
                || manifest.is_some_and(|g| !g.matches(m))
                || grant.is_some() && self.batches.contains_key(key)
            {
                return Err("not_allowed");
            }
            let count = m["count"]
                .as_u64()
                .filter(|n| (1..=MAX_FILES as u64).contains(n))
                .ok_or("bad_message")? as usize;
            if !self.batches.contains_key(key) && self.batches.len() >= MAX_BATCHES {
                return Err("busy");
            }
            let b = self.batches.entry(key.to_owned()).or_insert_with(|| {
                let kept = if pasting {
                    None
                } else {
                    identifier(&m["cont"])
                        .and_then(|id| self.kept.iter().position(|(k, _)| k == id))
                        .and_then(|i| self.kept.remove(i))
                };
                let (cont, tree) = kept.map(|(id, tree)| (Some(id), tree)).unwrap_or_default();
                Batch {
                    grant,
                    cont,
                    count,
                    indices: HashSet::new(),
                    finished: 0,
                    saved: 0,
                    last_step: Instant::now(),
                    last_id: None,
                    tree,
                }
            });
            let index = match m.get("index") {
                Some(v) => v
                    .as_u64()
                    .filter(|&n| n < count as u64)
                    .ok_or("bad_message")? as usize,
                None => b.indices.len(),
            };
            if count != b.count || b.indices.len() == count || !b.indices.insert(index) {
                return Err("bad_message");
            }
        }
        if self.root.is_none() {
            self.root = Some(paths::root(&settings.directory).map_err(|_| "not_allowed")?);
        }
        Ok(File {
            batch: batch.map(str::to_owned),
            can_hold: m["drop"] == "send" && m["hold"] == 1,
            held: false,
            rel,
            size,
            bytes: 0,
            progress: Instant::now(),
            writing: None,
        })
    }

    pub fn hold(&mut self, m: &Value, output: &Output) {
        let (Some(id), Some(on)) = (identifier(&m["id"]), m["on"].as_bool()) else {
            return;
        };
        let Some(file) = self.files.get_mut(id) else {
            return;
        };
        if !file.can_hold || file.held == on {
            return;
        }
        file.held = on;
        let now = Instant::now();
        self.activity = Some(now);
        if let Some(w) = &mut file.writing {
            w.touched = now;
        }
        output.status(if on {
            "对方已暂停发送"
        } else {
            "对方已继续发送"
        });
    }

    fn begin(&mut self, id: &str, file: &File) -> anyhow::Result<Writing> {
        if self.reserved.len() >= MAX_OPEN {
            anyhow::bail!("并行接收的文件过多");
        }
        let mut single = paths::Tree::default();
        let tree = match &file.batch {
            Some(key) => &mut self.batches.get_mut(key).unwrap().tree,
            None => &mut single,
        };
        let target = tree.target(self.root.as_ref().unwrap(), &file.rel, &self.reserved)?;
        let sink = Incoming::start(id.to_owned(), file.size, target.clone())?;
        self.reserved.insert(target.clone());
        Ok(Writing {
            target,
            sink,
            touched: Instant::now(),
        })
    }

    pub fn data(&mut self, message: Value, output: &mut Output) {
        let Some(id) = identifier(&message["id"]) else {
            return;
        };
        let Some((id, mut file)) = self.files.remove_entry(id) else {
            return;
        };
        // In-order v1 transport: a peer must release the hold before data.
        if file.held {
            if let Some(w) = file.writing.take() {
                self.reserved.remove(&w.target);
            }
            self.fail(&id, &file, "暂停期间收到文件数据", output);
            return;
        }
        let writing = match file.writing.take() {
            Some(w) => w,
            None => match self.begin(&id, &file) {
                Ok(w) => {
                    output.progress(&file.rel.to_string_lossy(), true, 0, file.size);
                    w
                }
                Err(_) => {
                    self.fail(&id, &file, "无法创建接收文件", output);
                    return;
                }
            },
        };
        let Writing { target, sink, .. } = writing;
        let mut bytes = 0;
        let result = serde_json::from_value::<Frame>(message)
            .ok()
            .and_then(|frame| {
                match &frame {
                    Frame::Chunk { data, .. } => bytes = crate::decoded_len(data),
                    Frame::End { .. } => paths::check_parent(self.root.as_ref()?, &target).ok()?,
                }
                sink.receive(frame).ok()
            });
        let now = Instant::now();
        self.activity = Some(now);
        match result {
            Some(Some(sink)) => {
                file.bytes += bytes;
                if file.progress.elapsed() >= Duration::from_millis(100) || file.bytes == file.size
                {
                    output.progress(&file.rel.to_string_lossy(), true, file.bytes, file.size);
                    file.progress = now;
                }
                file.writing = Some(Writing {
                    target,
                    sink,
                    touched: now,
                });
                self.files.insert(id, file);
            }
            Some(None) => {
                self.reserved.remove(&target);
                output.push(json!({"t":"file.done","id":id,"ok":true}));
                output.completed.push_back(target);
                self.step(&id, file.batch.as_deref(), true, output);
            }
            None => {
                self.reserved.remove(&target);
                self.fail(&id, &file, "文件校验或保存失败", output);
            }
        }
    }

    fn fail(&mut self, id: &str, file: &File, reason: &str, output: &mut Output) {
        output.push(json!({"t":"file.done","id":id,"ok":false,"error":reason}));
        output.status(format!("{reason}：{}", file.rel.display()));
        self.step(id, file.batch.as_deref(), false, output);
    }

    fn step(&mut self, id: &str, batch: Option<&str>, ok: bool, output: &mut Output) {
        let Some(key) = batch else { return };
        let Some(b) = self.batches.get_mut(key) else {
            return;
        };
        b.finished += 1;
        b.last_step = Instant::now();
        b.last_id = Some(id.to_owned());
        if ok {
            b.saved += 1;
        }
        if b.finished == b.count {
            let b = self.batches.remove(key).unwrap();
            b.report(key, output);
            if b.saved < b.count {
                b.tree.cleanup(self.root.as_ref().unwrap());
            }
        }
    }

    fn remove(&mut self, id: &str) -> Option<String> {
        let file = self.files.remove(id)?;
        if let Some(w) = file.writing {
            self.reserved.remove(&w.target);
        }
        file.batch
    }

    fn remember_stop(&mut self, key: &str) {
        if self.stopped.len() == MAX_BATCHES {
            self.stopped.pop_front();
        }
        self.stopped.push_back(key.to_owned());
    }

    fn stop_batch(&mut self, key: &str, stop: Stop, output: &mut Output) {
        let Some(mut b) = self.batches.remove(key) else {
            return;
        };
        let report = matches!(stop, Stop::Local);
        self.remember_stop(key);
        let ids: HashSet<_> = self
            .files
            .iter()
            .filter(|(_, f)| f.batch.as_deref() == Some(key))
            .map(|(id, _)| id.clone())
            .collect();
        output
            .wire
            .retain(|m| m["t"] != "file.accept" || !ids.contains(m["id"].as_str().unwrap_or("")));
        for id in ids {
            self.remove(&id);
            if report {
                output.push(json!({"t":"file.cancel", "id":id}));
            }
        }
        if report {
            b.report(key, output);
        }
        if let Some(root) = &self.root {
            if matches!(stop, Stop::Pause) && b.grant.is_none() {
                b.tree.suspend(root);
                if b.tree.dir_count() > 0 {
                    let first = b.cont.unwrap_or_else(|| key.to_owned());
                    self.kept.push_back((first, b.tree));
                    while self.kept.len() > MAX_BATCHES
                        || self
                            .kept
                            .iter()
                            .map(|(_, tree)| tree.dir_count())
                            .sum::<usize>()
                            > MAX_FILES
                    {
                        self.kept.pop_front();
                    }
                }
            } else {
                b.tree.cleanup(root);
            }
        }
    }

    pub fn revoke_paste(&mut self, id: Option<&str>, output: &mut Output) {
        let keys: Vec<_> = self
            .batches
            .iter()
            .filter(|(key, b)| b.grant.is_some() && id.is_none_or(|id| *key == id))
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            self.stop_batch(&key, Stop::Local, output);
            output.status("已停止接收剪贴板文件");
        }
    }

    pub fn abort(&mut self, m: &Value, output: &mut Output) {
        let Some(id) = identifier(&m["id"]) else {
            return;
        };
        // A local cancel can cross the last file.done between two offers.
        // Unlike a v1 per-file read error, stop explicitly ends the batch.
        if m["stop"] == true
            && let Some(key) = identifier(&m["batch"])
            && (self.files.get(id).and_then(|f| f.batch.as_deref()) == Some(key)
                || self.batches.get(key).and_then(|b| b.last_id.as_deref()) == Some(id))
        {
            self.stop_batch(key, Stop::Peer, output);
            output.status("对方已取消发送");
            return;
        }
        if !self.files.contains_key(id) {
            return;
        }
        output
            .wire
            .retain(|msg| msg["t"] != "file.accept" || msg["id"] != id);
        let batch = self.remove(id);
        if let Some(key) = batch.as_deref().filter(|_| m["pause"] == true) {
            self.stop_batch(key, Stop::Pause, output);
            output.status("对方已暂停发送");
        } else {
            self.step(id, batch.as_deref(), false, output);
            output.status("对方已取消发送");
        }
    }

    pub fn cancel(&mut self, output: &mut Output) {
        output.wire.retain(|m| m["t"] != "file.accept");
        for id in self.files.keys() {
            output.push(json!({"t":"file.cancel", "id":id}));
        }
        let mut previous = std::mem::take(self);
        self.stopped = std::mem::take(&mut previous.stopped);
        for (key, b) in &previous.batches {
            self.remember_stop(key);
            b.report(key, output);
        }
        if !previous.files.is_empty() || !previous.batches.is_empty() {
            output.status("已停止文件接收");
        }
    }

    pub fn expire(&mut self, output: &mut Output) {
        // Pending Mac offers can wait behind a large file for hours. Apply
        // individual deadlines only once the first chunk has arrived.
        if self.files.is_empty() && self.batches.is_empty() {
            return;
        }
        let idle = self.activity.is_some_and(|at| at.elapsed() >= IDLE);
        let mut batches = HashSet::new();
        for (key, b) in &self.batches {
            if b.indices.len() == b.finished && b.last_step.elapsed() >= IDLE {
                batches.insert(key.clone());
            }
        }
        let expired: Vec<_> = self
            .files
            .iter()
            .filter(|(_, f)| {
                !f.held
                    && (idle
                        || f.writing
                            .as_ref()
                            .is_some_and(|w| w.touched.elapsed() >= IDLE))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            if let Some(key) = &self.files[&id].batch {
                batches.insert(key.clone());
            } else {
                self.remove(&id);
                output.push(json!({"t":"file.cancel", "id":id}));
                output.status("文件接收超时");
            }
        }
        for key in batches {
            self.stop_batch(&key, Stop::Local, output);
            output.status("文件接收超时");
        }
    }
}
