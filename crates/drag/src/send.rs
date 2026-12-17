use crate::manifest::{Entry, Item, MAX_BYTES, MAX_ENTRIES, Manifest, check_path};
use anyhow::{Context, Result, ensure};
use flume::{Receiver, Sender};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs::{self, File, Metadata},
    io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use twindesk_core::transfer;

fn link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Also skip junctions and other reparse points.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(unix)]
    {
        meta.is_symlink()
    }
}

#[cfg(unix)]
fn open(path: &Path) -> Result<File> {
    use rustix::fs::{Mode, OFlags, openat};
    // The peer can take its time accepting. A link substituted for any
    // component since enumeration must not redirect the eventual read.
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let mut dir = File::open("/")?;
    for part in path.parent().context("缺少文件目录")?.components() {
        if let std::path::Component::Normal(name) = part {
            dir = openat(&dir, name, flags | OFlags::DIRECTORY, Mode::empty())?.into();
        }
    }
    Ok(openat(
        dir,
        path.file_name().context("缺少文件名")?,
        flags,
        Mode::empty(),
    )?
    .into())
}

#[cfg(windows)]
fn open(path: &Path) -> Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    ensure!(path.canonicalize()? == path, "拖放文件路径已改变");
    let file = File::options()
        .read(true)
        .custom_flags(0x0020_0000)
        .open(path)?;
    ensure!(
        !link(&file.metadata()?) && path.canonicalize()? == path,
        "拖放文件路径已改变"
    );
    Ok(file)
}

type Output = Sender<Result<Value>>;

#[derive(Default)]
struct Plan {
    manifest: Manifest,
    sources: Vec<PathBuf>,
    bytes: u64,
}

impl Plan {
    fn walk(&mut self, path: PathBuf, rel: String, output: &Output) -> Result<()> {
        ensure!(!output.is_disconnected(), "拖放已取消");
        let meta = path.symlink_metadata().context("无法读取拖放项目")?;
        if link(&meta) || (!meta.is_dir() && !meta.is_file()) {
            ensure!(rel.contains('/'), "仅支持普通文件和文件夹");
            return Ok(());
        }
        check_path(&rel)?;
        let m = &mut self.manifest;
        ensure!(m.dirs.len() + m.list.len() < MAX_ENTRIES, "拖放项目过多");
        if meta.is_file() {
            let size = meta.len();
            ensure!(size <= MAX_BYTES - self.bytes, "拖放文件过大");
            self.bytes += size;
            self.sources.push(path);
            m.list.push(Entry { rel, size });
        } else {
            m.dirs.push(rel.clone());
            for child in fs::read_dir(path).context("无法打开拖放文件夹")? {
                let child = child.context("无法读取拖放文件夹")?;
                let name = child.file_name();
                if name != ".DS_Store" {
                    let name = name.to_str().context("无法识别文件名")?;
                    self.walk(child.path(), format!("{rel}/{name}"), output)?;
                }
            }
        }
        Ok(())
    }

    fn build(paths: Vec<PathBuf>, output: &Output) -> Result<Self> {
        ensure!(
            !paths.is_empty() && paths.len() <= MAX_ENTRIES,
            "拖放项目数量无效"
        );
        let mut plan = Self::default();
        for path in paths {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .context("无法识别文件名")?
                .to_owned();
            let meta = path.symlink_metadata().context("无法读取拖放项目")?;
            ensure!(path.is_absolute() && !link(&meta), "不支持相对路径或链接");
            let path = path
                .parent()
                .context("缺少文件目录")?
                .canonicalize()
                .context("无法解析拖放路径")?
                .join(&name);
            let before = plan.bytes;
            plan.walk(path, name.clone(), output)?;
            plan.manifest.items.push(Item {
                name,
                dir: meta.is_dir(),
                size: Some(plan.bytes - before),
            });
        }
        plan.manifest.validate()?;
        Ok(plan)
    }
}

