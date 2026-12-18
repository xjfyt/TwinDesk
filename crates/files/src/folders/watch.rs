//! A notification is only a hint to repeat the normal, validated inventory.
//! No path from an OS event is ever opened or sent to the peer.
use notify::{
    Config, Event, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher, WatcherKind,
};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};

const CLEAN: u8 = 0;
const CHANGED: u8 = 1;
const FAILED: u8 = 2;

pub(super) struct Watch {
    watcher: RecommendedWatcher,
    pending: Arc<AtomicU8>,
    directories: usize,
}

fn relevant(root: &Path, event: &Event) -> bool {
    if event.need_rescan() {
        return true;
    }
    if event.kind.is_access() {
        return false;
    }
    event.paths.is_empty()
        || event.paths.iter().any(|path| {
            // Skip our index, staging files and recovery tree. A rename
            // from a hidden staging name to a visible file still counts.
            path.strip_prefix(root).is_ok_and(|rel| {
                !rel.components()
                    .any(|part| part.as_os_str().as_encoded_bytes().starts_with(b"."))
            })
        })
}

impl Watch {
    pub fn new(root: &Path) -> Option<Self> {
        let pending = Arc::new(AtomicU8::new(CLEAN));
        let signal = pending.clone();
        let root = root.to_owned();
        let watcher = RecommendedWatcher::new(
            move |result: notify::Result<Event>| {
                let flag = match result {
                    Ok(event) if relevant(&root, &event) => CHANGED,
                    Ok(_) => return,
                    Err(_) => FAILED,
                };
                signal.fetch_max(flag, Ordering::Relaxed);
            },
            Config::default()
                .with_event_kinds(EventKindMask::CORE)
                .with_follow_symlinks(false),
        )
        .ok()?;
        Some(Self {
            watcher,
            pending,
            directories: 0,
        })
    }

    /// Called before reading each validated directory. Native subtree
    /// watchers need just the root. Never run a second, unlimited walk to
    /// register inotify watches (including for hidden directories).
    pub fn visit(&mut self, directory: &Path) -> bool {
        let mode = if matches!(
            RecommendedWatcher::kind(),
            WatcherKind::Fsevent | WatcherKind::ReadDirectoryChangesWatcher
        ) {
            if self.directories != 0 {
                return true;
            }
            RecursiveMode::Recursive
        } else {
            if self.directories >= 512 {
                return false;
            }
            RecursiveMode::NonRecursive
        };
        self.directories += 1;
        self.watcher.watch(directory, mode).is_ok()
    }

    pub fn changed(&self) -> Option<bool> {
        match self.pending.swap(CLEAN, Ordering::Relaxed) {
            CLEAN => Some(false),
            CHANGED => Some(true),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::EventKind;

    #[test]
    fn ignore_index_writes_and_reads_but_keep_public_renames() {
        let root = Path::new("sync");
        let staged = Event::new(EventKind::Any).add_path(root.join(".tmp123"));
        assert!(!relevant(root, &staged));
        assert!(!relevant(
            root,
            &Event::new(EventKind::Any).add_path(root.join(".twindesk-recovery/file"))
        ));
        assert!(!relevant(
            root,
            &Event::new(EventKind::Access(notify::event::AccessKind::Any))
                .add_path(root.join("file"))
        ));
        assert!(relevant(root, &staged.add_path(root.join("nested/report"))));
    }
}
