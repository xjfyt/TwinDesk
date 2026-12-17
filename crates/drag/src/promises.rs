//! NSFilePromiseProvider supplies the final URL, possibly renamed by Finder.
//! Publish each top-level item atomically, never merge into an existing tree.
use crate::{Ports, manifest::Manifest};
use anyhow::{Context, Result, ensure};
use rustix::fs::{CWD, Mode, OFlags, RenameFlags, open, renameat_with};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};
use tempfile::TempDir;
pub use twindesk_core::transfer::Incoming as Writer;

pub fn private_dir(parent: &Path) -> Result<TempDir> {
    tempfile::Builder::new()
        .prefix(".twindesk-drag-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)
        .context("无法创建拖放暂存目录")
}

struct Promise {
    source: PathBuf,
    destination: Option<Destination>,
    remaining: usize,
    written: bool,
}

pub struct Native {
    promises: Vec<Promise>,
    owners: Vec<usize>,
    ready: VecDeque<usize>,
    copying: Option<CopyTree>,
    written: usize,
}

impl Native {
    pub fn new(root: &Path, manifest: &Manifest) -> Result<Self> {
        let mut names = HashMap::new();
        let mut promises: Vec<_> = manifest
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                names.insert(item.name.as_str(), i);
                Promise {
                    source: root.join(&item.name),
                    destination: None,
                    remaining: 0,
                    written: false,
                }
            })
            .collect();
        let mut owners = Vec::new();
        for file in &manifest.list {
            let top = file.rel.split('/').next().context("文件路径为空")?;
            let index = *names.get(top).context("文件没有对应的拖放项目")?;
            promises[index].remaining += 1;
            owners.push(index);
        }
        Ok(Self {
            promises,
            owners,
            ready: VecDeque::new(),
            copying: None,
            written: 0,
        })
    }

    pub fn start(&self, tag: &str, manifest: &Manifest, root: &Path) -> Result<Value> {
        for dir in &manifest.dirs {
            fs::create_dir(root.join(dir)).context("无法创建拖放文件夹，请检查名称冲突")?;
        }
        Ok(json!({"cmd":"dragStart", "drag":tag, "items":manifest.items}))
    }

    pub fn writer(root: &Path, m: &Manifest, i: usize, id: String) -> Result<Writer> {
        let file = &m.list[i];
        Writer::start(id, file.size, root.join(&file.rel)).context("无法暂存拖放文件")
    }

    pub fn verified(&mut self, i: usize, _tag: &str, _ports: &Ports) -> Result<()> {
        let index = self.owners[i];
        let p = &mut self.promises[index];
        p.remaining -= 1;
        if p.remaining == 0 && p.destination.is_some() {
            self.ready.push_back(index);
        }
        Ok(())
    }

    pub fn request(&mut self, msg: &Value) -> Result<()> {
        let index = msg["index"].as_u64().context("拖放项目编号无效")? as usize;
        let p = self.promises.get_mut(index).context("拖放项目不存在")?;
        ensure!(p.destination.is_none() && !p.written, "重复的文件写入请求");
        let path = Path::new(msg["path"].as_str().context("拖放目标为空")?);
        p.destination = Some(Destination::new(path)?);
        if p.remaining == 0 {
            self.ready.push_back(index);
        }
        Ok(())
    }

    pub fn busy(&self) -> bool {
        !self.ready.is_empty()
    }

    pub fn done(&self) -> bool {
        self.written == self.promises.len()
    }

    pub fn delivered(&self, file: usize) -> bool {
        self.promises[self.owners[file]].written
    }

    pub fn step(&mut self, tag: &str, ports: &Ports) -> Result<()> {
        let Some(&index) = self.ready.front() else {
            return Ok(());
        };
        let p = &mut self.promises[index];
        let dest = p.destination.as_ref().context("拖放目标为空")?;
        if let Some(copy) = &mut self.copying {
            if !copy.step().context("跨卷复制拖放文件失败")? {
                return Ok(());
            }
            dest.publish(&copy.root).context("目标已存在或无法写入")?;
            self.copying = None;
        } else {
            match dest.publish(&p.source) {
                Err(rustix::io::Errno::XDEV) => {
                    self.copying = Some(CopyTree::new(&p.source, &dest.parent)?);
                    return Ok(());
                }
                result => result.context("目标已存在或无法写入")?,
            }
        }
        ports.helper(json!({"cmd":"dragWritten", "drag":tag, "index":index}))?;
        self.ready.pop_front();
        self.written += 1;
        p.written = true;
        Ok(())
    }

    pub fn abort(&self, tag: &str, ports: &Ports) {
        for (index, p) in self.promises.iter().enumerate() {
            if p.destination.is_some()
                && !p.written
                && ports
                    .helper(json!({"cmd":"dragWritten", "drag":tag, "index":index,
                                       "error":"文件拖放未完成"}))
                    .is_err()
            {
                break;
            }
        }
    }
}

