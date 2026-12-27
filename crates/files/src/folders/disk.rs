mod prune;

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
            e.size == 0
                && !e.changed
                && if e.removed {
                    sync && e
                        .hash
                        .split_once(':')
                        .is_some_and(|(a, b)| valid_id(a) && valid_id(b))
                } else {
                    e.hash.is_empty() || sync && valid_id(&e.hash)
                }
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
            ensure!(
                items.get(parent).is_none_or(|e| e.removed && !e.dir),
                "同步路径冲突"
            );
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Stamp {
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(windows)]
    identity: Option<(u32, u64, u64)>,
}

impl Stamp {
    fn of(meta: &Metadata) -> Result<Self> {
        Ok(Self {
            size: meta.len(),
            modified: meta.modified()?,
            #[cfg(windows)]
            identity: None,
            #[cfg(unix)]
            identity: {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
            },
        })
    }

    fn identifiable(&self) -> bool {
        #[cfg(windows)]
        {
            self.identity.is_some()
        }
        #[cfg(unix)]
        {
            self.identity.1 != 0
        }
    }
}

#[cfg(windows)]
fn directory_handle(path: &Path, deleting: bool) -> Result<(File, Stamp)> {
    checked_handle(path, deleting, true)
}

#[cfg(windows)]
fn checked_handle(path: &Path, deleting: bool, directory: bool) -> Result<(File, Stamp)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    };
    let file = File::options()
        .access_mode(FILE_READ_ATTRIBUTES | if deleting { DELETE } else { 0 })
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        !paths::linked(&meta)
            && if directory {
                meta.is_dir()
            } else {
                meta.is_file() && single(&file)?
            },
        "文件已更改"
    );
    let stamp = handle_stamp(&file)?;
    Ok((file, stamp))
}

#[cfg(windows)]
fn handle_stamp(file: &File) -> Result<Stamp> {
    use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let meta = file.metadata()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the open handle and output record are live throughout this call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let id = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    ensure!(id != 0 && meta.creation_time() != 0, "无法确认目录身份");
    let mut stamp = Stamp::of(&meta)?;
    stamp.identity = Some((info.dwVolumeSerialNumber, id, meta.creation_time()));
    Ok(stamp)
}

#[cfg(windows)]
fn remove_confirmed(root: &Path, rel: &str, stamp: &Stamp, directory: bool) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
    };
    let path = root.join(rel);
    let (handle, actual) = checked_handle(&path, true, directory)?;
    ensure!(&actual == stamp, "目录已变更");
    paths::check_parent(root, &path)?;
    let action = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: valid handle and matching record for FileDispositionInfo.
    // The kernel checks emptiness and removes the opened directory, not a
    // replacement subsequently placed at the same path.
    if unsafe {
        SetFileInformationByHandle(
            handle.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::from_ref(&action).cast(),
            size_of_val(&action) as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(unix)]
fn remove_confirmed(root: &Path, rel: &str, stamp: &Stamp, directory: bool) -> Result<()> {
    use libc::{O_CLOEXEC, O_DIRECTORY, O_NOFOLLOW, O_RDONLY};
    use std::{
        ffi::CString,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::fs::OpenOptionsExt,
        },
    };
    let flags = O_CLOEXEC | O_DIRECTORY | O_NOFOLLOW | O_RDONLY;
    let mut parent = File::options().read(true).custom_flags(flags).open(root)?;
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        let name = CString::new(part)?;
        let open = if !directory && parts.peek().is_none() {
            O_CLOEXEC | O_NOFOLLOW | O_RDONLY | libc::O_NONBLOCK
        } else {
            flags
        };
        // SAFETY: a single live component relative to an owned directory fd.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), open) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: openat returned a fresh descriptor, owned solely by child.
        let child = unsafe { File::from_raw_fd(fd) };
        if parts.peek().is_none() {
            let meta = child.metadata()?;
            let remove = if directory {
                libc::AT_REMOVEDIR
            } else {
                ensure!(meta.is_file() && single(&child)?, "归档文件已改变");
                0
            };
            ensure!(&Stamp::of(&meta)? == stamp, "文件已更改");
            // SAFETY: parent and name are valid and held until unlinkat returns.
            // No link traversal. AT_REMOVEDIR additionally requires an empty directory.
            if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), remove) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            return Ok(());
        }
        parent = child;
    }
    anyhow::bail!("无效目录")
}

