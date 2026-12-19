use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs::{self, File},
    path::{Path, PathBuf},
};
use twindesk_core::crossing::Side;

// Same family/side order as the two rows in the keyboard preferences.
pub const RETURN_KEYS: [[&str; 3]; 4] = [
    ["AltRight", "AltLeft", "Alt"],
    ["ControlRight", "ControlLeft", "Control"],
    ["ShiftRight", "ShiftLeft", "Shift"],
    ["MetaRight", "MetaLeft", "Meta"],
];

/// Local restrictions on the independent tablet slot. A true flag only
/// follows the desktop setting, it cannot grant a disabled direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TabletSharing {
    pub send_clip: bool,
    pub receive_clip: bool,
    pub pictures: bool,
    pub send_files: bool,
    pub receive_files: bool,
}

impl Default for TabletSharing {
    fn default() -> Self {
        Self {
            send_clip: true,
            receive_clip: true,
            pictures: true,
            send_files: true,
            receive_files: true,
        }
    }
}

/// Preferences apply only to an authenticated peer. Stored choices override
/// the defaults, including explicit `false` values from older profiles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Preferences {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub device_name: String,
    pub theme: u8,
    pub simple_style: bool,
    pub accent: u8,
    pub language: u8,
    pub setup_complete: bool,
    pub auto_update: bool,
    pub auto_download: bool,
    pub auto_reconnect: bool,
    pub direct_only: bool,
    pub multi_device: bool,
    pub tablet_sharing: TabletSharing,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip_targets: Option<crate::ClipTargets>,
    pub device: crate::device::Settings,
    pub folders: crate::folders::Settings,
    pub recent: crate::recent::Settings,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sharing_peer: Option<String>,
    pub keep_running: bool,
    pub gestures: bool,
    pub input_source: bool,
    pub save_history: bool,
    pub touch_id: bool,
    pub mouse: bool,
    pub keyboard: bool,
    pub drive: bool,
    pub driven: bool,
    pub side: Side,
    pub companion_side: Side,
    /// Pair generations of the main computer and tablet, never device names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tablet_edge: Option<[[u8; 32]; 2]>,
    pub along: i32,
    pub resistance_px: u16,
    pub hotkey: String,
    pub speed: u16,
    pub scroll_speed: u16,
    pub reverse_scroll: bool,
    pub swap_ctrl_cmd: bool,
    pub take_back: bool,
    pub stay_fullscreen: bool,
    pub stay_apps: Vec<String>,
    pub corner_percent: u8,
    pub crossing_modifier: u8,
    pub dwell_ms: u16,
    pub cooldown_ms: u16,
    pub shake_home: bool,
    pub shake_level: u8,
    pub reverse_horizontal: Option<bool>,
    pub hotkey_switch: u8,
    pub emergency_keys: String,
    pub modifier_map: [u8; 8],
    pub copy_shortcut: String,
    pub paste_shortcut: String,
    pub clipboard: bool,
    pub send_clip: bool,
    pub receive_clip: bool,
    pub pictures: bool,
    pub instant: bool,
    pub send_files: bool,
    pub receive_files: bool,
    pub edge_drag: bool,
    pub history_shortcut: bool,
    pub file_shortcuts: bool,
    // Existing profiles never opted in to sending ordinary file copies.
    #[serde(default)]
    pub file_clipboard: bool,
    pub directory: PathBuf,
}

impl Default for Preferences {
    fn default() -> Self {
        let directory = dirs::download_dir()
            .or_else(dirs::home_dir)
            .map(|p| p.join("TwinDesk"))
            .unwrap_or_default();
        Self {
            device_name: String::new(),
            theme: 0,
            simple_style: false,
            accent: 13,
            language: 0,
            setup_complete: false,
            auto_update: false,
            auto_download: false,
            auto_reconnect: true,
            direct_only: false,
            multi_device: true,
            tablet_sharing: Default::default(),
            clip_targets: None,
            device: Default::default(),
            folders: Default::default(),
            recent: Default::default(),
            sharing_peer: None,
            keep_running: true,
            gestures: true,
            input_source: true,
            save_history: true,
            touch_id: false,
            mouse: true,
            keyboard: true,
            drive: true,
            driven: true,
            companion_side: Side::Right,
            tablet_edge: None,
            side: if cfg!(windows) {
                Side::Left
            } else {
                Side::Right
            },
            along: 0,
            resistance_px: 120,
            hotkey: "AltRight".into(),
            speed: 100,
            scroll_speed: 100,
            reverse_scroll: false,
            swap_ctrl_cmd: true,
            take_back: true,
            stay_fullscreen: false,
            stay_apps: Vec::new(),
            corner_percent: 0,
            crossing_modifier: 0,
            dwell_ms: 150,
            cooldown_ms: 250,
            shake_home: true,
            shake_level: 1,
            reverse_horizontal: None,
            hotkey_switch: 0,
            emergency_keys: "Control+Alt+Command+Escape".into(),
            modifier_map: [0; 8],
            copy_shortcut: "Control+Alt+C".into(),
            paste_shortcut: "Control+Alt+V".into(),
            clipboard: true,
            send_clip: true,
            receive_clip: true,
            pictures: true,
            instant: true,
            send_files: true,
            receive_files: directory.is_absolute(),
            edge_drag: !cfg!(target_os = "linux"),
            history_shortcut: false,
            file_shortcuts: false,
            file_clipboard: true,
            directory,
        }
    }
}

