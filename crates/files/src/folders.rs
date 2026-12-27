//! A pull-only application protocol inside an authenticated desktop session.
//! The two roots are separate grants. Neither a wire path nor a peer name
//! can create a grant, choose a destination, or request an unlisted source.
mod disk;
mod mount;
#[cfg(test)]
mod tests;
mod transfer;
mod watch;

use crate::paths;
use anyhow::{Result, anyhow, ensure};
pub use disk::Version;
use disk::{Catalog, Index, Scan};
use flume::{Receiver, Sender, TrySendError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use transfer::{Download, Upload};
use uuid::Uuid;
use watch::Watch;

const MAX_ENTRIES: usize = 2048;
const MAX_SYNC: usize = 8192;

#[derive(Default, Clone, Copy)]
struct SyncCaps {
    empty_dirs: bool,
    dir_removals: bool,
    large: bool,
    delta: bool,
}

impl SyncCaps {
    fn limit(self) -> usize {
        if self.large { MAX_SYNC } else { MAX_ENTRIES }
    }
}
const MAX_FILE: u64 = 1024 * 1024 * 1024;
const MAX_TREE: u64 = 4 * MAX_FILE;
const PAGE: usize = 96;
const INTERVAL: Duration = Duration::from_secs(20);
const WATCH_INTERVAL: Duration = Duration::from_secs(90);
const FULL_INTERVAL: Duration = Duration::from_secs(300);
const MIN_INTERVAL: Duration = Duration::from_secs(2);
const TIMEOUT: Duration = Duration::from_secs(90);
const INDEX_RETRY: Duration = Duration::from_secs(5);
const INDEX_BLOCKED: &str = "无法保存同步索引，已暂停双向同步，稍后自动重试";
const INDEX_UNSAVED: &str = "上次同步索引未保存，请检查目录权限和可用空间";

fn token() -> String {
    Uuid::new_v4().to_string()
}

fn valid_id(s: &str) -> bool {
    s.len() == 36 && Uuid::try_parse(s).is_ok()
}

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    peer: String,
    share: Option<PathBuf>,
    sync: Option<PathBuf>,
    sync_id: String,
    pub follow_removals: bool,
    pub keep_versions: bool,
    #[serde(skip)]
    receive: bool,
}

impl Settings {
    /// Apply the file switches to a disposable copy, never to Preferences.
    pub fn effective(&self, send: bool, receive: bool) -> Self {
        let mut s = self.clone();
        s.receive = receive;
        if !send {
            s.share = None;
        }
        if !send || !receive {
            s.sync = None;
        }
        s
    }

    pub fn peer(&self) -> &str {
        &self.peer
    }

    pub fn directory(&self, sync: bool) -> Option<&Path> {
        if sync { &self.sync } else { &self.share }.as_deref()
    }

    /// Called only from the local directory picker. Replacing the pairing
    /// must never silently transfer an existing grant to the new peer.
    pub fn select(&mut self, peer: &str, sync: bool, dir: PathBuf) -> Result<()> {
        ensure!(!peer.is_empty(), "请先连接配对设备");
        let root = paths::paste_root(&dir)?;
        ensure!(root.parent().is_some(), "请选择子目录，不能共享整个磁盘");
        if self.peer != peer {
            *self = Self {
                peer: peer.to_owned(),
                ..Self::default()
            };
        }
        if let Some(other) = self.directory(!sync) {
            ensure!(
                !root.starts_with(other) && !other.starts_with(&root),
                "共享目录与同步目录不能重叠"
            );
        }
        if sync {
            self.sync = Some(root);
            self.sync_id = token();
            self.follow_removals = false;
            self.keep_versions = false;
        } else {
            self.share = Some(root);
        }
        Ok(())
    }

