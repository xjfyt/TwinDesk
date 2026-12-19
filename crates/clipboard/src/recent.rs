//! Local-only Recent. Only settings implement serde; neither actions nor the
//! view are protocol messages. The UI receives only picture thumbnails.
use serde::{Deserialize, Serialize};
use std::{path::Path, sync::Arc};

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod history;
#[cfg(any(target_os = "macos", windows))]
mod store;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod writer;

// Until a Linux secret store is available, imported persistence settings
// must fail closed. Keep the same in-memory history and warning path.
#[cfg(target_os = "linux")]
mod store {
    use super::history::Record;
    pub(super) enum Store {}
    impl Store {
        pub(super) fn open(_: &std::path::Path, _: &str) -> anyhow::Result<(Self, Vec<Record>)> {
            anyhow::bail!("Linux 最近记录仅保留在内存中")
        }
        pub(super) fn save(&self, _: &[Record]) -> anyhow::Result<()> {
            match *self {}
        }
    }
}
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub(crate) use history::{History, Record};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub size: usize,
    /// Optional rolling age cap for ordinary items. Zero preserves the
    /// previous count-only behavior for both old and new profiles.
    pub keep_days: u16,
    pub paused: bool,
    pub receive_queue: bool,
    pub to_top: bool,
    pub save: bool,
    pub skip_apps: Vec<String>,
    pub max_kb: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            size: 20,
            keep_days: 0,
            paused: false,
            receive_queue: false,
            to_top: true,
            save: false,
            skip_apps: Vec::new(),
            max_kb: 256,
        }
    }
}

