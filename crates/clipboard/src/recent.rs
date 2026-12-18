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
    pub paused: bool,
    pub to_top: bool,
    pub save: bool,
    pub skip_apps: Vec<String>,
    pub max_kb: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            size: 20,
            paused: false,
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
        if self.size > 100 || !matches!(self.max_kb, 16 | 64 | 256) {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Copy(u64),
    Pin(u64, bool),
    Remove(u64),
    Clear,
}

#[derive(Clone, Default)]
pub struct View {
    pub entries: Arc<[Entry]>,
    pub warning: Option<&'static str>,
    pub notice: Option<&'static str>,
}

#[derive(Clone)]
pub struct Entry {
    pub id: u64,
    pub received: bool,
    pub pinned: bool,
    pub at_ms: u64,
    pub bytes: usize,
    pub preview: Arc<str>,
    pub thumbnail: Option<Arc<[u8]>>,
    text: Option<Arc<str>>,
}

impl Entry {
    /// The UI can search beyond the preview without copying entire items
    /// into its render tree or sending a query to another machine.
    pub fn matches(&self, lowercase_query: &str) -> bool {
        lowercase_query.is_empty()
            || self
                .text
                .as_deref()
                .unwrap_or(&self.preview)
                .to_lowercase()
                .contains(lowercase_query)
            || (if self.received { "接收" } else { "发送" }).contains(lowercase_query)
            || (self.pinned && "收藏".contains(lowercase_query))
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