    pub fn revoke(&mut self, sync: bool) {
        if sync {
            self.sync = None;
            self.sync_id.clear();
            self.follow_removals = false;
            self.keep_versions = false;
        } else {
            self.share = None;
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub dir: bool,
    pub size: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    hash: String,
    #[serde(default)]
    changed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    removed: bool,
}

#[derive(Clone, Default, Debug)]
pub struct View {
    pub peer_id: String,
    pub supported: bool,
    pub share: Option<String>,
    pub entries: Arc<Vec<Entry>>,
    pub busy: bool,
    pub paused: bool,
    pub notice: String,
    pub sync_status: String,
    pub follow_removals: bool,
    pub mounted: bool,
    pub reused_bytes: u64,
    pub watching: bool,
    pub scanning: bool,
    pub index_blocked: bool,
    pub sync_entries: usize,
    pub sync_limit: usize,
    pub empty_dirs: bool,
    pub follow_dir_removals: bool,
}

#[derive(Clone, Debug)]
pub enum Action {
    Refresh,
    SyncNow,
    Download { path: String, directory: PathBuf },
    Mount(bool),
    Pause(bool),
}

#[derive(Debug)]
pub enum Command {
    Settings(Settings),
    Act(Action),
    Wire(Value),
    Cancel,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t")]
enum Message {
    #[serde(rename = "folder.hello")]
    Hello {
        v: u8,
        epoch: String,
        share: Option<String>,
        sync: Option<String>,
        #[serde(default)]
        removals: bool,
        #[serde(default)]
        block_bytes: usize,
        #[serde(default)]
        empty_dirs: bool,
        #[serde(default)]
        dir_removals: bool,
        #[serde(default)]
        max_sync: usize,
        #[serde(default)]
        sync_events: bool,
    },
    #[serde(rename = "folder.list")]
    List { epoch: String },
    #[serde(rename = "folder.page")]
    Page {
        epoch: String,
        sync: bool,
        offset: usize,
        last: bool,
        entries: Vec<Entry>,
    },
    #[serde(rename = "folder.next")]
    Next {
        epoch: String,
        sync: bool,
        offset: usize,
    },
    #[serde(rename = "folder.get")]
    Get {
        epoch: String,
        sync: bool,
        path: String,
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blocks: Option<String>,
    },
    #[serde(rename = "folder.reuse")]
    Reuse { id: String, seq: u64 },
    #[serde(rename = "folder.chunk")]
    Chunk { id: String, seq: u64, data: String },
    #[serde(rename = "folder.credit")]
    Credit { id: String, received: u64 },
    #[serde(rename = "folder.end")]
    End { id: String, sha256: String },
    #[serde(rename = "folder.stop")]
    Stop { id: String },
    #[serde(rename = "folder.done")]
    Done { id: String },
    #[serde(rename = "folder.unavailable")]
    Unavailable { epoch: String, sync: bool },
}

enum StopOrigin {
    Local,
    Peer,
}

#[derive(Default)]
struct Listing {
    scan: Option<Scan>,
    published: Arc<Catalog>,
    removed: BTreeMap<String, Entry>,
    next_page: Option<(usize, Instant)>,
    after: Option<(bool, String)>,
    partial: BTreeMap<String, Entry>,
    requested: bool,
}

#[derive(Default)]
struct Session {
    settings: Settings,
    view: View,
    dirty: bool,
    epoch: String,
    remote: String,
    remote_sync: Option<String>,
    remote_removals: bool,
    remote_events: bool,
    caps: SyncCaps,
    full_only: bool,
    share: Listing,
    sync: Listing,
    index: Option<Index>,
    index_retry: Option<Instant>,
    watch: Option<Watch>,
    next_scan: Option<Instant>,
    last_scan: Option<Instant>,
    last_full: Option<Instant>,
    snapshot: Option<BTreeMap<String, Entry>>,
    queue: VecDeque<Entry>,
    directories: VecDeque<String>,
    retire_dirs: VecDeque<disk::Item>,
    archive: VecDeque<disk::Item>,
    mount: Option<mount::Bridge>,
    read: Option<Sender<std::fs::File>>,
    up: Option<Upload>,
    down: Option<Download>,
    wire: VecDeque<Message>,
    skipped: usize,
}

impl Session {
    fn snapshot_view(&self) -> View {
        View {
            index_blocked: self.index_retry.is_some(),
            ..self.view.clone()
        }
    }

    fn root(&self, sync: bool) -> Option<&Path> {
        (self.settings.peer == self.view.peer_id && !self.view.paused)
            .then(|| self.settings.directory(sync))
            .flatten()
    }

    fn notify(&mut self, text: impl Into<String>) {
        self.view.notice = text.into();
        self.dirty = true;
    }

    fn status(&mut self, text: impl Into<String>) {
        self.view.sync_status = text.into();
        self.dirty = true;
    }

    fn clear_sync_work(&mut self) {
        self.view.sync_entries = 0;
        self.full_only = false;
        self.sync = Listing::default();
        self.watch = None;
        self.view.watching = false;
        self.view.scanning = false;
        self.last_scan = None;
        self.last_full = None;
        self.snapshot = None;
        self.next_scan = None;
        self.queue.clear();
        self.directories.clear();
        self.retire_dirs.clear();
        self.archive.clear();
        self.skipped = 0;
    }

    fn reset(&mut self) {
        self.read = None;
        self.mount = None;
        self.view.mounted = false;
        self.view.reused_bytes = 0;
        self.view.sync_limit = 0;
        self.view.empty_dirs = false;
        self.view.follow_dir_removals = false;
        self.share = Listing::default();
        self.clear_sync_work();
        self.up = None;
        self.down = None;
        self.view.entries = Arc::default();
        self.view.notice.clear();
        self.view.busy = false;
        self.status("");

        // A pause may temporarily hide the peer's directory. Check the local
        // grant before any write and keep the original deadline across Hellos.
        let retry = self.index_retry.take();
        if let Some(mut index) = self.index.take()
            && self.settings.peer == self.view.peer_id
            && index.belongs_to(&self.settings, self.remote_sync.as_deref())
            && (retry.is_some() || index.flush().is_err())
        {
            self.status(INDEX_UNSAVED);
            self.index = Some(index);
            self.index_retry = Some(retry.unwrap_or_else(|| Instant::now() + INDEX_RETRY));
        }
    }

    fn advertise(&mut self) {
        self.wire.clear();
        self.epoch = token();
        let share = self.root(false).map(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .filter(|s| disk::valid(s))
                .unwrap_or("共享目录")
                .to_owned()
        });
        let sync = self.root(true).map(|_| self.settings.sync_id.clone());
        self.wire.push_back(Message::Hello {
            v: 1,
            epoch: self.epoch.clone(),
            share,
            removals: sync.is_some() && self.settings.follow_removals,
            block_bytes: if sync.is_some() { transfer::REGION } else { 0 },
            empty_dirs: sync.is_some(),
            dir_removals: sync.is_some() && self.settings.follow_removals,
            max_sync: if sync.is_some() { MAX_SYNC } else { 0 },
            sync_events: sync.is_some(),
            sync,
        });
    }

    fn start(&mut self) {
        self.reset();
        self.view.follow_removals = self.root(true).is_some()
            && self.remote_sync.is_some()
            && self.settings.follow_removals
            && self.remote_removals;
        if self.view.paused {
            self.notify("本次连接已暂停共享、下载和同步");
            return;
        }
        if self.settings.receive && self.view.share.is_some() {
            self.request_list();
        }
        if self.root(true).is_some() {
            if self.remote_sync.is_some() {
                self.view.sync_limit = self.caps.limit();
                self.view.empty_dirs = self.caps.empty_dirs;
                self.view.follow_dir_removals =
                    self.view.follow_removals && self.caps.empty_dirs && self.caps.dir_removals;
                if self.index_retry.is_some() {
                    self.status(INDEX_BLOCKED);
                } else {
                    self.next_scan = Some(Instant::now());
                    self.status("正在比对两端文件…");
                }
            } else if self.index_retry.is_none() {
                self.status("等待对方选择同步目录");
            }
        }
    }

    fn request_list(&mut self) {
        self.share.requested = true;
        self.wire.push_back(Message::List {
            epoch: self.remote.clone(),
        });
        self.notify("正在读取对方的共享目录…");
    }

    fn action(&mut self, action: Action) -> Result<()> {
        match action {
            Action::Mount(false) => {
                self.unmount();
                self.notify("已停止本机只读访问");
            }
            Action::Mount(true) => {
                ensure!(
                    self.settings.receive
                        && !self.view.paused
                        && self.view.share.is_some()
                        && !self.share.requested
                        && !self.view.entries.is_empty(),
                    "请先刷新共享目录"
                );
                if let Some(bridge) = &self.mount {
                    bridge.show()?;
                } else {
                    let bridge = mount::Bridge::start(self.view.entries.clone())?;
                    bridge.show()?;
                    self.mount = Some(bridge);
                    self.view.mounted = true;
                }
                self.notify("已启动本机只读访问，正在请求系统打开共享目录");
            }
            Action::Pause(paused) => {
                if self.view.paused
                    && !paused
                    && let Some(retry) = &mut self.index_retry
                {
                    *retry = Instant::now();
                }
                self.view.paused = paused;
                self.advertise();
                self.start();
            }
            Action::Refresh | Action::SyncNow if !self.view.paused => {
                if matches!(action, Action::Refresh)
                    && self.settings.receive
                    && self.view.share.is_some()
                {
                    self.unmount();
                    self.request_list();
                }
                if self.root(true).is_some() && self.remote_sync.is_some() {
                    self.last_full = None;
                    if let Some(retry) = &mut self.index_retry {
                        *retry = Instant::now();
                    } else {
                        self.next_scan = Some(Instant::now());
                    }
                }
            }
            Action::Download { path, directory } => {
                ensure!(self.settings.receive && !self.view.paused, "文件接收已关闭");
                ensure!(self.down.is_none(), "请等待当前文件接收完成");
                let entry = self
                    .view
                    .entries
                    .iter()
                    .find(|e| !e.dir && e.path == path)
                    .ok_or_else(|| anyhow!("共享列表已改变，请刷新"))?
                    .clone();
                let dir = paths::paste_root(&directory)?;
                self.pull(entry, dir, false)?;
                self.notify("正在下载到所选目录…");
            }
            _ => {}
        }
        Ok(())
    }

    fn unmount(&mut self) {
        if self.read.take().is_some()
            && let Some(down) = self.down.take()
        {
            self.stop_download(down.id, StopOrigin::Local);
            self.view.busy = false;
        }
        self.mount = None;
        self.view.mounted = false;
        self.dirty = true;
    }

    fn pull(&mut self, entry: Entry, root: PathBuf, sync: bool) -> Result<()> {
        let local = sync.then(|| self.sync.published.get(&entry.path)).flatten();
        let mut down = Download::new(root, entry, local, sync)?;
        down.keep_versions = sync && self.settings.keep_versions;
        let blocks = if self.caps.delta && !self.full_only {
            down.signatures()
        } else {
            None
        };
        self.wire.push_back(Message::Get {
            epoch: self.remote.clone(),
            sync,
            id: down.id.clone(),
            path: down.entry.path.clone(),
            blocks,
        });
        self.down = Some(down);
        self.view.busy = true;
        self.dirty = true;
        Ok(())
    }

    fn receive(&mut self, msg: Message) -> Result<()> {
        match msg {
            Message::Hello {
                v: 1,
                epoch,
                share,
                sync,
                removals,
                block_bytes,
                empty_dirs,
                dir_removals,
                max_sync,
                sync_events,
            } if valid_id(&epoch)
                && epoch != self.remote
                && sync.as_deref().is_none_or(valid_id)
                && share
                    .as_deref()
                    .is_none_or(|s| !s.contains('/') && disk::valid(s)) =>
            {
                self.wire.retain(|m| matches!(m, Message::Hello { .. }));
                self.remote = epoch;
                self.remote_sync = sync;
                self.remote_removals = removals;
                self.remote_events = sync_events;
                self.caps = SyncCaps {
                    empty_dirs,
                    dir_removals,
                    large: max_sync >= MAX_SYNC,
                    delta: block_bytes == transfer::REGION,
                };
                self.view.supported = true;
                self.view.share = share;
                self.start();
            }
            _ if self.remote.is_empty() || self.view.paused => {}
            Message::List { epoch } if epoch == self.epoch && self.share.scan.is_none() => {
                if let Some(root) = self.root(false) {
                    self.share.scan = Some(Scan::start(root.to_owned(), None, None, false)?);
                }
            }
            Message::Next {
                epoch,
                sync,
                offset,
            } if epoch == self.epoch => {
                let listing = if sync { &self.sync } else { &self.share };
                if listing.next_page.is_some_and(|(next, _)| next == offset) {
                    self.send_page(sync, offset);
                }
            }
            Message::Page {
                epoch,
                sync,
                offset,
                last,
                entries,
            } if epoch == self.remote && self.settings.receive => {
                if sync && (self.root(true).is_none() || self.remote_sync.is_none())
                    || !sync && !self.share.requested
                {
                    return Ok(());
                }
                if sync && self.index_retry.is_some() {
                    // Release the peer's outstanding request and pagination
                    // cursor so it can answer our fresh inventory on recovery.
                    if offset == 0 {
                        self.wire.push_back(Message::Unavailable {
                            epoch: self.epoch.clone(),
                            sync: true,
                        });
                    }
                    return Ok(());
                }
                let listing = if sync {
                    &mut self.sync
                } else {
                    &mut self.share
                };
                if offset == 0 {
                    listing.partial.clear();
                    if sync && !self.retire_dirs.is_empty() {
                        // A newer inventory may retract a pending removal.
                        self.skipped += self.retire_dirs.len();
                        self.retire_dirs.clear();
                        self.next_scan = Some(Instant::now());
                    }
                }
                ensure!(
                    offset == listing.partial.len()
                        && entries.len() <= PAGE
                        && offset + entries.len()
                            <= if sync { self.caps.limit() } else { MAX_ENTRIES },
                    "目录清单过大或顺序有误"
                );
                for entry in entries {
                    ensure!(
                        disk::valid_entry(&entry, sync)
                            && (!sync || !entry.dir || self.caps.empty_dirs)
                            && (!entry.dir
                                || entry.hash.is_empty()
                                || sync && self.view.follow_dir_removals)
                            && (!entry.removed
                                || sync && self.view.follow_removals && entry.size == 0)
                            && listing.partial.insert(entry.path.clone(), entry).is_none(),
                        "目录清单无效"
                    );
                }
                if !last {
                    ensure!(listing.partial.len() == offset + PAGE, "目录清单不完整");
                    self.wire.push_back(Message::Next {
                        epoch: self.remote.clone(),
                        sync,
                        offset: listing.partial.len(),
                    });
                } else {
                    let items = std::mem::take(&mut listing.partial);
                    if sync {
                        ensure!(
                            items.values().map(|e| e.size).sum::<u64>() <= MAX_TREE,
                            "对方同步目录过大"
                        );
                        disk::validate_tree(&items, self.caps.limit())?;
                        self.snapshot = Some(items);
                        // Answer a new inventory without waiting for our own
                        // periodic check. An outstanding scan already serves
                        // as the reply, so two idle peers never echo pages.
                        if self.remote_events && !self.sync.requested && self.sync.scan.is_none() {
                            self.scan_soon(Instant::now());
                        }
                    } else {
                        self.share.requested = false;
                        self.view.entries = Arc::new(items.into_values().collect());
                        self.notify("");
                    }
                }
            }
            Message::Get {
                epoch,
                sync,
                path,
                id,
                blocks,
            } if epoch == self.epoch && valid_id(&id) => {
                let listing = if sync { &self.sync } else { &self.share };
                let source = self.root(sync).zip(listing.published.get(&path));
                if self.up.is_none()
                    && let Some((root, item)) = source
                    && let Ok(mut up) = Upload::new(id.clone(), root, item, sync)
                {
                    if self.caps.delta
                        && sync
                        && let Some(blocks) = blocks
                    {
                        up.compare_blocks(item, &blocks);
                    }
                    self.up = Some(up);
                } else {
                    self.wire.push_back(Message::Stop { id });
                }
            }
            Message::Chunk { id, seq, data } => self.block(id, seq, Some(data))?,
            Message::Reuse { id, seq } => self.block(id, seq, None)?,
            Message::Credit { id, received } => {
                if let Some(up) = self.up.as_mut().filter(|u| u.id == id) {
                    up.credit(received);
                }
            }
            Message::End { id, sha256 } if self.down.as_ref().is_some_and(|d| d.id == id) => {
                if self.down.as_mut().unwrap().finish(sha256).is_err() {
                    self.retry_full()?;
                }
            }
            Message::Stop { id } => {
                if self.up.as_ref().is_some_and(|u| u.id == id) {
                    self.stop_upload(StopOrigin::Peer);
                }
                if self.down.as_ref().is_some_and(|d| d.id == id) {
                    self.failed(StopOrigin::Peer);
                }
            }
            Message::Done { id } if self.up.as_ref().is_some_and(|u| u.id == id && u.sent) => {
                let up = self.up.take().unwrap();
                if up.sync
                    && let Some(index) = &mut self.index
                {
                    index.record(&up.entry);
                }
            }
            Message::Unavailable { epoch, sync } if epoch == self.remote => {
                if sync && self.index_retry.is_none() {
                    self.sync.requested = false;
                    self.sync.next_page = None;
                    self.sync.partial.clear();
                    self.snapshot = None;
                    self.status("对方暂时无法提供同步清单");
                } else if !sync {
                    self.share.requested = false;
                    self.view.entries = Arc::default();
                    self.notify("对方暂时无法读取共享目录，或目录超过限制");
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn block(&mut self, id: String, seq: u64, data: Option<String>) -> Result<()> {
        let Some(down) = self.down.as_mut().filter(|d| d.id == id) else {
            return Ok(());
        };
        let result = match data {
            Some(bytes) => down.write(seq, bytes),
            None => down.reuse(seq),
        };
        if result.is_err() {
            self.retry_full()?;
        } else if (seq + 1).is_multiple_of(4) {
            self.wire.push_back(Message::Credit {
                id,
                received: seq + 1,
            });
        }
        Ok(())
    }

    // Replay at most once, with a fresh ID and a fresh empty staging file.
    // Never retry a remote stop, a timeout, cancellation or a changed grant.
    fn retry_full(&mut self) -> Result<()> {
        if !self.down.as_ref().is_some_and(Download::incremental) {
            self.failed(StopOrigin::Local);
            return Ok(());
        }
        let down = self.down.take().unwrap();
        self.stop_download(down.id, StopOrigin::Local);
        self.full_only = true;
        self.view.busy = false;
        self.notify("增量校验未通过，正在重新接收完整文件");
        if let Err(e) = self.pull(down.entry, self.root(true).unwrap().to_owned(), true) {
            self.skipped += 1;
            self.report();
            return Err(e);
        }
        Ok(())
    }

    // Only one outstanding page per root, so two simultaneous inventories
    // cannot fill the router while it is handling file data and revocations.
    fn send_page(&mut self, sync: bool, offset: usize) {
        let listing = if sync {
            &mut self.sync
        } else {
            &mut self.share
        };
        // Seek to the previous page's last key. Re-scanning all preceding
        // pages for each request made large inventories quadratic.
        use std::ops::Bound::{Excluded, Unbounded};
        if offset == 0 {
            listing.after = None;
        }
        let mut entries = Vec::with_capacity(PAGE);
        let mut removed = listing.after.as_ref().is_some_and(|(removed, _)| *removed);
        let start = listing
            .after
            .as_ref()
            .map_or(Unbounded, |(_, path)| Excluded(path.as_str()));
        if !removed {
            entries.extend(
                listing
                    .published
                    .range::<str, _>((start, Unbounded))
                    .take(PAGE)
                    .map(|(_, f)| f.entry.clone()),
            );
        }
        if entries.len() < PAGE {
            let bound = if removed { start } else { Unbounded };
            entries.extend(
                listing
                    .removed
                    .range::<str, _>((bound, Unbounded))
                    .take(PAGE - entries.len())
                    .map(|(_, e)| e.clone()),
            );
            removed = true;
        }
        let end = offset + entries.len();
        let last = end == listing.published.len() + listing.removed.len();
        listing.next_page = (!last).then(|| (end, Instant::now() + TIMEOUT));
        listing.after = entries.last().map(|e| (removed, e.path.clone()));
        self.wire.push_back(Message::Page {
            epoch: self.epoch.clone(),
            sync,
            offset,
            last,
            entries,
        });
    }

    // Coalesce bursts without postponing a manual refresh or a pending
    // deadline. Bound the cost of both local writes and peer inventories.
    fn scan_soon(&mut self, now: Instant) {
        let at = self
            .last_scan
            .map_or(now, |last| now.max(last + MIN_INTERVAL));
        self.next_scan = Some(self.next_scan.map_or(at, |old| old.min(at)));
    }

    // Keep a paginated inventory stable while the peer makes progress.
    // Only a valid continuation renews the timeout. The last page releases
    // a pending refresh immediately, without changing its original deadline.
    fn scan_deadline(&self) -> Option<Instant> {
        let at = self.next_scan?;
        Some(self.sync.next_page.map_or(at, |(_, until)| at.max(until)))
    }

    fn poll_scan(&mut self, sync: bool) -> Result<()> {
        let listing = if sync {
            &mut self.sync
        } else {
            &mut self.share
        };
        let Some(done) = listing.scan.as_ref().and_then(Scan::poll) else {
            return Ok(());
        };
        listing.scan = None;
        if sync {
            self.view.scanning = false;
            self.dirty = true;
        }
        let (mut items, watch) = match done {
            Ok(result) => result,
            Err(error) => {
                if sync {
                    self.view.watching = false;
                    self.last_full = None;
                    self.next_scan.get_or_insert(Instant::now() + INTERVAL);
                }
                listing.published = Arc::default();
                listing.next_page = None;
                listing.requested = false;
                self.wire.push_back(Message::Unavailable {
                    epoch: self.epoch.clone(),
                    sync,
                });
                return Err(error);
            }
        };
        if let Some(index) = self.index.as_mut().filter(|_| sync) {
            index.prepare_dirs(&mut items, self.view.follow_dir_removals);
            for file in items.values_mut() {
                file.entry.changed = !file.entry.dir && !index.matches(&file.entry);
            }
            if self.view.follow_removals {
                listing.removed = index.removals(&items, self.caps.limit());
            }
        }
        listing.published = Arc::new(items);
        if sync {
            let now = Instant::now();
            self.last_scan = Some(now);
            self.view.watching = watch.is_some();
            self.watch = watch;
            let interval = if self.view.watching {
                WATCH_INTERVAL
            } else {
                INTERVAL
            };
            // A refresh requested while the scanner was busy must survive
            // publication of its older result. Count a full check only on
            // success, even if hashing a slow disk took several minutes.
            if self.next_scan.is_none() {
                let last = *self.last_full.get_or_insert(now);
                self.next_scan = Some((last + FULL_INTERVAL).min(now + interval));
            }
            self.view.sync_entries = listing.published.len();
            self.dirty = true;
            listing.requested = true;
        }
        self.send_page(sync, 0);
        Ok(())
    }

    fn compare(&mut self, remote: BTreeMap<String, Entry>) {
        // Only a new inventory comparison starts a round. A refresh or an
        // incoming page must not re-enable reuse for the current queue.
        self.full_only = false;
        let index = self.index.as_mut().unwrap();
        let mut bytes = self
            .sync
            .published
            .values()
            .map(|f| f.entry.size)
            .sum::<u64>();
        let mut count = self.sync.published.len();
        self.skipped = 0;
        for path in self.sync.removed.keys() {
            if remote.get(path).is_none_or(|e| e.removed) {
                index.forget(path);
            }
        }
        for e in remote.into_values() {
            if e.dir {
                let local = self.sync.published.get(&e.path);
                if e.removed {
                    if let Some(item) = local {
                        if self.view.follow_dir_removals && index.confirmed_dir(item, &e) {
                            self.retire_dirs.push_back(item.clone());
                        } else {
                            index.forget_dir(&e.path);
                            self.skipped += 1;
                        }
                    }
                } else if let Some(item) = local {
                    if !item.entry.dir {
                        self.skipped += 1;
                    } else if self.view.follow_dir_removals {
                        index.record_dir(item, &e);
                    }
                } else if self.sync.removed.get(&e.path).is_some_and(|old| {
                    old.dir
                        && old
                            .hash
                            .split_once(':')
                            .is_some_and(|(_, target)| target == e.hash)
                }) {
                    // Wait for the peer's comparison before resurrecting an old name.
                    continue;
                } else if count < self.caps.limit() {
                    index.forget_dir(&e.path);
                    count += 1;
                    self.directories.push_back(e.path);
                } else {
                    self.skipped += 1;
                }
                continue;
            }
            if e.removed {
                // A removal is just a proposal. Only archive an unchanged
                // local file whose content BOTH indexes had acknowledged.
                if self.view.follow_removals
                    && let Some(item) = self.sync.published.get(&e.path)
                    && !item.entry.dir
                    && !item.entry.changed
                    && item.entry.hash == e.hash
                    && index.matches(&item.entry)
                {
                    self.archive.push_back(item.clone());
                }
                continue;
            }
            if !e.changed
                && self
                    .sync
                    .removed
                    .get(&e.path)
                    .is_some_and(|old| !old.dir && old.hash == e.hash)
            {
                continue;
            }
            let previous = (bytes, count);
            if let Some(item) = self.sync.published.get(&e.path) {
                let local = &item.entry;
                if local.dir {
                    self.skipped += 1;
                    continue;
                }
                if local.hash == e.hash {
                    index.record(local);
                    continue;
                }
                // Prefer a changed version over the common ancestor. For a
                // tie both sides pick the same winner, without comparing clocks.
                if (local.changed, &local.hash) > (e.changed, &e.hash) {
                    continue;
                }
                if !local.changed && e.changed {
                    bytes -= local.size;
                } else {
                    count += 1; // retained conflict copy
                }
            } else {
                count += 1;
            }
            bytes += e.size;
            if bytes > MAX_TREE || count > self.caps.limit() {
                self.skipped += 1;
                (bytes, count) = previous;
            } else {
                self.queue.push_back(e);
            }
        }
        self.report();
    }

    fn report(&mut self) {
        self.status(if !self.directories.is_empty() {
            format!("正在同步 · 待检查 {} 个目录", self.directories.len())
        } else if !self.queue.is_empty() {
            format!("正在同步 · 待接收 {} 个文件", self.queue.len())
        } else if !self.archive.is_empty() {
            format!("正在同步 · 待移入恢复目录 {} 个文件", self.archive.len())
        } else if !self.retire_dirs.is_empty() {
            format!("正在同步 · 待复核 {} 个空目录", self.retire_dirs.len())
        } else if self.skipped > 0 {
            format!(
                "{} 个项目未同步，请检查名称、容量或权限，稍后自动重试",
                self.skipped
            )
        } else {
            "本轮比对完成 · 将自动检查更改".into()
        });
    }

    // The router may be full while we process a stop. Withdraw only this
    // transfer's pending frames, leaving the opposite direction in order.
    fn stop_upload(&mut self, origin: StopOrigin) {
        let Some(up) = self.up.take() else { return };
        // Upload::sent means End was built. Until it actually leaves our
        // queue the receiver still needs a terminal message on a local abort.
        let mut waiting = !up.sent;
        self.wire.retain(|msg| {
            if matches!(msg, Message::End { id, .. } if *id == up.id) {
                waiting = true;
                return false;
            }
            !matches!(msg, Message::Chunk { id, .. } | Message::Reuse { id, .. } if *id == up.id)
        });
        if waiting && matches!(origin, StopOrigin::Local) {
            self.wire.push_back(Message::Stop { id: up.id });
        }
    }

    fn stop_download(&mut self, id: String, origin: StopOrigin) {
        let mut notify_peer = matches!(origin, StopOrigin::Local);
        self.wire.retain(|msg| match msg {
            Message::Get { id: pending, .. } if *pending == id => {
                // This request never reached the router.
                notify_peer = false;
                false
            }
            Message::Credit { id: pending, .. } if *pending == id => false,
            _ => true,
        });
        if notify_peer {
            self.wire.push_back(Message::Stop { id });
        }
    }

    fn failed(&mut self, origin: StopOrigin) {
        self.read = None;
        let down = self.down.take().unwrap();
        self.stop_download(down.id, origin);
        self.view.busy = false;
        if down.sync {
            self.skipped += 1;
            self.report();
        } else {
            self.notify("下载中止：文件已变化、连接超时或目录不可写");
        }
    }

    // An unsaved baseline must not drive more changes. Discard the old
    // comparison, but keep serving the independently granted read-only root.
    fn save_index(&mut self, now: Instant) {
        let Some(index) = &mut self.index else { return };
        if let Some(at) = self.index_retry {
            if self.view.paused || self.remote_sync.is_none() || now < at {
                return;
            }
            if index.flush().is_err() {
                self.index_retry = Some(now.max(Instant::now()) + INDEX_RETRY);
                return;
            }
            self.index_retry = None;
            self.next_scan = Some(now);
            self.status("正在比对两端文件…");
            return;
        }

        // A large directory batch updates only this local baseline. Coalesce
        // its writes instead of rewriting the full index every 32 removals.
        if !self.retire_dirs.is_empty() || index.flush_due().is_ok() {
            return;
        }
        self.index_retry = Some(now.max(Instant::now()) + INDEX_RETRY);
        if self.up.as_ref().is_some_and(|up| up.sync) {
            self.stop_upload(StopOrigin::Local);
        }
        if self.down.as_ref().is_some_and(|down| down.sync) {
            self.failed(StopOrigin::Local);
        }
        self.clear_sync_work();
        self.wire.retain(|msg| {
            !matches!(
                msg,
                Message::Page { sync: true, .. } | Message::Next { sync: true, .. }
            )
        });
        self.wire.push_back(Message::Unavailable {
            epoch: self.epoch.clone(),
            sync: true,
        });
        self.status(INDEX_BLOCKED);
    }

    // Receiving a command or dropping the sender wakes us immediately.
    // Poll only local work that has no command (a scanner, WebDAV request
    // or transfer timeout) at the original interactive cadence.
    fn wait(&self) -> Duration {
        if self.down.as_ref().is_some_and(Download::checking)
            || self.down.is_none()
                && (!self.directories.is_empty()
                    || !self.queue.is_empty()
                    || !self.archive.is_empty()
                    || !self.retire_dirs.is_empty()
                    || self.sync.requested && self.snapshot.is_some())
        {
            return Duration::ZERO;
        }
        if self.dirty
            || self.mount.is_some()
            || self.up.is_some()
            || self.down.is_some()
            || self.share.scan.is_some()
            || self.sync.scan.is_some()
            || self.index_retry.is_none() && self.index.as_ref().is_some_and(Index::pending)
        {
            return Duration::from_millis(40);
        }
        let idle = Duration::from_secs(1);
        let retry = self
            .index_retry
            .filter(|_| !self.view.paused && self.remote_sync.is_some());
        retry.or_else(|| self.scan_deadline()).map_or(idle, |at| {
            at.saturating_duration_since(Instant::now()).min(idle)
        })
    }

    fn step(&mut self, now: Instant) -> Result<()> {
        if self.read.as_ref().is_some_and(Sender::is_disconnected) {
            self.failed(StopOrigin::Local);
        }
        if let Some(up) = &self.up
            && now.saturating_duration_since(up.at) > TIMEOUT
        {
            self.stop_upload(StopOrigin::Local);
        }
        if let Some(down) = &mut self.down {
            if now.saturating_duration_since(down.at) > TIMEOUT {
                self.failed(StopOrigin::Local);
            } else if down.ready() {
                let down = self.down.take().unwrap();
                self.view.busy = false;
                self.dirty = true;
                let id = down.id.clone();
                let entry = down.entry.clone();
                let sync = down.sync;
                let reused = down.reused;
                if let Some(reply) = self.read.take() {
                    self.wire.push_back(Message::Done { id });
                    let _ = reply.try_send(down.into_verified_file()?);
                    self.notify("已向系统提供只读文件");
                } else {
                    match down.publish() {
                        Ok((target, conflict)) => {
                            self.wire.push_back(Message::Done { id });
                            if sync {
                                self.view.reused_bytes =
                                    self.view.reused_bytes.saturating_add(reused);
                                let index = self.index.as_mut().unwrap();
                                index.record(&entry);
                                if conflict {
                                    self.notify(format!("已为 {} 保留冲突副本", entry.path));
                                }
                                self.report();
                            } else {
                                self.notify(format!("已保存到 {}", target.display()));
                            }
                        }
                        Err(e) => {
                            self.stop_download(id, StopOrigin::Local);
                            if sync {
                                self.skipped += 1;
                                self.report();
                            }
                            return Err(e);
                        }
                    }
                }
            }
        }
        if !self.wire.is_empty() {
            return Ok(());
        }
        self.poll_scan(false)?;
        self.poll_scan(true)?;
        if let Some(watch) = &self.watch {
            match watch.changed() {
                Some(true) => self.scan_soon(Instant::now()),
                Some(false) => {}
                None => {
                    self.watch = None;
                    self.view.watching = false;
                    self.dirty = true;
                    let fallback = Instant::now() + INTERVAL;
                    self.next_scan = Some(self.next_scan.map_or(fallback, |at| at.min(fallback)));
                }
            }
        }
        if self.down.is_none() {
            if let Some((entry, reply)) = self.mount.as_ref().and_then(mount::Bridge::request) {
                let temp = paths::paste_root(&std::env::temp_dir())?;
                self.pull(entry, temp, false)?;
                self.read = Some(reply);
                self.notify("正在校验系统请求的共享文件…");
            } else if !self.directories.is_empty() {
                for _ in 0..8 {
                    let Some(path) = self.directories.pop_front() else {
                        break;
                    };
                    if disk::ensure_folder(self.root(true).unwrap(), &path).is_err() {
                        self.skipped += 1;
                    }
                }
                self.report();
            } else if let Some(entry) = self.queue.pop_front() {
                if let Err(e) = self.pull(entry, self.root(true).unwrap().to_owned(), true) {
                    self.skipped += 1;
                    self.report();
                    return Err(e);
                }
            } else if let Some(old) = self.archive.pop_front() {
                // Finish all additions (including a renamed file's new
                // name) before retiring any old names.
                if self.skipped != 0 {
                    self.archive.clear();
                } else if let Err(e) = old.archive(self.root(true).unwrap()) {
                    self.skipped += 1;
                    self.report();
                    return Err(e);
                } else {
                    self.index.as_mut().unwrap().forget(&old.entry.path);
                    self.notify(format!("已移入恢复目录：{}", old.entry.path));
                }
                self.report();
            } else if !self.retire_dirs.is_empty() {
                if self.skipped != 0 || !self.view.follow_dir_removals {
                    self.retire_dirs.clear();
                } else {
                    for _ in 0..8 {
                        let Some(old) = self.retire_dirs.pop_front() else {
                            break;
                        };
                        let result = old.remove_empty(self.root(true).unwrap());
                        self.index.as_mut().unwrap().forget_dir(&old.entry.path);
                        if result.is_err() {
                            self.skipped += 1;
                            break;
                        }
                    }
                }
                self.report();
            } else if self.sync.requested
                && let Some(remote) = self.snapshot.take()
            {
                self.sync.requested = false;
                self.compare(remote);
            } else if self.scan_deadline().is_some_and(|t| t <= Instant::now())
                && self.sync.scan.is_none()
            {
                self.last_scan = Some(Instant::now());
                self.next_scan = Some(Instant::now() + INTERVAL);
                let root = self.root(true).unwrap().to_owned();
                if self.index.is_none() {
                    self.index = Some(Index::open(
                        &root,
                        &self.settings.sync_id,
                        self.remote_sync.as_ref().unwrap(),
                    )?);
                }
                let cache = if self
                    .last_full
                    .is_some_and(|time| time.elapsed() < FULL_INTERVAL)
                {
                    Some(self.sync.published.clone())
                } else {
                    self.last_full = None;
                    None
                };
                let caps = SyncCaps {
                    dir_removals: self.view.follow_dir_removals,
                    ..self.caps
                };
                self.sync.scan = Some(Scan::start(root, Some(caps), cache, self.remote_events)?);
                // An expired pagination cursor and the preceding inventory
                // must not serve a late continuation or a new comparison.
                // A peer snapshot arriving mid-scan waits for publication.
                self.sync.next_page = None;
                self.sync.requested = false;
                self.watch = None;
                self.next_scan = None;
                self.view.scanning = true;
                self.dirty = true;
            }
        }
        self.save_index(now);
        if let Some(up) = &mut self.up
            && up.writable()
        {
            match up.next() {
                Ok(msg) => self.wire.push_back(msg),
                Err(_) => self.stop_upload(StopOrigin::Local),
            }
        }
        Ok(())
    }
}

/// One worker per authenticated desktop connection. The command sender is
/// the lifetime token; a disconnected router invalidates even queued work.
pub fn run(
    settings: Settings,
    peer_id: String,
    commands: Receiver<Command>,
    events: Sender<View>,
    outgoing: Sender<Value>,
) -> Result<()> {
    ensure!(!peer_id.is_empty(), "缺少配对身份");
    let mut s = Session {
        settings,
        view: View {
            peer_id,
            ..View::default()
        },
        ..Session::default()
    };
    s.advertise();
    s.start();
    while !commands.is_disconnected() && !outgoing.is_disconnected() {
        if s.dirty && events.try_send(s.snapshot_view()).is_ok() {
            s.dirty = false;
        }
        if s.wire.len() > 64 {
            s.action(Action::Pause(true))?;
        }
        let mut wait = s.wait();
        if let Some(msg) = s.wire.front() {
            wait = Duration::from_millis(2);
            if outgoing.len() < 4 {
                match outgoing.try_send(serde_json::to_value(msg)?) {
                    Ok(()) => {
                        s.wire.pop_front();
                        wait = Duration::ZERO;
                    }
                    Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => break,
                }
            }
        }
        let command = commands.recv_timeout(wait);
        if commands.is_disconnected() || outgoing.is_disconnected() {
            break;
        }
        let result = match command {
            Ok(Command::Settings(next)) if next != s.settings => {
                s.settings = next;
                s.advertise();
                s.start();
                Ok(())
            }
            Ok(Command::Act(a)) => s.action(a),
            Ok(Command::Cancel) => s.action(Action::Pause(true)),
            Ok(Command::Wire(v)) => match serde_json::from_value(v) {
                Ok(msg) => s.receive(msg),
                Err(_) => continue,
            },
            _ => Ok(()),
        };
        if let Err(error) = result.and_then(|_| s.step(Instant::now())) {
            s.notify(error.to_string());
        }
    }
    if !s.view.paused
        && s.remote_sync.is_some()
        && let Some(mut index) = s.index
    {
        index.flush()?;
    }
    Ok(())
}
