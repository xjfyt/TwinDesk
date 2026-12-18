use super::{Desktop, Result, transfer};
use gpui_kit::Context;
use std::{
    fs::{self, File},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::Path,
};
use twindesk_core::Mode;

// Hold a deny-write, deny-delete handle across the final hash check and
// ShellExecute. The only input is a path created by the release downloader.
fn verified(path: &Path, expected: &str) -> Result<File> {
    let fail = "安装包已改变，请重新下载";
    if !path.is_absolute()
        || path.extension() != Some("exe".as_ref())
        || !fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
    {
        return Err(fail);
    }
    let mut file = File::options()
        .read(true)
        .share_mode(1)
        .open(path)
        .map_err(|_| fail)?;
    let size = file.metadata().map_err(|_| fail)?.len();
    if !(1..=512 * 1024 * 1024).contains(&size) {
        return Err(fail);
    }
    transfer::verify(&mut file, size, expected)?;
    Ok(file)
}

fn launch(path: &Path, _guard: File) -> Result<()> {
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: both strings are terminated and valid for the synchronous call.
    // Let the installer manifest request normal OS elevation and consent.
    let status = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            windows_sys::core::w!("open"),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if status as isize <= 32 {
        Err("未启动安装向导，已保留下载文件")
    } else {
        Ok(())
    }
}

impl Desktop {
    pub(super) fn install_blocked(&self) -> bool {
        let view = self.runtime.snapshot();
        let p = &view.professional;
        view.port == 0
            || view.peer.is_some()
            || view.code.is_some()
            || view.mode != Mode::Home
            || p.busy
            || p.enabled
            || p.active
            || p.system
            || p.node_running
            || self.file_peer.is_some()
    }
    pub(super) fn install_package(&mut self, cx: &mut Context<Self>) {
        if self.install_blocked() || self.updates.installing || self.updates.running.is_some() {
            return;
        }
        let Some((path, hash)) = self.updates.downloaded.clone() else {
            return;
        };
        self.updates.installing = true;
        self.updates.message = None;
        let read = cx.background_executor().spawn(async move {
            let result = verified(&path, &hash);
            (path, result)
        });
        cx.spawn(async move |this, cx| {
            let (path, result) = read.await;
            let _ = this.update(cx, |app, cx| {
                app.updates.installing = false;
                if !app.updates.stopping && !app.install_blocked() {
                    match result.and_then(|file| launch(&path, file)) {
                        Ok(()) => cx.quit(),
                        Err(message) => app.updates.message = Some((message, None)),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
#[test]
fn reject_replaced_package_and_protect_verified_handle() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.exe");
    fs::write(&path, b"fixture").unwrap();
    let hash = format!("{:x}", Sha256::digest(b"fixture"));
    let file = verified(&path, &hash).unwrap();
    assert!(fs::write(&path, b"changed").is_err());
    drop(file);
    fs::write(&path, b"changed").unwrap();
    assert!(verified(&path, &hash).is_err());
}
