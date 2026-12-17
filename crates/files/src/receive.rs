use crate::{IDLE, MAX_FILES, MAX_SIZE, Output, Settings, identifier, paths};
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
    rel: PathBuf,
    size: u64,
    bytes: u64,
    progress: Instant,
    writing: Option<Writing>,
}

struct Batch {
    count: usize,
    indices: HashSet<usize>,
    finished: usize,
    saved: usize,
    tree: paths::Tree,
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
    pub fn offer(&mut self, m: &Value, settings: &Settings, output: &mut Output) {
        let Some(id) = identifier(&m["id"]) else {
            return;
        };
        if self.files.contains_key(id) {
            // Never let a second offer replace an existing sink.
            return;
        }
        let is_batch = m["drop"] == "send";
        let batch = is_batch.then(|| identifier(&m["batch"])).flatten();
        // Offers already in transit must not restart a cancelled Mac batch.
        if batch.is_some_and(|key| self.stopped.iter().any(|s| s == key)) {
            output.push(json!({"t":"file.refuse", "id":id, "why":"not_allowed"}));
            return;
        }
        let result = if self.files.len() + output.completed.len() >= MAX_FILES {
            Err("busy")
        } else {
            self.prepare(m, settings, is_batch, batch)
        };
        match result {
            Ok(file) => {
                self.files.insert(id.to_owned(), file);
                self.activity = Some(Instant::now());
                output.push(json!({"t":"file.accept", "id":id}));
            }
            Err(why) => {
                output.push(json!({"t":"file.refuse", "id":id, "why":why}));
                // The original Mac sender clears batch UI on files.done,
                // including when its first offer was refused.
                if let Some(key) = batch {
                    if self.batches.contains_key(key) {
                        self.stop_batch(key, true, output);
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
            let count = m["count"]
                .as_u64()
                .filter(|n| (1..=MAX_FILES as u64).contains(n))
                .ok_or("bad_message")? as usize;
            if !self.batches.contains_key(key) && self.batches.len() >= MAX_BATCHES {
                return Err("busy");
            }
            let b = self.batches.entry(key.to_owned()).or_insert_with(|| Batch {
                count,
                indices: HashSet::new(),
                finished: 0,
                saved: 0,
                tree: paths::Tree::default(),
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
            rel,
            size,
            bytes: 0,
            progress: Instant::now(),
            writing: None,
        })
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
                self.step(file.batch.as_deref(), true, output);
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
        self.step(file.batch.as_deref(), false, output);
    }

    fn step(&mut self, batch: Option<&str>, ok: bool, output: &mut Output) {
        let Some(key) = batch else { return };
        let Some(b) = self.batches.get_mut(key) else {
            return;
        };
        b.finished += 1;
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

    fn stop_batch(&mut self, key: &str, report: bool, output: &mut Output) {
        let Some(b) = self.batches.remove(key) else {
            return;
        };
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
            b.tree.cleanup(root);
        }
    }

    pub fn abort(&mut self, m: &Value, output: &mut Output) {
        let Some(id) = identifier(&m["id"]) else {
            return;
        };
        if !self.files.contains_key(id) {
            return;
        }
        output
            .wire
            .retain(|msg| msg["t"] != "file.accept" || msg["id"] != id);
        let batch = self.remove(id);
        if let Some(key) = batch.as_deref().filter(|_| m["pause"] == true) {
            self.stop_batch(key, false, output);
            output.status("对方已暂停发送");
        } else {
            self.step(batch.as_deref(), false, output);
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
        if self.activity.is_some_and(|at| at.elapsed() >= IDLE) {
            self.cancel(output);
            output.status("文件接收超时");
            return;
        }
        let expired: Vec<_> = self
            .files
            .iter()
            .filter(|(_, f)| {
                f.writing
                    .as_ref()
                    .is_some_and(|w| w.touched.elapsed() >= IDLE)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            let batch = self.remove(&id);
            output.push(json!({"t":"file.cancel", "id":id}));
            self.step(batch.as_deref(), false, output);
            output.status("文件接收超时");
        }
    }
}