impl Preferences {
    // Leave room for " · Tablet" and " · 2" within the wire name limit.
    pub const MAX_DEVICE_NAME: usize = 54;

    pub fn valid_device_name(name: &str) -> bool {
        name.chars().count() <= Self::MAX_DEVICE_NAME
            && name == name.trim()
            && !name.contains(['\u{061c}', '\u{200e}', '\u{200f}', '\u{2028}', '\u{2029}'])
            && twindesk_session::display_name(name, "") == name
    }

    pub(crate) fn local_name(&self, companion: bool) -> Result<String> {
        let override_name = env::var("TWINDESK_NAME").ok();
        let name = if companion && override_name.is_none() {
            // The extra session shares only the public label. Its own
            // settings, grants and pairing identity stay independent.
            #[derive(Deserialize)]
            struct Label {
                #[serde(default, rename = "deviceName")]
                name: String,
            }
            match fs::read(profile_dir()?.join("settings.json")) {
                Ok(bytes) => serde_json::from_slice::<Label>(&bytes)?.name,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(e) => return Err(e).context("无法读取本机名称"),
            }
        } else {
            self.device_name.clone()
        };
        ensure!(Self::valid_device_name(&name), "本机名称无效");
        Ok(resolve_name(override_name, name, companion, || {
            hostname::get().ok()?.into_string().ok()
        }))
    }

    pub fn return_key(&self) -> Option<(usize, usize)> {
        RETURN_KEYS.iter().enumerate().find_map(|(family, keys)| {
            keys.iter()
                .position(|&key| key == self.hotkey)
                .map(|side| (family, side))
        })
    }

    pub fn recommended_sharing(&self) -> bool {
        self.mouse
            && self.keyboard
            && self.drive
            && self.driven
            && self.send_files
            && self.receive_files
            && (cfg!(target_os = "linux") || self.edge_drag)
    }

    pub fn enable_recommended_sharing(&mut self) {
        self.mouse = true;
        self.keyboard = true;
        self.drive = true;
        self.driven = true;
        self.send_files = true;
        self.receive_files = self.directory.is_absolute();
        if !cfg!(target_os = "linux") {
            self.edge_drag = true;
        }
    }

    pub(crate) fn input(&self) -> twindesk_input::Settings {
        twindesk_input::Settings {
            enabled: self.mouse,
            keyboard: self.keyboard,
            gestures: self.gestures,
            input_source: self.input_source,
            drive: self.drive,
            driven: self.driven,
            side: self.side,
            along: self.along,
            resistance_px: self.resistance_px,
            hotkey: self
                .return_key()
                .map_or("AltRight", |(family, side)| RETURN_KEYS[family][side]),
            speed: self.speed,
            scroll_speed: self.scroll_speed,
            reverse_scroll: self.reverse_scroll,
            swap_ctrl_cmd: self.swap_ctrl_cmd,
            take_back: self.take_back,
            stay_fullscreen: self.stay_fullscreen,
            stay_apps: self.stay_apps.clone(),
            corner_percent: self.corner_percent.min(20),
            crossing_modifier: match self.crossing_modifier {
                1 => "Alt",
                2 => "Control",
                3 => "Shift",
                4 => "Command",
                _ => "",
            },
            dwell_ms: self.dwell_ms.min(1000),
            cooldown_ms: self.cooldown_ms.min(2000),
            shake_home: self.shake_home,
            shake_level: match self.shake_level {
                0 => "gentle",
                2 => "firm",
                _ => "normal",
            },
            reverse_horizontal: self.reverse_horizontal.unwrap_or(self.reverse_scroll),
            hotkey_switch: self.hotkey_switch,
            emergency_keys: self.emergency_keys.clone(),
            modifier_map: self.modifier_map,
        }
    }
    pub(crate) fn clipboard(&self) -> twindesk_clipboard::Settings {
        twindesk_clipboard::Settings {
            targets: self.clip_targets,
            ..self.base_clipboard()
        }
    }
    // The invitation pins master permissions. The target filter may
    // change live, even when the underlying permission is currently off.
    pub(crate) fn base_clipboard(&self) -> twindesk_clipboard::Settings {
        twindesk_clipboard::Settings {
            targets: None,
            recent: self.recent.clone(),
            enabled: self.clipboard,
            send: self.send_clip,
            receive: self.receive_clip,
            pictures: self.pictures,
            instant: self.instant,
            files: self.file_clipboard && self.send_files,
            receive_files: self.file_clipboard && self.receive_files,
        }
    }
    pub(crate) fn folder_settings(&self) -> crate::folders::Settings {
        self.folders.effective(self.send_files, self.receive_files)
    }