#[derive(Clone)]
pub(super) struct Item {
    pub entry: Entry,
    stamp: Stamp,
    // Local only. A maximum-sized file has 2048 full block hashes.
    pub blocks: Arc<Vec<[u8; 32]>>,
}

impl Item {
    pub fn remove_empty(&self, root: &Path) -> Result<()> {
        let rel = &self.entry.path;
        ensure!(
            self.entry.dir && valid(rel) && self.stamp.identifiable(),
            "无法确认目录身份"
        );
        let path = root.join(rel);
        paths::check_parent(root, &path)?;
        paths::check_root(&path)?;
        ensure!(fs::read_dir(&path)?.next().is_none(), "目录不再为空");
        remove_confirmed(root, rel, &self.stamp, true)
    }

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
        let stamp = Stamp::of(&file.metadata()?)?;
        #[cfg(windows)]
        let stamp = if self.stamp.identifiable() {
            handle_stamp(&file)?
        } else {
            stamp
        };
        ensure!(single(&file)? && stamp == self.stamp, "文件已更改");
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
    single_path: bool,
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
        match recovery.symlink_metadata() {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
            Ok(_) => {}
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
            let (before, start) = (versions.len(), visited);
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
                        // Unix directory metadata includes the inode and link
                        // count. Defer opening each file until a local action.
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::MetadataExt;
                            if meta.nlink() != 1 {
                                continue;
                            }
                        }
                        #[cfg(windows)]
                        let item = {
                            let Ok(file) = item.open(&directory) else {
                                continue;
                            };
                            let mut item = item;
                            if let Ok(stamp) = handle_stamp(&file) {
                                item.stamp = stamp;
                            }
                            item
                        };
                        versions.push(Version {
                            grant: self.sync_id.clone(),
                            directory: directory.clone(),
                            single_path: false,
                            path,
                            archived,
                            bytes: meta.len(),
                            item,
                        });
                    }
                }
            }
            // Only suggest slots matching the one-file archive layout. Count
            // even the hidden or unsupported entries skipped by the browser.
            if let [version] = &mut versions[before..] {
                version.single_path = visited - start == version.path.split('/').count();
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
        self.copy_to(settings, None)
    }

    /// A local picker may export one version without publishing it in the
    /// synchronized folder. The archive supplies only the checked basename.
    pub fn export_copy(&self, settings: &Settings, destination: &Path) -> Result<PathBuf> {
        let dir = paths::paste_root(destination)?;
        for grant in [settings.directory(true), settings.directory(false)]
            .into_iter()
            .flatten()
        {
            let identity = root_id(grant);
            ensure!(
                !dir.starts_with(grant)
                    && !identity.is_some_and(|id| dir.ancestors().any(|p| root_id(p) == Some(id))),
                "请选择同步目录和共享目录以外的位置"
            );
        }
        self.copy_to(settings, Some(&dir))
    }

    fn checked_root<'a>(&self, settings: &'a Settings) -> Result<&'a Path> {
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
        Ok(root)
    }

    fn copy_to(&self, settings: &Settings, destination: Option<&Path>) -> Result<PathBuf> {
        let root = self.checked_root(settings)?;
        let mut input = self.item.open(&self.directory)?;
        let output = destination.unwrap_or(root);
        let identity = root_id(output);
        paths::check_root(output)?;
        let mut temp = NamedTempFile::new_in(output)?;
        let bytes = std::io::copy(
            &mut input.by_ref().take(self.item.entry.size + 1),
            &mut temp,
        )?;
        ensure!(bytes == self.item.entry.size, "归档文件已改变");
        temp.as_file().sync_all()?;
        paths::check_parent(root, &self.directory)?;
        self.item.open(&self.directory)?;
        let rel = paths::relative(&self.item.entry.path).ok_or_else(|| anyhow!("无效归档名称"))?;
        let mut parent = output.to_owned();
        if destination.is_none()
            && let Some((prefix, _)) = self.item.entry.path.rsplit_once('/')
        {
            ensure_folder(root, prefix)?;
            parent.push(rel.parent().unwrap());
        }
        let name = Path::new(rel.file_name().unwrap());
        let target = paths::Tree::default().target(&parent, name, &Default::default())?;
        paths::check_parent(output, &target)?;
        ensure!(
            identity.is_none() || identity == root_id(output),
            "恢复位置已改变"
        );
        temp.persist_noclobber(&target)?;
        Ok(target)
    }
}

