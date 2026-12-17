//! Blocking, one-shot queries for the local file shortcuts. Call on the
//! background executor. Only a different foreground app permits fallback.
use std::path::PathBuf;

#[cfg(windows)]
mod windows;

pub(super) fn selection() -> Result<Option<Vec<PathBuf>>, String> {
    query("selection")
}

pub(super) fn folder() -> Result<Option<PathBuf>, String> {
    match query("folder")? {
        None => Ok(None),
        Some(mut paths) if paths.len() == 1 => Ok(paths.pop()),
        Some(_) => Err("请先打开一个可接收文件的文件夹".into()),
    }
}

#[cfg(target_os = "macos")]
fn query(mode: &str) -> Result<Option<Vec<PathBuf>>, String> {
    let mut command = std::process::Command::new("/usr/bin/osascript");
    command.args([
        "-l",
        "JavaScript",
        "-e",
        include_str!("foreground/finder.js"),
        mode,
    ]);
    run(command)
}

#[cfg(windows)]
use windows::query;

#[cfg(not(any(target_os = "macos", windows)))]
fn query(_: &str) -> Result<Option<Vec<PathBuf>>, String> {
    Err("当前系统不支持读取前台文件管理器".into())
}

#[cfg(any(target_os = "macos", windows))]
fn run(mut command: std::process::Command) -> Result<Option<Vec<PathBuf>>, String> {
    use std::{
        io::Read,
        process::Stdio,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    const LIMIT: usize = 8 * 1024 * 1024;
    const FAILED: &str = "无法读取前台文件管理器，请检查系统权限后重试";
    const TIMEOUT: &str = "读取前台文件管理器超时，请确认系统授权后重试";
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| FAILED)?;

    // Drain concurrently: a multi-selection can fill the pipe before exit.
    // Bound both the read (including inherited handles) and process lifetime.
    let mut read = || -> Result<Vec<u8>, &'static str> {
        let stdout = child.stdout.take().ok_or(FAILED)?;
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("foreground-paths".into())
            .spawn(move || {
                let mut bytes = Vec::new();
                let result = stdout.take(LIMIT as u64 + 1).read_to_end(&mut bytes);
                let _ = tx.send(result.map(|_| bytes));
            })
            .map_err(|_| FAILED)?;
        let bytes = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| TIMEOUT)?
            .map_err(|_| FAILED)?;
        if bytes.len() > LIMIT {
            return Err("所选文件路径过多，请分批选择");
        }
        loop {
            if let Some(status) = child.try_wait().map_err(|_| FAILED)? {
                return status.success().then_some(bytes).ok_or(FAILED);
            }
            if Instant::now() >= deadline {
                return Err(TIMEOUT);
            }
            thread::sleep(Duration::from_millis(10));
        }
    };
    let bytes = read().inspect_err(|_| {
        let _ = child.kill();
        let _ = child.wait();
    })?;
    decode(&bytes)
}

#[cfg(any(target_os = "macos", windows))]
fn decode(bytes: &[u8]) -> Result<Option<Vec<PathBuf>>, String> {
    // Both helpers emit complete UTF-8 records terminated by NUL, including
    // the status. Never trim names or accept a partial list on error.
    const INVALID: &str = "无法读取所选项目，请选择本机文件或文件夹";
    let text = std::str::from_utf8(bytes).map_err(|_| INVALID)?;
    let mut records = text.strip_suffix('\0').ok_or(INVALID)?.split('\0');
    match records.next() {
        #[cfg(target_os = "macos")]
        Some("other") if records.next().is_none() => return Ok(None),
        #[cfg(target_os = "macos")]
        Some("denied") => {
            return Err(
                "请在「系统设置 → 隐私与安全性 → 自动化」中允许 TwinDesk 控制 Finder".into(),
            );
        }
        #[cfg(windows)]
        Some("denied") => return Err("文件资源管理器拒绝访问，请检查文件夹权限后重试".into()),
        Some("changed") => return Err("前台窗口已切换，请重新按快捷键".into()),
        Some("limit") => return Err("文件过多或路径过长，请分批发送（每批最多 10000 项）".into()),
        Some("ok") => {}
        _ => return Err(INVALID.into()),
    }
    let mut paths = Vec::new();
    for record in records {
        let path = PathBuf::from(record);
        if !path.is_absolute() || paths.len() == 10_000 {
            return Err(INVALID.into());
        }
        paths.push(path);
    }
    if paths.is_empty() {
        return Err("请先在 Finder 或文件资源管理器中选择文件".into());
    }
    Ok(Some(paths))
}
