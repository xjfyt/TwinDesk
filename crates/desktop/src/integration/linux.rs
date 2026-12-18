//! Opt-in, user-level file manager actions. No MIME associations or desktop
//! defaults. Both launchers deliver separate paths via the common inbox.
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
};

const INVALID: &str = "无法确定当前用户的分享目录或程序路径";
const FOREIGN: &str = "已有同名分享入口或目录不安全，请检查 Nautilus 和 Thunar 配置";
const MOVED: &str = "分享入口不完整或指向旧位置，请重新开启";
const ACCESS: &str = "无法读写分享入口，请检查用户目录权限";
const MARK: &str = "# TwinDesk-Send-v1 sha256=";
const SCRIPT: &str = r#"#!/bin/sh
set -eu
# Nautilus passes local selections as arguments relative to its working directory.
[ "$#" -gt 0 ] || exit 0
exec "#;
const DESKTOP: &str = "[Desktop Entry]\nType=Application\nName=Send with TwinDesk\nName[zh_CN]=使用 TwinDesk 发送\nTerminal=false\nExec=";

struct Entry {
    path: PathBuf,
    text: String,
    mode: u32,
}

fn marked(body: &str) -> String {
    format!("{body}{MARK}{:x}\n", Sha256::digest(body.as_bytes()))
}

fn entries(data: &Path, exe: &str) -> io::Result<[Entry; 2]> {
    if !data.is_absolute()
        || !exe.starts_with('/')
        || exe.chars().any(|ch| ch.is_control() || ch == '=')
    {
        return Err(io::Error::other(INVALID));
    }
    let quoted = exe.replace('\'', "'\\''");
    // Quote the executable first for Exec, then escape the desktop string.
    // %F must remain an unquoted standalone field code.
    let mut desktop = String::from(DESKTOP);
    desktop.push('"');
    for ch in exe.chars() {
        match ch {
            '\\' => desktop.push_str(r"\\\\"),
            '"' | '`' | '$' => {
                desktop.push_str(r"\\");
                desktop.push(ch);
            }
            '%' => desktop.push_str("%%"),
            other => desktop.push(other),
        }
    }
    desktop.push_str("\" --send-files %F\n");
    Ok([
        Entry {
            path: data.join("nautilus/scripts/Send with TwinDesk"),
            text: marked(&format!(
                "{SCRIPT}'{quoted}' --send-files --from-folder \"$@\"\n"
            )),
            mode: 0o700,
        },
        Entry {
            path: data.join("Thunar/sendto/io.github.xjfyt.TwinDesk.desktop"),
            text: marked(&desktop),
            mode: 0o600,
        },
    ])
}

fn probe(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(io::Error::other(ACCESS)),
    }
}

#[derive(PartialEq, Clone, Copy)]
enum State {
    Missing,
    Current,
    Stale,
}

impl Entry {
    fn state(&self) -> io::Result<State> {
        let parent = self.path.parent().unwrap();
        for dir in [
            parent.parent().unwrap().parent().unwrap(),
            parent.parent().unwrap(),
            parent,
        ] {
            let Some(meta) = probe(dir)? else {
                return Ok(State::Missing);
            };
            if !meta.is_dir() || meta.permissions().mode() & 0o022 != 0 {
                return Err(io::Error::other(FOREIGN));
            }
        }
        let Some(meta) = probe(&self.path)? else {
            return Ok(State::Missing);
        };
        if !meta.is_file() || meta.len() > 32 * 1024 {
            return Err(io::Error::other(FOREIGN));
        }
        let text = fs::read_to_string(&self.path).map_err(|_| io::Error::other(FOREIGN))?;
        if text == self.text && meta.permissions().mode() & 0o777 == self.mode {
            return Ok(State::Current);
        }
        if let Some((body, _)) = text.rsplit_once(MARK)
            && (body.starts_with(SCRIPT) || body.starts_with(DESKTOP))
            && marked(body) == text
        {
            return Ok(State::Stale);
        }
        Err(io::Error::other(FOREIGN))
    }