/// Hash outside the router and check cancellation at each I/O boundary.
/// A failed walk never publishes a partial inventory.
type Inventory = (Catalog, Option<Watch>);

pub(super) struct Scan {
    rx: Option<Receiver<Result<Inventory>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Scan {
    pub fn start(
        root: PathBuf,
        sync: Option<SyncCaps>,
        cache: Option<Arc<Catalog>>,
        monitor: bool,
    ) -> Result<Self> {
        let (tx, rx) = flume::bounded(1);
        let handle = thread::Builder::new()
            .name("folder-inventory".into())
            .spawn(move || {
                let mut watch = if monitor { Watch::new(&root) } else { None };
                let result = walk(&root, sync, cache.as_deref(), &mut watch, || {
                    !tx.is_disconnected()
                })
                .map(|items| (items, watch));
                let _ = tx.try_send(result);
            })?;
        Ok(Self {
            rx: Some(rx),
            handle: Some(handle),
        })
    }

    pub fn poll(&self) -> Option<Result<Inventory>> {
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
    watch: &mut Option<Watch>,
    active: impl Fn() -> bool,
) -> Result<Catalog> {
    let sync = caps.is_some();
    let limit = caps.unwrap_or_default().limit();
    let mut catalog = Catalog::new();
    let mut stack = vec![String::new()];
    let mut seen = 0;
    let mut total = 0;
    let mut buf = Vec::new();
    while let Some(prefix) = stack.pop() {
        ensure!(active(), "扫描已取消");
        let dir = root.join(&prefix);
        paths::check_parent(root, &dir.join("child"))?;
        if watch.as_mut().is_some_and(|w| !w.visit(&dir)) {
            *watch = None;
        }
        let mut children = fs::read_dir(&dir).context("无法读取所选目录")?.peekable();
        if !prefix.is_empty() && caps.is_some_and(|c| c.empty_dirs) && children.peek().is_none() {
            ensure!(catalog.len() < limit, "目录超过 {limit} 项");
            let stamp = Stamp::of(&dir.symlink_metadata()?)?;
            #[cfg(windows)]
            let stamp = if caps.is_some_and(|c| c.dir_removals) {
                directory_handle(&dir, false).map_or(stamp, |(_, checked)| checked)
            } else {
                stamp
            };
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
                    stamp,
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
                    let blocks = Arc::make_mut(&mut item.blocks);
                    let delta = caps.is_some_and(|c| c.delta);
                    let mut remaining = size;
                    while remaining > 0 {
                        ensure!(active(), "扫描已取消");
                        let n = remaining.min(transfer::REGION as u64) as usize;
                        if n > buf.len() {
                            buf.resize(n.next_power_of_two(), 0);
                        }
                        file.read_exact(&mut buf[..n])?;
                        hash.update(&buf[..n]);
                        if delta && n == transfer::REGION && size > transfer::REGION as u64 {
                            blocks.push(Sha256::digest(&buf[..n]).into());
                        }
                        remaining -= n as u64;
                    }
                    ensure!(
                        Stamp::of(&file.metadata()?)? == item.stamp,
                        "扫描时文件发生变化"
                    );
                    let digest = hash.finalize();
                    // A file of exactly one region already has its block
                    // digest. Legacy peers need only the whole-file digest.
                    if delta && size == transfer::REGION as u64 {
                        blocks.push(digest.into());
                    }
                    item.entry.hash = format!("{digest:x}");
                }
            }
            catalog.insert(path, item);
        }
    }
    Ok(catalog)
}

