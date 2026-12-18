use super::*;
use anyhow::Context;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Metadata},
    io::{BufReader, BufWriter, ErrorKind, Read},
    thread,
    time::SystemTime,
};
use tempfile::NamedTempFile;

// The wire limit is 128 KiB per message. Names cannot contain JSON escape
// characters; 96 entries of this size, including hashes, fit a single page.
pub(super) fn valid(path: &str) -> bool {
    path.len() <= 768
        && paths::relative(path).is_some()
        && path.split('/').all(|part| {
            !part.starts_with('.')
                && part.len() <= 255
                && !part.contains([
                    '\u{202a}', '\u{202b}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}',
                    '\u{2068}', '\u{2069}',
                ])
        })
}

pub(super) fn valid_entry(e: &Entry, sync: bool) -> bool {
    valid(&e.path)
        && e.size <= MAX_FILE
        && if e.dir {
            e.size == 0 && e.hash.is_empty() && !e.changed && !e.removed
        } else if sync {
            e.hash.len() == 64 && e.hash.bytes().all(|b| b.is_ascii_hexdigit())
        } else {
            e.hash.is_empty()
        }
}

/// Count implied parents too: a list of many deep leaves must not create
/// more entries than a subsequent local scan is permitted to traverse.
pub(super) fn validate_tree(items: &BTreeMap<String, Entry>, limit: usize) -> Result<()> {
    let mut names = std::collections::HashSet::new();
    for item in items.values().filter(|e| !e.removed) {
        let mut path = item.path.as_str();
        while names.insert(path) {
            ensure!(names.len() <= 2 * limit, "对方目录层级或数量超过限制");
            let Some((parent, _)) = path.rsplit_once('/') else {
                break;
            };
            ensure!(items.get(parent).is_none_or(|e| e.removed), "同步路径冲突");
            path = parent;
        }
    }
    Ok(())
}

pub(super) fn ensure_folder(root: &Path, path: &str) -> Result<()> {
    ensure!(valid(path), "无效的目录名");
    paths::check_root(root)?;
    let mut dir = root.to_owned();
    for part in path.split('/') {
        dir.push(part);
        paths::check_parent(root, &dir)?;
        match fs::create_dir(&dir) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
        paths::check_root(&dir)?;
    }
    Ok(())
}

#[cfg(unix)]
fn single(file: &File) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata()?.nlink() == 1)
}