impl Settings {
    pub fn parse_apps(value: &str) -> Result<Vec<String>, &'static str> {
        let mut apps = Vec::new();
        for name in value
            .split([',', ';', '，', '；'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if name.chars().count() > 128
                || name.contains(['/', '\\', '*', '?'])
                || name.contains(char::is_control)
            {
                return Err("请输入应用名称或标识符，不要使用路径或通配符");
            }
            let name = name.to_lowercase();
            if !apps.contains(&name) {
                if apps.len() == 30 {
                    return Err("最多可排除 30 个应用");
                }
                apps.push(name);
            }
        }
        Ok(apps)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.size > 100
            || !matches!(self.max_kb, 16 | 64 | 256)
            || !matches!(self.keep_days, 0 | 1 | 7 | 30 | 365)
        {
            return Err("剪贴板容量设置无效");
        }
        if self.skip_apps.len() > 30
            || self.skip_apps.iter().any(|app| {
                app.len() > 512
                    || app.contains([',', ';', '，', '；'])
                    || !matches!(Self::parse_apps(app), Ok(v) if v.len() == 1)
            })
        {
            return Err("剪贴板排除应用设置无效");
        }
        Ok(())
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    pub(crate) fn excludes(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        let ext = if cfg!(windows) { ".exe" } else { ".app" };
        let name = name.strip_suffix(ext).unwrap_or(&name);
        self.skip_apps.iter().any(|app| {
            let app = app.trim().to_lowercase();
            app.strip_suffix(ext).unwrap_or(&app) == name
        })
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    pub(crate) fn recording(&self) -> bool {
        self.size != 0 && !self.paused
    }
}

pub const MAX_SELECTION: usize = 20;
pub const MAX_TEXT_BYTES: usize = 256 * 1024;
pub const SEPARATOR: &str = if cfg!(windows) { "\r\n" } else { "\n" };

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Copy(u64),
    Merge(Vec<u64>),
    SendText(String),
    /// Ordered history IDs, resolved in the current session only.
    SendSelection(Vec<u64>),
    Pin(u64, bool),
    Remove(u64),
    Clear,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ImageProgress {
    Sending(u8),
    Receiving(u8),
}

#[derive(Clone, Default)]
pub struct View {
    pub entries: Arc<[Entry]>,
    pub image_progress: Option<ImageProgress>,
    pub peer_accepts: Option<bool>,
    pub peer_images: bool,
    pub peer_files: bool,
    /// Older peers advertise file reception only. Absence does not deny a transfer.
    pub peer_sends_files: Option<bool>,
    pub peer_history_only: bool,
    pub send_notice: Option<&'static str>,
    pub warning: Option<&'static str>,
    pub notice: Option<&'static str>,
}

#[derive(Clone)]
pub struct Entry {
    pub id: u64,
    pub received: bool,
    pub temporary: bool,
    pub pinned: bool,
    pub at_ms: u64,
    pub bytes: usize,
    pub preview: Arc<str>,
    pub thumbnail: Option<Arc<[u8]>>,
    text: Option<Arc<str>>,
}

impl Entry {
    pub fn matches(&self, lowercase_query: &str) -> bool {
        self.match_offset(lowercase_query).is_some()
    }

    /// Byte offset of a match in the original text. The renderer can show
    /// context without retaining a second copy of potentially private text.
    pub fn match_offset(&self, query: &str) -> Option<usize> {
        if query.is_empty() {
            return Some(0);
        }
        let text = self.text.as_deref().unwrap_or(&self.preview);
        if let Some(offset) = text.find(query) {
            return Some(offset);
        }
        let direction = if self.received {
            ["接收", "received"]
        } else {
            ["发送", "sent"]
        };
        if direction[0].contains(query)
            || direction[1] == query
            || (self.pinned
                && ("收藏".contains(query) || matches!(query, "favorite" | "favorites")))
            || (self.temporary && ("临时".contains(query) || query == "temporary"))
            || (self.thumbnail.is_some() && matches!(query, "image" | "images"))
        {
            return Some(0);
        }
        // Chinese text, numbers and punctuation normally need no conversion.
        if !query.chars().any(|c| c.is_lowercase() || c == '\u{307}') {
            return None;
        }
        let target = text.to_lowercase().find(query)?;
        if text.is_ascii() {
            return Some(target);
        }
        // A Unicode lower-case mapping may expand in bytes (e.g. İ), so
        // the offset in the searchable string need not be a UTF-8 boundary
        // or the matching position in the original string.
        let mut next = 0;
        text.char_indices().find_map(|(i, c)| {
            next += c.to_lowercase().map(char::len_utf8).sum::<usize>();
            (next > target).then_some(i)
        })
    }

    pub fn excerpt(&self, offset: usize) -> String {
        let Some(text) = self
            .text
            .as_deref()
            .filter(|s| offset > 12 && offset <= s.len())
        else {
            return self.preview.to_string();
        };
        let pos = text.floor_char_boundary(offset);
        let Some((start, _)) = text[..pos].char_indices().rev().nth(11) else {
            return self.preview.to_string();
        };
        let mut excerpt = String::new();
        if start > 0 {
            excerpt.push('…');
        }
        excerpt.extend(
            text[start..]
                .chars()
                .take(160)
                .map(|c| if c.is_control() { ' ' } else { c }),
        );
        excerpt
    }
}

const FILE: &str = "clipboard-recent.enc";

/// Also usable by the settings owner when storage is disabled while offline.
pub fn remove_saved(profile: &Path) -> std::io::Result<()> {
    if !profile.is_absolute() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    match std::fs::remove_file(profile.join(FILE)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux", windows)))]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_exclusions_are_local_and_bounded() {
        let mut cfg: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(cfg, Settings::default());
        assert!(!cfg.save);
        assert_eq!(cfg.keep_days, 0);
        cfg.keep_days = 2;
        assert!(cfg.validate().is_err());
        cfg = serde_json::from_str(r#"{"keepDays":365}"#).unwrap();
        assert_eq!(cfg.keep_days, 365);
        cfg.skip_apps = Settings::parse_apps("Vault, vault；My Notes, com.example.Notes").unwrap();
        assert!(cfg.validate().is_ok());
        assert_eq!(cfg.skip_apps.len(), 3);
        assert!(cfg.excludes(if cfg!(windows) {
            "VAULT.EXE"
        } else {
            "Vault.app"
        }));
        assert!(cfg.excludes("my notes"));
        assert!(cfg.excludes("com.example.notes"));
        assert!(!cfg.excludes("OtherVault"));
        assert!(Settings::parse_apps("/path/to/vault").is_err());
        let too_many = (0..31).map(|n| n.to_string()).collect::<Vec<_>>().join(",");
        assert!(Settings::parse_apps(&too_many).is_err());
    }
}
