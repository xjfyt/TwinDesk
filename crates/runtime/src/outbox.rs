//! Explicit local drafts for one pairing. No timer, incoming message or
//! reconnect event can send a draft. Only the desktop can review and submit it.
use super::State;
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Arc, thread};

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Items {
    pub paths: Vec<PathBuf>,
    pub texts: Vec<String>,
}

pub enum Edit {
    AddFiles(Vec<PathBuf>),
    AddText(String),
    /// Bit i selects path i in the exact snapshot identified by revision.
    RemoveFiles(u64),
    RemoveText(usize),
    Retry,
    DiscardUnreadable,
}

/// Bounded to a single machine word on every supported target.
pub fn all_files(len: usize) -> u64 {
    match len {
        0..64 => (1u64 << len) - 1,
        64 => u64::MAX,
        _ => 0,
    }
}

impl Items {
    fn valid(&self) -> bool {
        self.paths.len() <= 64
            && self.texts.len() <= 8
            && self
                .paths
                .iter()
                .all(|p| p.is_absolute() && p.to_str().is_some_and(|s| s.len() <= 4096))
            && self
                .texts
                .iter()
                .all(|t| !t.trim().is_empty() && t.len() <= 16 * 1024 && !t.contains('\0'))
    }

    fn apply(&mut self, edit: Edit) -> Result<(), &'static str> {
        match edit {
            Edit::AddFiles(paths) => {
                if paths.len() > 64 {
                    return Err("待发箱最多 64 项，请检查路径或分批添加");
                }
                for path in paths {
                    if !self.paths.contains(&path) {
                        self.paths.push(path);
                    }
                }
                if !self.valid() {
                    return Err("待发箱最多 64 项，请检查路径或分批添加");
                }
            }
            Edit::AddText(text) => {
                self.texts.retain(|t| t != &text);
                self.texts.insert(0, text);
                if !self.valid() {
                    return Err("最多保存 8 条非空草稿，每条不超过 16 KiB");
                }
            }
            Edit::RemoveText(i) if i < self.texts.len() => {
                self.texts.remove(i);
            }
            Edit::RemoveFiles(mask) if mask != 0 && mask & !all_files(self.paths.len()) == 0 => {
                let mut bit = 1u64;
                self.paths.retain(|_| {
                    let keep = mask & bit == 0;
                    bit <<= 1;
                    keep
                });
            }
            _ => return Err("待发内容已改变，请重新操作"),
        }
        Ok(())
    }
}

#[derive(Clone)]
enum Job {
    Load,
    Save(Arc<Items>),
}

#[derive(Clone, Default)]
pub struct View {
    pub items: Arc<Items>,
    pub revision: u64,
    pub unreadable: bool,
    pub error: Option<&'static str>,
    owner: Option<[u8; 32]>,
    job: Option<Job>,
}

impl View {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    fn bind(&mut self, owner: Option<[u8; 32]>) -> bool {
        if self.owner == owner && self.revision != 0 {
            return false;
        }
        *self = Self {
            owner,
            revision: self.revision + 1,
            job: Some(Job::Load),
            ..Self::default()
        };
        true
    }

    fn edit(&mut self, revision: u64, edit: Edit) -> Result<(), &'static str> {
        if revision != self.revision || self.busy() || self.owner.is_none() {
            return Err("待发内容已改变，请重新操作");
        }
        let job = match edit {
            Edit::Retry if self.unreadable => Job::Load,
            Edit::DiscardUnreadable if self.unreadable => Job::Save(Arc::default()),
            _ if self.unreadable => return Err("请先恢复或清除无法读取的待发箱"),
            other => {
                let mut items = self.items.as_ref().clone();
                items.apply(other)?;
                Job::Save(Arc::new(items))
            }
        };
        self.error = None;
        self.revision += 1;
        self.job = Some(job);
        Ok(())
    }
}

// Only one pending edit. A pairing change supersedes any in-flight disk
// operation. The writer rechecks the revision before publishing its result.
pub(super) struct Worker {
    wake: flume::Sender<()>,
    handle: thread::JoinHandle<()>,
}

impl Worker {
    pub(super) fn start(dir: PathBuf, state: State) -> Self {
        let (wake, next) = flume::bounded(1);
        let handle = thread::spawn(move || {
            while next.recv().is_ok() {
                let (snapshot, local) = {
                    let view = state.view.lock().unwrap();
                    (view.outbox.clone(), view.identity.clone())
                };
                let Some(job) = snapshot.job else { continue };
                let loading = matches!(job, Job::Load);
                #[cfg(any(target_os = "macos", windows))]
                let result = disk::run(&dir, &local, snapshot.owner, job);
                #[cfg(not(any(target_os = "macos", windows)))]
                let result: Result<Arc<Items>, ()> = {
                    let _ = (&dir, local);
                    Ok(match job {
                        Job::Load => Arc::default(),
                        Job::Save(items) => items,
                    })
                };
                state.edit(|v| {
                    let current = &mut v.outbox;
                    if current.revision != snapshot.revision {
                        return;
                    }
                    current.job = None;
                    match result {
                        Ok(items) => {
                            current.items = items;
                            current.unreadable = false;
                            current.error = None;
                        }
                        Err(_) => {
                            current.unreadable |= loading;
                            current.error = Some(if loading {
                                "无法读取加密待发箱，请检查系统密钥或重试"
                            } else {
                                "无法保存待发箱，原清单未改变"
                            });
                        }
                    }
                });
            }
        });
        Self { wake, handle }
    }