#[cfg(windows)]
fn single(file: &File) -> Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` keeps its handle alive and info is a writable structure.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(info.nNumberOfLinks == 1)
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Stamp {
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl Stamp {
    fn of(meta: &Metadata) -> Result<Self> {
        Ok(Self {
            size: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            identity: {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
            },
        })
    }
}

#[derive(Clone)]
pub(super) struct Item {
    pub entry: Entry,
    stamp: Stamp,
    // Local only. A maximum-sized file has 2048 full block hashes.
    pub blocks: Arc<Vec<[u8; 32]>>,
}

impl Item {
    /// Never unlink a peer-named file. Move a verified local entry under an
    /// exclusively created recovery directory on the same filesystem.
    pub fn archive(&self, root: &Path) -> Result<()> {
        self.open(root)?;
        let dest = self.archive_target(root)?;
        self.open(root)?;
        fs::rename(root.join(&self.entry.path), dest).context("无法将原文件移入恢复目录")
    }

    pub fn archive_target(&self, root: &Path) -> Result<PathBuf> {
        paths::check_root(root)?;
        let recovery = root.join(".twindesk-recovery");
        match fs::create_dir(&recovery) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
        paths::check_root(&recovery)?;
        let mut dest = recovery.join(token());
        fs::create_dir(&dest)?;
        let rel = paths::relative(&self.entry.path).ok_or_else(|| anyhow!("无效文件名"))?;
        for part in rel.parent().unwrap() {
            dest.push(part);
            paths::check_parent(root, &dest)?;
            fs::create_dir(&dest)?;
        }
        dest.push(rel.file_name().unwrap());
        paths::check_parent(root, &dest)?;
        ensure!(matches!(dest.symlink_metadata(), Err(e) if e.kind()==ErrorKind::NotFound));
        Ok(dest)
    }

    pub fn open(&self, root: &Path) -> Result<File> {
        let path = root.join(&self.entry.path);
        paths::check_parent(root, &path)?;
        ensure!(!self.entry.dir, "不是普通文件");
        let file = paths::open_source(&path, self.entry.size)?;
        ensure!(
            single(&file)? && Stamp::of(&file.metadata()?)? == self.stamp,
            "文件已更改"
        );
        Ok(file)
    }
}

pub(super) type Catalog = BTreeMap<String, Item>;

/// A local-only archive selection. No version, path or restore request
/// travels on the session wire. Bind each selection to its original grant.
#[derive(Clone)]
pub struct Version {
    pub path: String,
    pub bytes: u64,
    pub archived: SystemTime,
    grant: String,
    directory: PathBuf,
    item: Item,
}

impl Settings {
    /// Read immutable snapshots on demand, never during a normal sync scan.
    pub fn versions(&self) -> Result<Vec<Version>> {
        let root = self
            .sync
            .as_deref()
            .ok_or_else(|| anyhow!("请先选择同步目录"))?;
        paths::check_root(root)?;
        let recovery = root.join(".twindesk-recovery");
        if !recovery.try_exists()? {
            return Ok(Vec::new());
        }
        paths::check_root(&recovery)?;
        let mut versions = Vec::new();
        let mut visited = 0;
        for slot in fs::read_dir(&recovery)? {
            visited += 1;
            ensure!(
                visited <= MAX_ENTRIES * 8,
                "归档记录过多，请在恢复目录中整理"
            );
            let slot = slot?;
            if !slot.file_name().to_str().is_some_and(valid_id) {
                continue;
            }
            let directory = slot.path();
            let meta = directory.symlink_metadata()?;
            if !meta.is_dir() || paths::linked(&meta) {
                continue;
            }
            paths::check_root(&directory)?;
            let archived = meta.created().or_else(|_| meta.modified())?;
            let mut pending = vec![String::new()];
            while let Some(prefix) = pending.pop() {
                let dir = directory.join(&prefix);
                paths::check_parent(&directory, &dir.join("child"))?;
                for child in fs::read_dir(dir)? {
                    visited += 1;
                    ensure!(
                        visited <= MAX_ENTRIES * 8,
                        "归档记录过多，请在恢复目录中整理"
                    );
                    let child = child?;
                    let Some(name) = child.file_name().to_str().map(str::to_owned) else {
                        continue;
                    };
                    let path = if prefix.is_empty() {
                        name
                    } else {
                        format!("{prefix}/{name}")
                    };
                    if !valid(&path) {
                        continue;
                    }
                    let meta = child.metadata()?;
                    if paths::linked(&meta) {
                        continue;
                    }
                    if meta.is_dir() {
                        pending.push(path);
                    } else if meta.is_file() && meta.len() <= MAX_FILE {
                        let item = Item {
                            entry: Entry {
                                path: path.clone(),
                                dir: false,
                                size: meta.len(),
                                hash: String::new(),
                                changed: false,
                                removed: false,
                            },
                            stamp: Stamp::of(&meta)?,
                            blocks: Arc::default(),
                        };
                        if item.open(&directory).is_err() {
                            continue;
                        }
                        versions.push(Version {
                            grant: self.sync_id.clone(),
                            directory: directory.clone(),
                            path,
                            archived,
                            bytes: meta.len(),
                            item,
                        });
                    }
                }
            }
        }
        versions.sort_by_key(|v| std::cmp::Reverse(v.archived));
        Ok(versions)
    }
}

impl Version {
    /// Never overwrite an edit, delete an archive, or follow a replaced
    /// parent. A collision restores under a distinct sibling name.
    pub fn restore_copy(&self, settings: &Settings) -> Result<PathBuf> {
        let root = settings
            .sync
            .as_deref()
            .ok_or_else(|| anyhow!("同步目录已改变"))?;
        ensure!(
            settings.sync_id == self.grant
                && self.directory.parent() == Some(&root.join(".twindesk-recovery")),
            "归档选择已过期"
        );
        paths::check_root(root)?;
        paths::check_parent(root, &self.directory)?;
        let mut input = self.item.open(&self.directory)?;
        let mut temp = NamedTempFile::new_in(root)?;
        let bytes = std::io::copy(
            &mut input.by_ref().take(self.item.entry.size + 1),
            &mut temp,
        )?;
        ensure!(bytes == self.item.entry.size, "归档文件已改变");
        temp.as_file().sync_all()?;
        self.item.open(&self.directory)?;
        let rel = paths::relative(&self.item.entry.path).ok_or_else(|| anyhow!("无效归档名称"))?;
        let mut parent = root.to_owned();
        for part in rel.parent().unwrap() {
            parent.push(part);
            paths::check_parent(root, &parent)?;
            match fs::create_dir(&parent) {
                Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e.into()),
                _ => {}
            }
            paths::check_root(&parent)?;
        }
        let name = Path::new(rel.file_name().unwrap());
        let target = paths::Tree::default().target(&parent, name, &Default::default())?;
        paths::check_parent(root, &target)?;
        temp.persist_noclobber(&target)?;
        Ok(target)
    }
}

/// Hash outside the router and check cancellation at each I/O boundary.
/// A failed walk never publishes a partial inventory.
pub(super) struct Scan {
    rx: Option<Receiver<Result<Catalog>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Scan {
    pub fn start(
        root: PathBuf,
        sync: Option<SyncCaps>,
        cache: Option<Arc<Catalog>>,
    ) -> Result<Self> {
        let (tx, rx) = flume::bounded(1);
        let handle = thread::Builder::new()
            .name("folder-inventory".into())
            .spawn(move || {
                let result = walk(&root, sync, cache.as_deref(), || !tx.is_disconnected());
                let _ = tx.try_send(result);
            })?;
        Ok(Self {
            rx: Some(rx),
            handle: Some(handle),
        })
    }

    pub fn poll(&self) -> Option<Result<Catalog>> {
        match self.rx.as_ref()?.try_recv() {
            Ok(result) => Some(result),
            Err(flume::TryRecvError::Disconnected) => Some(Err(anyhow!("目录扫描中止"))),
            Err(_) => None,
        }
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.rx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn walk(
    root: &Path,
    caps: Option<SyncCaps>,
    cache: Option<&Catalog>,
    active: impl Fn() -> bool,
) -> Result<Catalog> {
    let sync = caps.is_some();
    let limit = caps.unwrap_or_default().limit();
    let mut catalog = Catalog::new();
    let mut stack = vec![String::new()];
    let mut seen = 0;
    let mut total = 0;
    let mut buf = vec![0; transfer::REGION];
    while let Some(prefix) = stack.pop() {
        let dir = root.join(&prefix);
        paths::check_parent(root, &dir.join("child"))?;
        let mut children = fs::read_dir(&dir).context("无法读取所选目录")?.peekable();
        if !prefix.is_empty() && caps.is_some_and(|c| c.empty_dirs) && children.peek().is_none() {
            ensure!(catalog.len() < limit, "目录超过 {limit} 项");
            catalog.insert(
                prefix.clone(),
                Item {
                    entry: Entry {
                        path: prefix,
                        dir: true,
                        size: 0,
                        hash: String::new(),
                        changed: false,
                        removed: false,
                    },
                    stamp: Stamp::of(&dir.symlink_metadata()?)?,
                    blocks: Arc::default(),
                },
            );
            continue;
        }
        for child in children {
            ensure!(active(), "扫描已取消");
            seen += 1;
            ensure!(seen <= limit * 2, "目录项过多，请选择较小的目录");
            let child = child?;
            let Some(name) = child.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let path = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if !valid(&path) {
                continue;
            }
            let meta = child.metadata()?;
            if paths::linked(&meta) || !(meta.is_dir() || meta.is_file()) {
                continue;
            }
            let dir = meta.is_dir();
            let size = if dir { 0 } else { meta.len() };
            if dir {
                stack.push(path.clone());
                if sync {
                    continue;
                }
            }
            ensure!(size <= MAX_FILE, "目录含超过 1 GiB 的文件");
            ensure!(catalog.len() < limit, "目录超过 {limit} 项");
            let mut item = Item {
                entry: Entry {
                    path: path.clone(),
                    dir,
                    size,
                    hash: String::new(),
                    changed: false,
                    removed: false,
                },
                stamp: Stamp::of(&meta)?,
                blocks: Arc::default(),
            };
            if !dir {
                let target = root.join(&path);
                paths::check_parent(root, &target)?;
                let mut file = paths::open_source(&target, size)?;
                if !single(&file)? {
                    continue;
                }
                if sync {
                    total += size;
                    ensure!(total <= MAX_TREE, "同步目录超过 4 GiB");
                    if let Some(old) = cache.and_then(|items| items.get(&path))
                        && !old.entry.dir
                        && old.stamp == item.stamp
                    {
                        item.entry.hash.clone_from(&old.entry.hash);
                        item.blocks = old.blocks.clone();
                        catalog.insert(path, item);
                        continue;
                    }
                    let mut hash = Sha256::new();
                    let mut blocks = Vec::new();
                    let mut remaining = size;
                    while remaining > 0 {
                        ensure!(active(), "扫描已取消");
                        let n = remaining.min(buf.len() as u64) as usize;
                        file.read_exact(&mut buf[..n])?;
                        hash.update(&buf[..n]);
                        if n == transfer::REGION {
                            blocks.push(Sha256::digest(&buf[..n]).into());
                        }
                        remaining -= n as u64;
                    }
                    ensure!(
                        Stamp::of(&file.metadata()?)? == item.stamp,
                        "扫描时文件发生变化"
                    );
                    item.entry.hash = format!("{:x}", hash.finalize());
                    item.blocks = Arc::new(blocks);
                }
            }
            catalog.insert(path, item);
        }
    }
    Ok(catalog)
}

/// Local history only. A new selection on either side invalidates the base.
/// An absent or damaged index means "both changed", never "overwrite".
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Index {
    remote: String,
    hashes: BTreeMap<String, String>,
    #[serde(skip)]
    path: PathBuf,
    #[serde(skip)]
    dirty: Option<Instant>,
    #[serde(skip)]
    changes: usize,
}

impl Index {
    /// A skipped link, inaccessible path, or partially scanned directory
    /// must never be interpreted as a deletion.
    pub fn removals(&self, items: &Catalog, limit: usize) -> BTreeMap<String, Entry> {
        let root = self.path.parent().unwrap();
        self.hashes
            .iter()
            .filter_map(|(path, hash)| {
                if items.contains_key(path) || !valid(path) {
                    return None;
                }
                let mut current = root.to_owned();
                for component in &paths::relative(path)? {
                    current.push(component);
                    match current.symlink_metadata() {
                        Ok(m) if !paths::linked(&m) && m.is_dir() => continue,
                        Err(e) if e.kind() == ErrorKind::NotFound => {
                            let entry = Entry {
                                path: path.clone(),
                                hash: hash.clone(),
                                size: 0,
                                dir: false,
                                changed: false,
                                removed: true,
                            };
                            return valid_entry(&entry, true).then(|| (path.clone(), entry));
                        }
                        _ => return None,
                    }
                }
                None
            })
            .take(limit.saturating_sub(items.len()))
            .collect()
    }

    pub fn forget(&mut self, path: &str) {
        if self.hashes.remove(path).is_some() {
            self.changed();
        }
    }

    pub fn open(root: &Path, local: &str, remote: &str) -> Result<Self> {
        ensure!(valid_id(local) && valid_id(remote), "请重新选择同步目录");
        paths::check_root(root)?;
        let path = root.join(format!(".twindesk-{local}.json"));
        let old = match path.symlink_metadata() {
            Ok(meta) => {
                ensure!(meta.len() <= 8 * 1024 * 1024, "同步索引过大");
                let file = paths::open_source(&path, meta.len())?;
                ensure!(single(&file)?, "同步索引不是独立文件");
                let reader = BufReader::with_capacity(64 * 1024, file.take(meta.len()));
                serde_json::from_reader::<_, Self>(reader).ok()
            }
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let hashes = old
            .filter(|i| i.remote == remote && i.hashes.len() <= MAX_SYNC)
            .map(|i| i.hashes)
            .unwrap_or_default();
        Ok(Self {
            remote: remote.to_owned(),
            hashes,
            path,
            dirty: None,
            changes: 0,
        })
    }

    pub fn matches(&self, entry: &Entry) -> bool {
        self.hashes.get(&entry.path) == Some(&entry.hash)
    }

    pub fn record(&mut self, entry: &Entry) {
        if !self.matches(entry) {
            if self.hashes.len() >= MAX_SYNC && !self.hashes.contains_key(&entry.path) {
                self.hashes.pop_first();
            }
            self.hashes.insert(entry.path.clone(), entry.hash.clone());
            self.changed();
        }
    }

    fn changed(&mut self) {
        self.dirty.get_or_insert_with(Instant::now);
        self.changes += 1;
    }

    pub fn flush_due(&mut self) -> Result<()> {
        if self.changes >= 32
            || self
                .dirty
                .is_some_and(|at| at.elapsed() >= Duration::from_secs(1))
        {
            self.flush()?;
        }
        Ok(())
    }

    pub fn flush(&mut self) -> Result<()> {
        if self.dirty.is_some() {
            let root = self.path.parent().unwrap();
            paths::check_root(root)?;
            let tmp = NamedTempFile::new_in(root)?;
            {
                let mut writer = BufWriter::with_capacity(64 * 1024, &tmp);
                serde_json::to_writer(&mut writer, self)?;
                std::io::Write::flush(&mut writer)?;
            }
            tmp.as_file().sync_all()?;
            paths::check_root(root)?;
            tmp.persist(&self.path).context("无法保存同步索引")?;
            self.dirty = None;
            self.changes = 0;
        }
        Ok(())
    }
}
