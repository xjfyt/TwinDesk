//! Current user's XDG autostart entry. Queries never create directories.
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

const HEAD: &str = "[Desktop Entry]\nType=Application\nName=TwinDesk\nTerminal=false\nX-TwinDesk-Managed=true\nExec=\"";
const TAIL: &str = "\" --login\n";
const MARKER: &str = "X-TwinDesk-Checksum=";
const INVALID: &str = "启动项路径不可用";
const FOREIGN: &str = "同名启动项已被修改，请在系统设置中管理";
const MOVED: &str = "启动项指向旧位置，请关闭后重新开启";
const IO_ERROR: &str = "无法读写用户启动项，请检查权限";

#[cfg(target_os = "linux")]
pub(super) fn translated(text: &str, english: bool) -> &str {
    if !english {
        return text;
    }
    match text {
        INVALID => "The autostart path is unavailable.",
        FOREIGN => "An existing startup entry was modified. Manage it in system settings.",
        MOVED => "The startup entry points to an older location. Turn it off and on again.",
        IO_ERROR => "Cannot access your startup entry. Check directory permissions.",
        _ => text,
    }
}

fn entry(exe: &str) -> Result<String, String> {
    // First escape Exec arguments, then escape backslashes for a desktop
    // string. No shell, command expansion, or desktop field codes.
    if !exe.starts_with('/') || exe.chars().any(|ch| ch.is_control() || ch == '=') {
        return Err(INVALID.into());
    }
    let mut text = HEAD.to_string();
    for ch in exe.chars() {
        match ch {
            '\\' => text.push_str(r"\\\\"),
            '"' | '`' | '$' => {
                text.push_str(r"\\");
                text.push(ch);
            }
            '%' => text.push_str("%%"),
            other => text.push(other),
        }
    }
    text.push_str(TAIL);
    Ok(marked(&text))
}

// Detect manual edits even if the managed marker and file name survived.
fn marked(text: &str) -> String {
    format!("{text}{MARKER}{:x}\n", Sha256::digest(text.as_bytes()))
}

struct Startup {
    file: PathBuf,
    expected: String,
}

impl Startup {
    fn new(config: &Path, exe: &str) -> Result<Self, String> {
        if !config.is_absolute() {
            return Err(INVALID.into());
        }
        Ok(Self {
            file: config.join("autostart/io.github.xjfyt.TwinDesk.desktop"),
            expected: entry(exe)?,
        })
    }

    fn status(&self) -> Result<(bool, Option<&'static str>), String> {
        let parent = self.file.parent().ok_or(INVALID)?;
        match parent.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(FOREIGN.into()),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok((false, None)),
            Err(_) => return Err(IO_ERROR.into()),
        }
        let meta = match self.file.symlink_metadata() {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok((false, None)),
            Err(_) => return Err(IO_ERROR.into()),
        };
        if !meta.is_file() || meta.len() > 32 * 1024 {
            return Err(FOREIGN.into());
        }
        let body = fs::read_to_string(&self.file).map_err(|_| IO_ERROR)?;
        if body == self.expected {
            return Ok((true, None));
        }
        if let Some((text, _)) = body.rsplit_once(MARKER)
            && text.starts_with(HEAD)
            && text.ends_with(TAIL)
            && marked(text) == body
        {
            return Ok((true, Some(MOVED)));
        }
        Err(FOREIGN.into())
    }

    fn set(&self, enabled: bool) -> Result<(), String> {
        if self.status()?.0 == enabled {
            return Ok(());
        }
        if !enabled {
            return fs::remove_file(&self.file).map_err(|_| IO_ERROR.to_owned());
        }
        let parent = self.file.parent().ok_or(INVALID)?;
        fs::create_dir_all(parent).map_err(|_| IO_ERROR)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|_| IO_ERROR)?;
        tmp.write_all(self.expected.as_bytes())
            .map_err(|_| IO_ERROR)?;
        tmp.as_file().sync_all().map_err(|_| IO_ERROR)?;
        tmp.persist_noclobber(&self.file).map_err(|_| IO_ERROR)?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn current() -> Result<Startup, String> {
    let config = dirs::config_dir().ok_or(INVALID)?;
    let exe = std::env::current_exe().map_err(|_| INVALID)?;
    Startup::new(&config, exe.to_str().ok_or(INVALID)?)
}

#[cfg(target_os = "linux")]
pub(super) fn login() -> Result<(bool, Option<&'static str>), String> {
    current()?.status()
}

#[cfg(target_os = "linux")]
pub(super) fn set_login(enabled: bool) -> Result<(), String> {
    current()?.set(enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_entry_quotes_and_tracks_only_its_own_file() {
        let root = tempfile::tempdir().unwrap();
        let app = Startup::new(root.path(), "/test/a b%f/\"$`\\中").unwrap();
        assert!(!root.path().join("autostart").exists());
        assert_eq!(app.status().unwrap(), (false, None));
        assert!(!root.path().join("autostart").exists());
        assert!(
            app.expected
                .contains(r#"Exec="/test/a b%%f/\\"\\$\\`\\\\中" --login"#)
        );
        assert!(entry("/path\nHidden=true").is_err());
        assert!(entry("relative").is_err());
        app.set(true).unwrap();
        assert_eq!(app.status().unwrap(), (true, None));
        let moved = Startup::new(root.path(), "/new/path").unwrap();
        assert_eq!(moved.status().unwrap(), (true, Some(MOVED)));
        moved.set(false).unwrap();
        assert!(!app.file.exists());
        fs::write(&app.file, app.expected.replace("/test/", "/edited/")).unwrap();
        assert!(app.set(false).is_err());
        fs::write(&app.file, "unmanaged").unwrap();
        assert!(app.set(true).is_err() && app.set(false).is_err());
        assert_eq!(fs::read_to_string(&app.file).unwrap(), "unmanaged");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_to_another_file() {
        let root = tempfile::tempdir().unwrap();
        let app = Startup::new(root.path(), "/test/app").unwrap();
        let target = root.path().join("other");
        fs::create_dir_all(app.file.parent().unwrap()).unwrap();
        fs::write(&target, &app.expected).unwrap();
        std::os::unix::fs::symlink(&target, &app.file).unwrap();
        assert!(app.set(false).is_err());
        assert!(target.is_file() && app.file.is_symlink());
    }
}