fn produce(paths: Vec<PathBuf>, drag: &str, output: &Output, accepted: Receiver<()>) -> Result<()> {
    let plan = Plan::build(paths, output)?;
    let mut start = serde_json::to_value(&plan.manifest)?;
    start["t"] = json!("drag.start");
    start["drag"] = json!(drag);
    output
        .send(Ok(start))
        .map_err(|_| anyhow::anyhow!("拖放已取消"))?;
    let count = plan.sources.len();
    for (index, (path, entry)) in plan.sources.iter().zip(plan.manifest.list).enumerate() {
        let id = format!("drag-{drag}-{index}");
        let name = entry.rel.rsplit('/').next().context("缺少拖放文件名")?;
        let offer = json!({
            "t":"file.offer", "drop":"drag", "drag":drag, "id":id,
            "name":name, "rel":entry.rel, "size":entry.size, "index":index, "count":count
        });
        if output.send(Ok(offer)).is_err() || accepted.recv().is_err() {
            return Ok(());
        }
        let file = open(path).context("无法打开拖放文件")?;
        let meta = file.metadata().context("无法读取拖放文件信息")?;
        ensure!(meta.is_file() && meta.len() == entry.size, "拖放文件已改变");
        transfer::stream(file, &id, entry.size, |frame| {
            let value = serde_json::to_value(frame)?;
            output
                .send(Ok(value))
                .map_err(|_| io::Error::other("拖放已取消"))
        })
        .context("读取拖放文件失败，文件可能已改变")?;
        // file.done can be deferred until the entire tree has been dropped.
    }
    Ok(())
}

/// Only the connection worker writes the wire. Dropping this handle cancels
/// both an outstanding acceptance wait and a producer blocked on backpressure.
pub struct Sending {
    pub drag: String,
    pub output: Option<Receiver<Result<Value>>>,
    pub released: bool,
    pub announced: bool,
    pub current: Option<String>,
    accepted: Sender<()>,
    waiting: bool,
    offered: HashSet<String>,
    remaining: usize,
    last: Instant,
}

impl Sending {
    pub fn start(drag: String, paths: Vec<PathBuf>) -> Result<Self> {
        let task = drag.clone();
        let (tx, rx) = flume::bounded(2);
        let (accepted, ack) = flume::bounded(1);
        thread::Builder::new()
            .name("drag-stream".into())
            .spawn(move || {
                if let Err(e) = produce(paths, &task, &tx, ack) {
                    let _ = tx.send(Err(e));
                }
            })
            .context("无法启动拖放发送线程")?;
        Ok(Self {
            drag,
            output: Some(rx),
            accepted,
            waiting: false,
            released: false,
            announced: false,
            current: None,
            offered: HashSet::new(),
            remaining: 0,
            last: Instant::now(),
        })
    }

    pub fn send(&mut self, msg: Value, ports: &crate::Ports) -> Result<()> {
        self.last = Instant::now();
        match msg["t"].as_str() {
            Some("drag.start") => {
                self.announced = true;
                self.remaining = msg["files"].as_u64().unwrap_or_default() as usize;
            }
            Some("file.offer") => {
                self.current = msg["id"].as_str().map(String::from);
                if let Some(id) = &self.current {
                    self.offered.insert(id.clone());
                }
                self.waiting = true;
            }
            Some("file.end") => {
                ports.wire(msg)?;
                self.current = None;
                self.remaining -= 1;
                return Ok(());
            }
            _ => {}
        }
        ports.wire(msg)
    }

    pub fn reply(&mut self, msg: &Value) -> Result<()> {
        let Some(id) = msg["id"].as_str().filter(|id| self.offered.contains(*id)) else {
            return Ok(());
        };
        match msg["t"].as_str() {
            Some("file.accept") if self.waiting && self.current.as_deref() == Some(id) => {
                self.accepted.try_send(()).context("拖放发送线程已停止")?;
                self.waiting = false;
            }
            Some("file.done") => {
                ensure!(
                    msg["ok"] == true && self.current.as_deref() != Some(id),
                    "对方未能保存拖放文件"
                );
                self.offered.remove(id);
            }
            Some("file.refuse" | "file.cancel") => anyhow::bail!("对方拒绝或取消了文件拖放"),
            _ => return Ok(()),
        }
        self.last = Instant::now();
        Ok(())
    }

    pub fn complete(&self) -> bool {
        self.announced && self.remaining == 0
    }

    pub fn timed_out(&self) -> bool {
        self.last.elapsed() > Duration::from_secs(if self.waiting { 30 } else { 135 })
    }
}