    pub(super) fn bind(&self, view: &mut super::View) {
        if view.outbox.bind(view.paired.as_ref().map(|p| p.binding)) {
            let _ = self.wake.try_send(());
        }
    }

    pub(super) fn edit(&self, view: &mut super::View, revision: u64, edit: Edit) {
        if view.mode != twindesk_core::Mode::Home || view.alternate_input || view.code.is_some() {
            view.warning = "请先将键鼠切回本机并完成配对".into();
            return;
        }
        match view.outbox.edit(revision, edit) {
            Ok(()) => {
                let _ = self.wake.try_send(());
            }
            Err(message) => view.outbox.error = Some(message),
        }
    }

    pub(super) fn finish(self) {
        drop(self.wake);
        let _ = self.handle.join();
    }
}

#[cfg(any(target_os = "macos", windows))]
mod disk {
    use super::*;
    use anyhow::{Result, ensure};
    use std::{
        fs,
        io::{ErrorKind, Read, Write},
        path::Path,
    };
    use twindesk_clipboard::sealed::OutboxKey;

    const MAX: u64 = 1024 * 1024;

    fn clear(path: &Path) -> Result<Arc<Items>> {
        match fs::remove_file(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            res => res?,
        }
        Ok(Arc::default())
    }

    pub(super) fn run(
        dir: &Path,
        local: &str,
        owner: Option<[u8; 32]>,
        job: Job,
    ) -> Result<Arc<Items>> {
        let path = dir.join("outbox-v1.enc");
        let Some(owner) = owner else {
            return clear(&path);
        };
        ensure!(!local.is_empty());
        match job {
            Job::Load => {
                let meta = match path.symlink_metadata() {
                    Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Arc::default()),
                    res => res?,
                };
                ensure!(meta.is_file() && (1..=MAX).contains(&meta.len()));
                let mut data = Vec::new();
                fs::File::open(&path)?
                    .take(MAX + 1)
                    .read_to_end(&mut data)?;
                ensure!(data.len() as u64 <= MAX);
                let plain = OutboxKey::open(local, false)?.decrypt(data)?;
                let (stored, items): ([u8; 32], Items) = serde_json::from_slice(&plain)?;
                if stored != owner {
                    return clear(&path);
                }
                ensure!(items.valid());
                Ok(Arc::new(items))
            }
            Job::Save(items) => {
                if items.paths.is_empty() && items.texts.is_empty() {
                    return clear(&path);
                }
                ensure!(items.valid());
                let plain = serde_json::to_vec(&(owner, &*items))?;
                ensure!(plain.len() as u64 <= MAX);
                let encrypted = OutboxKey::open(local, true)?.encrypt(plain)?;
                ensure!(encrypted.len() as u64 <= MAX);
                let mut file = tempfile::NamedTempFile::new_in(dir)?;
                file.write_all(&encrypted)?;
                file.as_file().sync_all()?;
                file.persist(path)?;
                Ok(items)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removal_is_atomic_and_includes_the_last_slot() {
        let mut items = Items {
            paths: (0..64).map(|n| PathBuf::from(n.to_string())).collect(),
            texts: vec!["keep".into()],
        };
        items.apply(Edit::RemoveFiles((1 << 63) | 1)).unwrap();
        assert_eq!(items.paths.len(), 62);
        assert_eq!(items.paths[0], PathBuf::from("1"));
        assert!(items.apply(Edit::RemoveFiles((1 << 62) | 1)).is_err());
        assert_eq!(items.paths.len(), 62);
        items.apply(Edit::RemoveFiles(all_files(62))).unwrap();
        assert!(items.paths.is_empty());
        assert_eq!(items.texts, ["keep"]);
    }

    #[test]
    fn a_new_pairing_invalidates_pending_edits_and_visible_data() {
        let mut v = View::default();
        assert!(v.bind(Some([1; 32])));
        v.job = None;
        let old = v.revision;
        v.edit(old, Edit::AddText("local".into())).unwrap();
        assert!(v.edit(old, Edit::RemoveText(0)).is_err());
        assert!(!v.bind(Some([1; 32])));
        assert!(v.bind(Some([2; 32])));
        v.job = None;
        assert!(v.items.texts.is_empty());
        assert!(v.edit(old, Edit::AddText("stale".into())).is_err());
    }

    #[test]
    fn drafts_are_bounded_and_saved_snapshots_are_immutable() {
        let mut v = View {
            owner: Some([1; 32]),
            ..Default::default()
        };
        assert!(v.edit(0, Edit::AddFiles(vec!["relative".into()])).is_err());
        assert!(v.edit(0, Edit::AddText("x".repeat(16385))).is_err());
        let mut items = Items::default();
        for n in 0..8 {
            items.apply(Edit::AddText(n.to_string())).unwrap();
        }
        items.apply(Edit::AddText("2".into())).unwrap();
        v.items = Arc::new(items);
        assert!(v.edit(0, Edit::AddText("9".into())).is_err());
        assert_eq!(v.items.texts.len(), 8);
        assert_eq!(v.items.texts[0], "2");
    }
}
