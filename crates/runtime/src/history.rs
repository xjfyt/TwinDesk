//! The file worker supplies verified completions. Retain only a short display
//! name, never a local path, peer address, paste token or resumable content.
use super::View;
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{self, Read},
    path::Path,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LIMIT: usize = 50;
const FILE: &str = "transfers.json";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_paths_are_bounded_not_persisted_and_reset_per_session() {
        let mut v = View::default();
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::make_mut(&mut v.settings);
        settings.receive_files = true;
        settings.save_history = true;
        for n in 0..15 {
            v.received_path(dir.path().join(n.to_string()));
        }
        let before = v.clone();
        let selected = dir.path().join("6");
        v.received_path(selected.clone());
        v.received_path("relative".into());
        assert_eq!(v.recent_received.len(), 12);
        assert_eq!(v.recent_received.front(), Some(&selected));
        assert_eq!(
            v.recent_received.iter().filter(|p| **p == selected).count(),
            1
        );
        assert_ne!(v.recent_received.front(), before.recent_received.front());
        assert!(v.history.is_empty());
        v.reset_session();
        assert!(v.last_received.is_none() && v.recent_received.is_empty());
        Arc::make_mut(&mut v.settings).save_history = false;
        v.received_path(selected.clone());
        assert_eq!(v.last_received.as_ref(), Some(&selected));
        assert!(v.recent_received.is_empty());
        v.clear_received();
        Arc::make_mut(&mut v.settings).receive_files = false;
        v.received_path(selected);
        assert!(v.last_received.is_none());
    }

    #[test]
    fn rate_restarts_after_a_gap_without_reusing_the_old_eta() {
        let mut meter = Meter::default();
        let start = Instant::now() - Duration::from_secs(10);
        let mut point = |seconds, bytes| {
            meter.at(
                "one".into(),
                bytes,
                10_000,
                start + Duration::from_secs(seconds),
            )
        };
        assert_eq!(point(0, 0).speed, 0);
        assert_eq!(point(1, 1000).speed, 1000);
        let stalled = point(6, 1000);
        assert!(stalled.waiting());
        assert_eq!(stalled.speed, 0);
        assert_eq!(point(8, 1100).speed, 0);
        assert_eq!(point(9, 1200).speed, 100);
        assert_eq!(point(10, 50).speed, 0);
    }

    #[test]
    fn history_drops_paths_and_old_entries_and_can_be_erased() {
        let dir = tempfile::tempdir().unwrap();
        let mut view = View::default();
        for i in 0..52 {
            view.completed(&format!(r"C:\private\folder/{i}.txt"), i % 2 == 0, i);
        }
        save(dir.path(), &view.history).unwrap();
        let raw = fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert!(!raw.contains("private"));
        let saved = load(dir.path());
        assert_eq!(saved.len(), 50);
        assert_eq!(saved[0].name, "51.txt");
        assert_eq!(saved[49].bytes, 2);
        std::sync::Arc::make_mut(&mut view.settings).save_history = false;
        view.history = History::default();
        view.completed("skip.txt", false, 9);
        save(dir.path(), &view.history).unwrap();
        assert!(!dir.path().join(FILE).exists());
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Transfer {
    pub name: String,
    pub received: bool,
    pub bytes: u64,
    pub at: u64,
}

pub type History = Arc<VecDeque<Transfer>>;

fn filename(name: &str) -> String {
    let leaf = name.rsplit(['/', '\\']).next().unwrap_or_default();
    twindesk_session::display_name(leaf, "文件")
}

impl View {
    pub(super) fn clear_received(&mut self) {
        self.last_received = None;
        self.saved_file = None;
        self.recent_received = Arc::default();
    }

    pub(super) fn received_path(&mut self, path: std::path::PathBuf) {
        if !self.settings.receive_files || !path.is_absolute() {
            return;
        }
        if self.settings.save_history {
            let paths = Arc::make_mut(&mut self.recent_received);
            paths.retain(|other| *other != path);
            paths.truncate(11);
            paths.push_front(path.clone());
        }
        self.last_received = Some(path);
    }

    pub(super) fn completed(&mut self, name: &str, received: bool, bytes: u64) {
        if !self.settings.save_history {
            return;
        }
        let list = Arc::make_mut(&mut self.history);
        list.push_front(Transfer {
            name: filename(name),
            received,
            bytes,
            at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        });
        list.truncate(LIMIT);
    }
}

pub(super) fn load(dir: &Path) -> History {
    let Ok(file) = File::open(dir.join(FILE)) else {
        return History::default();
    };
    let mut entries: VecDeque<Transfer> =
        serde_json::from_reader(file.take(128 * 1024)).unwrap_or_default();
    entries.truncate(LIMIT);
    for t in &mut entries {
        t.name = filename(&t.name);
    }
    Arc::new(entries)
}

pub(super) fn save(dir: &Path, entries: &History) -> io::Result<()> {
    let path = dir.join(FILE);
    if entries.is_empty() {
        return match fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    }
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, &**entries)?;
    tmp.persist(path)?;
    Ok(())
}

#[derive(Default)]
pub(super) struct Meter {
    advanced: Option<(u64, Instant)>,
    sample: Option<(String, u64, u64, Instant)>,
    speed: f64,
}

pub fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    for suffix in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if value < 1024. || suffix == "TiB" {
            return if suffix == "B" {
                format!("{bytes} B")
            } else {
                format!("{value:.1} {suffix}")
            };
        }
        value /= 1024.;
    }
    unreachable!()
}

#[derive(Clone)]
pub struct Progress {
    pub title: String,
    pub bytes: u64,
    pub total: u64,
    pub speed: u64,
    advanced: Instant,
}

const STALE: Duration = Duration::from_secs(3);

impl Progress {
    /// The worker reports byte progress, not a timer. Hide stale estimates
    /// during a network gap without spawning another task per transfer.
    pub fn waiting(&self) -> bool {
        self.advanced.elapsed() >= STALE
    }
}

impl Meter {
    pub fn progress(&mut self, name: String, bytes: u64, total: u64) -> Progress {
        self.at(name, bytes, total, Instant::now())
    }

    fn at(&mut self, name: String, bytes: u64, total: u64, now: Instant) -> Progress {
        let title = filename(&name);
        let mut advanced = now;
        match &mut self.sample {
            Some((key, length, previous, time))
                if key == &name
                    && total == *length
                    && bytes > 0
                    && self.advanced.is_some_and(|(last, _)| last <= bytes) =>
            {
                if let Some((last, at)) = self.advanced
                    && last == bytes
                {
                    advanced = at;
                }
                let elapsed = now.duration_since(*time).as_secs_f64();
                if self
                    .advanced
                    .is_some_and(|(_, at)| now.duration_since(at) >= STALE)
                {
                    self.speed = 0.;
                    *previous = bytes;
                    *time = now;
                } else if elapsed >= 0.35 && bytes > *previous {
                    let rate = (bytes - *previous) as f64 / elapsed;
                    self.speed = if self.speed == 0. {
                        rate
                    } else {
                        self.speed * 0.65 + rate * 0.35
                    };
                    *previous = bytes;
                    *time = now;
                }
            }
            _ => {
                self.speed = 0.;
                self.sample = Some((name, total, bytes, now));
            }
        }
        self.advanced = Some((bytes, advanced));
        Progress {
            advanced,
            title,
            bytes,
            total,
            speed: self.speed as u64,
        }
    }
}
