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

/// Preferences apply only to an authenticated peer. Stored choices override
/// the defaults, including explicit `false` values from older profiles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Preferences {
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
    pub along: i32,
    pub resistance_px: u16,
    pub hotkey: String,
    pub speed: u16,
    pub scroll_speed: u16,
    pub reverse_scroll: bool,
    pub swap_ctrl_cmd: bool,
    pub take_back: bool,
    pub stay_fullscreen: bool,
    pub clipboard: bool,
    pub send_clip: bool,
    pub receive_clip: bool,
    pub pictures: bool,
    pub instant: bool,
    pub send_files: bool,
    pub receive_files: bool,
    pub edge_drag: bool,
    pub file_shortcuts: bool,
    pub directory: PathBuf,
}

impl Default for Preferences {
    fn default() -> Self {
        let directory = dirs::download_dir()
            .or_else(dirs::home_dir)
            .map(|p| p.join("TwinDesk"))
            .unwrap_or_default();
        Self {
            keep_running: true,
            gestures: true,
            input_source: true,
            save_history: true,
            touch_id: false,
            mouse: true,
            keyboard: true,
            drive: true,
            driven: true,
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
            clipboard: false,
            send_clip: true,
            receive_clip: true,
            pictures: false,
            instant: true,
            send_files: true,
            receive_files: directory.is_absolute(),
            edge_drag: true,
            file_shortcuts: false,
            directory,
        }
    }
}

impl Preferences {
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
            && self.edge_drag
    }

    pub fn enable_recommended_sharing(&mut self) {
        self.mouse = true;
        self.keyboard = true;
        self.drive = true;
        self.driven = true;
        self.send_files = true;
        self.receive_files = self.directory.is_absolute();
        self.edge_drag = true;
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
        }
    }
    pub(crate) fn clipboard(&self) -> twindesk_clipboard::Settings {
        twindesk_clipboard::Settings {
            enabled: self.clipboard,
            send: self.send_clip,
            receive: self.receive_clip,
            pictures: self.pictures,
            instant: self.instant,
        }
    }
    pub(crate) fn files(&self) -> twindesk_files::Settings {
        twindesk_files::Settings {
            send: self.send_files,
            receive: self.receive_files,
            copy: self.send_files && self.clipboard && self.send_clip,
            paste: self.receive_files && self.clipboard && self.receive_clip,
            directory: self.directory.clone(),
        }
    }
    pub(crate) fn drag(&self) -> twindesk_drag::Settings {
        // A one-way mouse route can carry files in both directions: the
        // driver can pick up files on the driven desktop on the way home.
        let enabled = self.edge_drag && self.mouse && (self.drive || self.driven);
        twindesk_drag::Settings {
            send: enabled && self.send_files,
            receive: enabled && self.receive_files,
        }
    }
    pub(crate) fn load(dir: &Path) -> Result<Self> {
        let prefs = match File::open(dir.join("settings.json")) {
            Ok(file) => {
                serde_json::from_reader(file).context("设置文件损坏，请检查 settings.json")?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e).context("无法读取设置文件"),
        };
        prefs.validate()?;
        Ok(prefs)
    }
    fn validate(&self) -> Result<()> {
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
        serde_json::to_writer_pretty(&mut tmp, self)?;
        tmp.as_file().sync_all()?;
        tmp.persist(dir.join("settings.json"))?;
        Ok(())
    }
}

pub(crate) fn profile_dir() -> Result<PathBuf> {
    let dir = env::var_os("TWINDESK_PROFILE")
        .map(PathBuf::from)
        .or_else(|| dirs::data_local_dir().map(|p| p.join("TwinDesk-Rust")))
        .context("找不到用户数据目录")?;
    ensure!(dir.is_absolute(), "TWINDESK_PROFILE 需要绝对路径");
    Ok(dir)
}

pub(crate) fn profile() -> Result<(PathBuf, File)> {
    let dir = profile_dir()?;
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