    // Directory access and notification forwarding belong to the approved
    // peer. Never migrate these grants to another pairing via a stale form.
    pub(crate) fn revoke_shares(&mut self) {
        self.tablet_edge = None;
        self.sharing_peer = None;
        self.device = crate::device::Settings {
            share_status: self.device.share_status,
            ..Default::default()
        };
        self.folders = Default::default();
    }
    pub(crate) fn files(&self) -> twindesk_files::Settings {
        let mut settings = self.base_files();
        settings.auto_copy &= self.clip_targets.unwrap_or_default().includes(false);
        settings
    }
    pub(crate) fn base_files(&self) -> twindesk_files::Settings {
        twindesk_files::Settings {
            send: self.send_files,
            receive: self.receive_files,
            copy: self.send_files && self.clipboard && self.send_clip,
            paste: self.receive_files && self.clipboard && self.receive_clip,
            auto_copy: self.file_clipboard,
            auto_paste: self.file_clipboard
                && self.receive_files
                && self.clipboard
                && self.receive_clip,
            directory: self.directory.clone(),
        }
    }
    pub fn edge_drag_supported(&self) -> bool {
        !cfg!(target_os = "linux")
            || (std::env::var_os("DISPLAY").is_some_and(|s| !s.is_empty())
                && !std::env::var_os("WAYLAND_DISPLAY").is_some_and(|s| !s.is_empty())
                && !std::env::var("XDG_SESSION_TYPE")
                    .is_ok_and(|s| s.eq_ignore_ascii_case("wayland")))
    }

    pub(crate) fn drag(&self) -> twindesk_drag::Settings {
        // A one-way mouse route can carry files in both directions: the
        // driver can pick up files on the driven desktop on the way home.
        let enabled = self.edge_drag_supported()
            && self.edge_drag
            && self.mouse
            && (self.drive || self.driven);
        twindesk_drag::Settings {
            send: enabled && self.send_files,
            receive: enabled
                && self.receive_files
                && (!cfg!(target_os = "linux") || (self.driven && self.directory.is_absolute())),
            #[cfg(target_os = "linux")]
            directory: self.directory.clone(),
        }
    }
    pub(crate) fn load(dir: &Path) -> Result<Self> {
        let prefs = match fs::read(dir.join("settings.json")) {
            Ok(bytes) => {
                let mut prefs: Self =
                    serde_json::from_slice(&bytes).context("设置文件损坏，请检查 settings.json")?;
                // A change made in the device settings UI binds the grants to
                // sharingPeer. Only migrate an unbound, complete legacy default
                // block. Respect sparse/manual settings and subsequent opt-outs.
                if prefs.sharing_peer.is_none()
                    && prefs.device
                        == (crate::device::Settings {
                            share_status: false,
                            ..Default::default()
                        })
                    && let Ok(raw) = serde_json::from_slice::<serde_json::Value>(&bytes)
                    && raw.get("statusDefaultApplied").is_none()
                    && let Some(device) = raw["device"].as_object()
                    && [
                        "shareStatus",
                        "allowAudio",
                        "allowPower",
                        "shareWake",
                        "wakeAddresses",
                        "sendNotifications",
                        "receiveNotifications",
                        "sendApps",
                        "receiveApps",
                    ]
                    .iter()
                    .all(|key| device.contains_key(*key))
                {
                    prefs.device.share_status = true;
                }
                prefs
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e).context("无法读取设置文件"),
        };
        prefs.validate()?;
        Ok(prefs)
    }
    fn validate(&self) -> Result<()> {
        ensure!(Self::valid_device_name(&self.device_name), "本机名称无效");
        self.recent.validate().map_err(anyhow::Error::msg)?;
        ensure!(
            !self.receive_files || self.directory.is_absolute(),
            "请先选择有效的接收文件夹"
        );
        ensure!(self.along.unsigned_abs() <= 100000, "屏幕偏移量超出范围");
        ensure!(self.resistance_px <= 400, "边缘阻力超出范围");
        ensure!(self.return_key().is_some(), "无效的返回键");
        ensure!(
            (25..=400).contains(&self.speed) && (25..=400).contains(&self.scroll_speed),
            "指针或滚动速度超出范围"
        );
        Ok(())
    }
    pub(crate) fn save(&self, dir: &Path) -> Result<()> {
        self.validate()?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        // Keep migration metadata on disk, outside runtime preference
        // comparisons. Never re-enable a later opt-out after forgetting a peer.
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Saved<'a> {
            #[serde(flatten)]
            settings: &'a Preferences,
            status_default_applied: bool,
        }
        serde_json::to_writer_pretty(
            &mut tmp,
            &Saved {
                settings: self,
                status_default_applied: true,
            },
        )?;
        tmp.as_file().sync_all()?;
        tmp.persist(dir.join("settings.json"))?;
        Ok(())
    }
}