/// A token identifies one observed incarnation. Never send filesystem
/// identifiers or timestamps to the peer, or compare clocks across devices.
#[derive(Serialize, Deserialize)]
struct DirBase {
    stamp: Stamp,
    local: String,
    peer: String,
}

// The selected path can be reused by another mount or a newly created
// folder. Root timestamps change on every index write, so compare only
// the directory identity during the lifetime of this open index.
fn root_id(root: &Path) -> Option<(u64, u64, u64)> {
    paths::check_root(root).ok()?;
    #[cfg(windows)]
    {
        let (_, stamp) = directory_handle(root, false).ok()?;
        let (volume, index, created) = stamp.identity?;
        Some((volume.into(), index, created))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = root.symlink_metadata().ok()?;
        (meta.ino() != 0).then_some((meta.dev(), meta.ino(), 0))
    }
}

fn definitely_missing(root: &Path, path: &str) -> bool {
    if !valid(path) {
        return false;
    }
    let mut current = root.to_owned();
    for component in path.split('/') {
        current.push(component);
        match current.symlink_metadata() {
            Ok(m) if !paths::linked(&m) && m.is_dir() => continue,
            Err(e) if e.kind() == ErrorKind::NotFound => return true,
            _ => return false,
        }
    }
    false
}

/// Local history only. A new selection on either side invalidates the base.
/// An absent or damaged index means "both changed", never "overwrite".
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Index {
    remote: String,
    hashes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    dirs: BTreeMap<String, DirBase>,
    #[serde(skip)]
    path: PathBuf,
    #[serde(skip)]
    root_id: Option<(u64, u64, u64)>,
    #[serde(skip)]
    dirty: Option<Instant>,
    #[serde(skip)]
    changes: usize,
}

impl Index {
    pub fn prepare_dirs(&mut self, items: &mut Catalog, enabled: bool) {
        let root = self.path.parent().unwrap();
        let before = self.dirs.len();
        self.dirs.retain(|path, base| {
            enabled
                && valid_id(&base.local)
                && valid_id(&base.peer)
                && match items.get(path) {
                    Some(item) => {
                        item.entry.dir && item.stamp.identifiable() && item.stamp == base.stamp
                    }
                    // An omitted path might now be a link, an inaccessible
                    // directory, or contain only hidden children.
                    None => definitely_missing(root, path),
                }
        });
        if self.dirs.len() != before {
            self.changed();
        }
        for item in items.values_mut().filter(|item| item.entry.dir) {
            let entry = &mut item.entry;
            if self.hashes.remove(&entry.path).is_some() {
                self.changed();
            }
            if enabled && item.stamp.identifiable() {
                entry.hash = self
                    .dirs
                    .get(&entry.path)
                    .map_or_else(token, |base| base.local.clone());
            }
        }
    }

    pub fn record_dir(&mut self, item: &Item, peer: &Entry) {
        let local = &item.entry;
        if !valid_id(&local.hash) || !valid_id(&peer.hash) {
            self.forget_dir(&local.path);
            return;
        }
        if self
            .dirs
            .get(&local.path)
            .is_some_and(|b| b.local == local.hash && b.peer == peer.hash)
        {
            return;
        }
        if self.dirs.len() >= MAX_SYNC && !self.dirs.contains_key(&local.path) {
            // Never evict a live baseline to make room for a deletion.
            return;
        }
        self.dirs.insert(
            local.path.clone(),
            DirBase {
                stamp: item.stamp.clone(),
                local: local.hash.clone(),
                peer: peer.hash.clone(),
            },
        );
        self.changed();
    }

