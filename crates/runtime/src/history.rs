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
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const LIMIT: usize = 50;
const FILE: &str = "transfers.json";

#[cfg(test)]
mod tests {
    use super::*;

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
        view.settings.save_history = false;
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

impl Meter {
    pub fn progress(&mut self, name: String, received: bool, bytes: u64, total: u64) -> String {
        let now = Instant::now();
        let title = filename(&name);
        match &mut self.sample {
            Some((key, length, previous, time))
                if key == &name && total == *length && bytes > 0 && *previous <= bytes =>
            {
                let elapsed = now.duration_since(*time).as_secs_f64();
                if elapsed >= 0.35 {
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
        let direction = if received {
            "正在接收"
        } else {
            "正在发送"
        };
        let percent = bytes.saturating_mul(100).checked_div(total).unwrap_or(100);
        let mut label = format!(
            "{direction} {title} · {percent}% · {} / {}",
            size(bytes),
            size(total)
        );
        if bytes == total {
            label.push_str(" · 等待确认");
        } else if self.speed >= 1. {
            let secs = (total.saturating_sub(bytes) as f64 / self.speed).ceil() as u64;
            let eta = match secs {
                0..60 => format!("{secs} 秒"),
                60..3600 => format!("{} 分 {} 秒", secs / 60, secs % 60),
                _ => format!("{} 小时 {} 分", secs / 3600, secs % 3600 / 60),
            };
            label.push_str(&format!(" · {}/s · 剩余约 {eta}", size(self.speed as u64)));
        }
        label
    }
}