fn resolve_name(
    override_name: Option<String>,
    name: String,
    companion: bool,
    hostname: impl FnOnce() -> Option<String>,
) -> String {
    let raw = override_name
        .or_else(|| (!name.is_empty()).then_some(name))
        .or_else(hostname)
        .unwrap_or_default();
    let mut label = twindesk_session::display_name(&raw, "TwinDesk");
    if companion {
        label = label.chars().take(60).collect();
        label.push_str(" · 2");
    }
    label
}

pub(crate) fn profile_dir() -> Result<PathBuf> {
    let dir = env::var_os("TWINDESK_PROFILE")
        .map(PathBuf::from)
        .or_else(|| dirs::data_local_dir().map(|p| p.join("TwinDesk-Rust")))
        .context("找不到用户数据目录")?;
    ensure!(dir.is_absolute(), "TWINDESK_PROFILE 需要绝对路径");
    Ok(dir)
}

pub(crate) fn profile(companion: bool) -> Result<(PathBuf, File)> {
    let mut dir = profile_dir()?;
    if companion {
        dir.push("file-peer");
    }
    lock_profile(dir)
}

pub(super) fn lock_profile(dir: PathBuf) -> Result<(PathBuf, File)> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .recursive(true)
        .create(&dir)
        .context("无法创建用户数据目录")?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("desktop.lock"))
        .context("无法打开配置锁")?;
    lock.try_lock()
        .context("此配置目录正在被另一个 TwinDesk 实例使用")?;
    Ok((dir, lock))
}