    pub fn confirmed_dir(&self, item: &Item, proposal: &Entry) -> bool {
        item.entry.dir
            && self.dirs.get(&item.entry.path).is_some_and(|base| {
                base.stamp == item.stamp
                    && base.local == item.entry.hash
                    && proposal.hash.split_once(':')
                        == Some((base.peer.as_str(), base.local.as_str()))
            })
    }

    pub fn forget_dir(&mut self, path: &str) {
        if self.dirs.remove(path).is_some() {
            self.changed();
        }
    }

    /// A skipped link, inaccessible path, or partially scanned directory
    /// must never be interpreted as a deletion.
    pub fn removals(&self, items: &Catalog, limit: usize) -> BTreeMap<String, Entry> {
        let root = self.path.parent().unwrap();
        if self.root_id.is_none() || root_id(root) != self.root_id {
            return BTreeMap::new();
        }
        let proposals: BTreeMap<_, _> = self
            .hashes
            .iter()
            .filter(|(path, _)| !items.contains_key(*path) && definitely_missing(root, path))
            .map(|(path, hash)| (path, hash.clone(), false))
            .chain(
                self.dirs
                    .iter()
                    .filter(|(path, _)| !items.contains_key(*path))
                    .map(|(path, b)| (path, format!("{}:{}", b.local, b.peer), true)),
            )
            .filter_map(|(path, hash, dir)| {
                let entry = Entry {
                    path: path.clone(),
                    hash,
                    size: 0,
                    dir,
                    changed: false,
                    removed: true,
                };
                valid_entry(&entry, true).then(|| (path.clone(), entry))
            })
            .take(limit.saturating_sub(items.len()))
            .collect();
        if !proposals.is_empty() && root_id(root) != self.root_id {
            return BTreeMap::new();
        }
        proposals
    }

    pub fn forget(&mut self, path: &str) {
        self.forget_dir(path);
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
                ensure!(meta.len() <= 18 * 1024 * 1024, "同步索引过大");
                let file = paths::open_source(&path, meta.len())?;
                ensure!(single(&file)?, "同步索引不是独立文件");
                let reader = BufReader::with_capacity(64 * 1024, file.take(meta.len()));
                serde_json::from_reader::<_, Self>(reader).ok()
            }
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let (hashes, dirs) = old
            .filter(|i| {
                i.remote == remote && i.hashes.len() <= MAX_SYNC && i.dirs.len() <= MAX_SYNC
            })
            .map(|i| (i.hashes, i.dirs))
            .unwrap_or_default();
        Ok(Self {
            remote: remote.to_owned(),
            hashes,
            dirs,
            path,
            root_id: root_id(root),
            dirty: None,
            changes: 0,
        })
    }

    pub fn belongs_to(&self, settings: &Settings, remote: Option<&str>) -> bool {
        settings.directory(true).is_some_and(|root| {
            self.path == root.join(format!(".twindesk-{}.json", settings.sync_id))
                && remote.is_none_or(|id| id == self.remote)
        })
    }

    pub fn matches(&self, entry: &Entry) -> bool {
        self.hashes.get(&entry.path) == Some(&entry.hash)
    }

    pub fn record(&mut self, entry: &Entry) {
        self.forget_dir(&entry.path);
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

    pub fn pending(&self) -> bool {
        self.dirty.is_some()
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
            ensure!(
                self.root_id.is_none() || self.root_id == root_id(root),
                "同步根目录已被替换"
            );
            let tmp = NamedTempFile::new_in(root)?;
            {
                let mut writer = BufWriter::with_capacity(64 * 1024, &tmp);
                serde_json::to_writer(&mut writer, self)?;
                std::io::Write::flush(&mut writer)?;
            }
            tmp.as_file().sync_all()?;
            paths::check_root(root)?;
            ensure!(
                self.root_id.is_none() || self.root_id == root_id(root),
                "同步根目录已被替换"
            );
            tmp.persist(&self.path).context("无法保存同步索引")?;
            self.dirty = None;
            self.changes = 0;
        }
        Ok(())
    }
}