// The promise can precede its bytes by minutes. Bind the final rename to
// the folder Finder selected, even if a path component has been replaced.
struct Destination {
    parent: PathBuf,
    name: std::ffi::OsString,
    device: u64,
    inode: u64,
}

impl Destination {
    fn new(path: &Path) -> Result<Self> {
        ensure!(
            path.is_absolute() && !path.components().any(|part| part == Component::ParentDir),
            "拖放目标路径无效"
        );
        let name = path.file_name().context("拖放目标名称无效")?.to_owned();
        let parent = path
            .parent()
            .context("拖放目标目录无效")?
            .canonicalize()
            .context("无法打开拖放目标目录")?;
        let meta = parent.symlink_metadata().context("无法识别拖放目标目录")?;
        ensure!(meta.is_dir(), "拖放目标不是目录");
        Ok(Self {
            parent,
            name,
            device: meta.dev(),
            inode: meta.ino(),
        })
    }

    fn publish(&self, source: &Path) -> rustix::io::Result<()> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let dir = open(&self.parent, flags, Mode::empty())?;
        let meta = rustix::fs::fstat(&dir)?;
        if meta.st_dev as u64 != self.device || meta.st_ino as u64 != self.inode {
            return Err(rustix::io::Errno::NOTDIR);
        }
        renameat_with(CWD, source, dir, &self.name, RenameFlags::NOREPLACE)
    }
}

/// A different volume needs its own private staging directory. Do bounded
/// work per turn so cancel/disconnect can still interrupt a large copy.
struct CopyTree {
    active: Option<(File, File)>,
    todo: Vec<(PathBuf, PathBuf)>,
    root: PathBuf,
    buffer: Vec<u8>,
    _temp: TempDir,
}

impl CopyTree {
    fn new(source: &Path, parent: &Path) -> Result<Self> {
        let temp = private_dir(parent)?;
        let root = temp.path().join("item");
        Ok(Self {
            active: None,
            todo: vec![(source.into(), root.clone())],
            root,
            buffer: vec![0; 256 * 1024],
            _temp: temp,
        })
    }

    fn step(&mut self) -> Result<bool> {
        if let Some((from, to)) = &mut self.active {
            let n = from.read(&mut self.buffer)?;
            if n == 0 {
                to.sync_all()?;
                self.active = None;
            } else {
                to.write_all(&self.buffer[..n])?;
            }
        } else if let Some((source, dest)) = self.todo.pop() {
            let meta = source.symlink_metadata()?;
            if meta.is_dir() {
                fs::create_dir(&dest)?;
                for child in source.read_dir()? {
                    let child = child?;
                    self.todo.push((child.path(), dest.join(child.file_name())));
                }
            } else {
                ensure!(meta.is_file(), "暂存项目类型无效");
                self.active = Some((File::open(source)?, File::create_new(dest)?));
            }
        }
        Ok(self.active.is_none() && self.todo.is_empty())
    }
}