pub(crate) fn helper() -> PathBuf {
    if let Some(path) = env::var_os("TWINDESK_HELPER")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return path;
    }
    let name = if cfg!(windows) {
        "macshare-winhelper.exe"
    } else if cfg!(target_os = "linux") {
        "macshare-linuxhelper"
    } else {
        "macshare-helper"
    };
    let Ok(exe) = env::current_exe() else {
        return PathBuf::new();
    };
    let Some(bin) = exe.parent() else {
        return PathBuf::new();
    };
    let bundled = bin.join("helpers").join(name);
    if !bundled.exists()
        && matches!(
            bin.file_name().and_then(|n| n.to_str()),
            Some("debug" | "release")
        )
        && let Some(target) = bin.parent()
    {
        return target.join("helpers").join(name);
    }
    bundled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_name_is_optional_and_never_changes_pairing_grants() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("settings.json"), "{}").unwrap();
        let mut p = Preferences::load(dir.path()).unwrap();
        assert!(p.device_name.is_empty());
        p.sharing_peer = Some("paired".into());
        p.device_name = "工作台 🖱".into();
        p.save(dir.path()).unwrap();
        assert_eq!(Preferences::load(dir.path()).unwrap(), p);
        for invalid in ["x\ny", "x\u{202e}y", "x\u{2028}y", "\u{200f}", " x", " "] {
            assert!(!Preferences::valid_device_name(invalid));
        }
        assert!(Preferences::valid_device_name(&"界".repeat(54)));
        p.device_name = "界".repeat(55);
        assert!(p.save(dir.path()).is_err());
        assert_eq!(
            Preferences::load(dir.path()).unwrap().device_name,
            "工作台 🖱"
        );
    }

    #[test]
    fn public_name_prefers_environment_then_profile_then_hostname() {
        let host = || Some("host".into());
        assert_eq!(resolve_name(None, String::new(), false, host), "host");
        assert_eq!(resolve_name(None, "工作台".into(), false, host), "工作台");
        assert_eq!(
            resolve_name(Some("external".into()), "工作台".into(), true, host),
            "external · 2"
        );
        let long = resolve_name(None, String::new(), true, || Some("界".repeat(70)));
        assert_eq!(long.chars().count(), 64);
        assert!(long.ends_with(" · 2"));
    }

    #[test]
    fn system_copy_is_independent_of_custom_hotkeys_and_respects_directions() {
        let mut p = Preferences::default();
        assert!(p.clipboard && p.pictures && p.device.share_status && p.file_clipboard);
        assert!(!p.file_shortcuts);
        assert!(p.clipboard().files);
        p.send_files = false;
        assert!(!p.clipboard().files);
        assert_eq!(p.files().auto_paste, p.receive_files);
        p.receive_clip = false;
        assert!(!p.files().auto_paste);
        p.device.share_status = false;
        p.revoke_shares();
        assert!(!p.device.share_status);
    }

    #[test]
    fn upgrade_preserves_opt_out_and_never_silently_starts_copying_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let raw = r#"{"clipboard":false,"pictures":false,"fileShortcuts":true,"device":{"shareStatus":false}}"#;
        fs::write(&path, raw).unwrap();
        let mut p = Preferences::load(dir.path()).unwrap();
        assert!(!p.clipboard && !p.pictures && !p.device.share_status);
        assert!(p.file_shortcuts && !p.file_clipboard);
        assert_eq!(fs::read_to_string(path).unwrap(), raw);
        p.file_clipboard = true;
        p.save(dir.path()).unwrap();
        assert_eq!(Preferences::load(dir.path()).unwrap(), p);
    }

    #[test]
    fn migrates_only_old_unbound_device_defaults_and_remembers_later_opt_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut old = serde_json::to_value(Preferences::default()).unwrap();
        old["device"]["shareStatus"] = false.into();
        let load = |value: &serde_json::Value| {
            fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
            Preferences::load(dir.path()).unwrap()
        };
        let mut upgraded = load(&old);
        assert_eq!(upgraded.device, crate::device::Settings::default());
        upgraded.device.share_status = false;
        upgraded.revoke_shares();
        upgraded.save(dir.path()).unwrap();
        assert!(!Preferences::load(dir.path()).unwrap().device.share_status);
        old["sharingPeer"] = "paired".into();
        assert!(!load(&old).device.share_status);
        old.as_object_mut().unwrap().remove("sharingPeer");
        old["device"]["allowPower"] = true.into();
        assert!(!load(&old).device.share_status);
    }

    #[test]
    fn multi_device_discovery_defaults_on_but_respects_existing_opt_out() {
        let p: Preferences = serde_json::from_str("{}").unwrap();
        assert!(p.multi_device);
        let p: Preferences = serde_json::from_str(r#"{"multiDevice":false}"#).unwrap();
        assert!(!p.multi_device);
    }

    #[test]
    fn direct_mode_is_opt_in_and_persists_separately_from_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        let mut prefs = Preferences::load(dir.path()).unwrap();
        assert!(!prefs.direct_only);
        prefs.direct_only = true;
        prefs.auto_reconnect = false;
        prefs.save(dir.path()).unwrap();
        let prefs = Preferences::load(dir.path()).unwrap();
        assert!(prefs.direct_only && !prefs.auto_reconnect);
    }

    #[test]
    fn upgrade_reconnects_by_default_but_keeps_disabled_preference() {
        let dir = tempfile::tempdir().unwrap();
        for (raw, enabled) in [
            (r#"{"setupComplete":true}"#, true),
            (r#"{"autoReconnect":false}"#, false),
        ] {
            fs::write(dir.path().join("settings.json"), raw).unwrap();
            let prefs = Preferences::load(dir.path()).unwrap();
            assert_eq!(prefs.auto_reconnect, enabled);
            assert!(!prefs.direct_only);
            prefs.save(dir.path()).unwrap();
            assert_eq!(
                Preferences::load(dir.path()).unwrap().auto_reconnect,
                enabled
            );
        }
    }

    #[test]
    fn missing_file_returns_defaults_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = Preferences::load(dir.path()).unwrap();
        assert_eq!(prefs, Preferences::default());
        assert!(prefs.clipboard && prefs.device.share_status);
        assert!(!dir.path().join("settings.json").exists());
    }

    #[test]
    fn corrupt_file_reports_the_settings_context() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("settings.json"), "{not json").unwrap();
        let error = Preferences::load(dir.path()).unwrap_err().to_string();
        assert!(
            error.contains("设置文件损坏，请检查 settings.json"),
            "{error}"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("settings.json")).unwrap(),
            "{not json"
        );
    }
}