    fn create(&self) -> io::Result<()> {
        let parent = self.path.parent().unwrap();
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        if self.state()? != State::Missing {
            return Err(io::Error::other(FOREIGN));
        }
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(self.text.as_bytes())?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(self.mode))?;
        file.persist_noclobber(&self.path).map_err(|e| e.error)?;
        Ok(())
    }
}

fn install(data: &Path, exe: &str, change: Option<bool>) -> io::Result<bool> {
    let actions = entries(data, exe)?;
    let states = [actions[0].state()?, actions[1].state()?];
    let Some(enabled) = change else {
        return match states {
            [State::Current, State::Current] => Ok(true),
            [State::Missing, State::Missing] => Ok(false),
            _ => Err(io::Error::other(MOVED)),
        };
    };
    for (entry, state) in actions.iter().zip(states) {
        if state != State::Missing && (!enabled || state == State::Stale) {
            fs::remove_file(&entry.path).map_err(|_| io::Error::other(ACCESS))?;
        }
    }
    if enabled {
        for (index, entry) in actions.iter().enumerate() {
            if states[index] != State::Current && entry.create().is_err() {
                // Avoid leaving a working launcher behind on partial installation.
                for (created, old) in actions[..index].iter().zip(states) {
                    if old != State::Current && matches!(created.state(), Ok(State::Current)) {
                        let _ = fs::remove_file(&created.path);
                    }
                }
                return Err(io::Error::other(ACCESS));
            }
        }
    }
    Ok(enabled)
}

#[cfg(target_os = "linux")]
pub(super) fn registration(change: Option<bool>) -> io::Result<bool> {
    let data = dirs::data_dir().ok_or_else(|| io::Error::other(INVALID))?;
    let exe = std::env::current_exe()?;
    install(
        &data,
        exe.to_str().ok_or_else(|| io::Error::other(INVALID))?,
        change,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_actions_are_opt_in_relocatable_and_preserve_manual_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("data");
        let exe = "/path/a b%f/\"$`\\中";
        let [script, menu] = entries(&root, exe).unwrap();
        assert!(!install(&root, exe, None).unwrap());
        assert!(!root.exists());
        assert!(install(&root, exe, Some(true)).unwrap());
        assert!(install(&root, exe, None).unwrap());
        assert!(
            menu.text
                .contains(r#"Exec="/path/a b%%f/\\"\\$\\`\\\\中" --send-files %F"#)
        );
        assert!(!root.join("applications").exists());
        assert!(install(&root, "/new/TwinDesk", None).is_err());
        assert!(install(&root, "/new/TwinDesk", Some(true)).unwrap());
        assert!(!install(&root, "/new/TwinDesk", Some(false)).unwrap());
        assert!(!menu.path.exists() && !script.path.exists());
        fs::write(&menu.path, "manual").unwrap();
        assert!(install(&root, exe, Some(true)).is_err());
        assert!(install(&root, exe, Some(false)).is_err());
        assert_eq!(fs::read_to_string(menu.path).unwrap(), "manual");
        assert!(!script.path.exists());
    }

    #[test]
    fn nautilus_uses_argv_even_for_shell_metacharacters() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let exe = root.join("test ' $app");
        fs::write(&exe, "#!/bin/sh\nprintf '%s\\0' \"$@\"\n").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        let exe = exe.to_str().unwrap();
        install(&root, exe, Some(true)).unwrap();
        let script = entries(&root, exe).unwrap()[0].path.clone();
        let name = "-' $(echo test) *; 中文";
        let result = std::process::Command::new(script)
            .current_dir(&root)
            .args([name, "/tmp/other"])
            .output()
            .unwrap();
        assert!(result.status.success());
        assert_eq!(
            result.stdout,
            format!("--send-files\0--from-folder\0{name}\0/tmp/other\0").as_bytes()
        );
    }

    #[test]
    fn rejects_symlinked_folder_and_bad_executable() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(entries(root, "relative").is_err());
        assert!(entries(root, "/a\nExec=other").is_err());
        std::os::unix::fs::symlink(root, root.join("nautilus")).unwrap();
        assert!(install(root, "/app", Some(true)).is_err());
        assert!(!root.join("scripts").exists());
    }
}
