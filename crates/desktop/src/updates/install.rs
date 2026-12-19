use super::{Desktop, Result, release::Version, transfer};
use gpui_kit::Context;
use std::{
    fs::{self, File},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::Path,
};
use twindesk_core::Mode;
use twindesk_runtime::View;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Gate {
    Ready,
    Managed,
    LegacyService,
    ServiceBusy,
    Connected,
}

impl Gate {
    fn check(view: &View, extra: bool, version: Version) -> Self {
        let p = &view.professional;
        if p.busy {
            return Self::ServiceBusy;
        }
        if view.port == 0
            || (view.peer.is_some() && version < Version::SERVICE_PAUSE)
            || view.phone.active
            || view.alternate_input
            || view.sending
            || view.paused
            || view.progress.iter().any(Option::is_some)
            || view.folders.busy
            || view.folders.paused
            || view.media.active
            || !view.media.streams.is_empty()
            || view.unlock.request.is_some()
            || view.code.is_some()
            || view.mode != Mode::Home
            || extra
        {
            return Self::Connected;
        }
        if p.enabled || p.active || p.system || p.node_running {
            // Setup must independently verify ownership and get local
            // confirmation. The desktop never changes a service here.
            if version < Version::SERVICE_PAUSE {
                return Self::LegacyService;
            }
            return Self::Managed;
        }
        Self::Ready
    }

    fn allowed(self) -> bool {
        matches!(self, Self::Ready | Self::Managed)
    }
}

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
    pub(super) fn install_gate(&self, version: Version) -> Gate {
        Gate::check(
            &self.runtime.snapshot(),
            self.file_peer.is_some() || self.secondary_pc.is_some() || self.pc_closing,
            version,
        )
    }
    pub(super) fn install_package(&mut self, cx: &mut Context<Self>) {
        let Some((path, hash, version)) = self.updates.downloaded.clone() else {
            return;
        };
        if !self.install_gate(version).allowed()
            || self.updates.installing
            || self.updates.running.is_some()
        {
            return;
        }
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
                if !app.updates.stopping && app.install_gate(version).allowed() {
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
fn service_upgrade_uses_target_version_and_still_blocks_busy_desktops() {
    let mut view = View {
        port: 47800,
        ..View::default()
    };
    let old = Version::parse("0.1.0-beta.5").unwrap();
    let current = Version::parse("0.1.0-beta.6").unwrap();
    let next = Version::parse("0.1.0-beta.10").unwrap();
    assert_eq!(Gate::check(&view, false, old), Gate::Ready);
    view.professional.enabled = true;
    assert_eq!(Gate::check(&view, false, old), Gate::LegacyService);
    assert_eq!(Gate::check(&view, false, current), Gate::Managed);
    assert_eq!(
        Gate::check(&view, false, Version::parse("0.1.0").unwrap()),
        Gate::Managed
    );
    view.professional.active = true;
    view.professional.system = true;
    assert_eq!(Gate::check(&view, false, next), Gate::Managed);
    assert!(!Gate::check(&view, true, next).allowed());
    view.professional.busy = true;
    assert_eq!(Gate::check(&view, false, next), Gate::ServiceBusy);
    view.professional.busy = false;
    view.peer = Some("desktop".into());
    assert!(!Gate::check(&view, false, old).allowed());
    assert_eq!(Gate::check(&view, false, next), Gate::Managed);
    view.phone.active = true;
    assert!(!Gate::check(&view, false, next).allowed());
    view.phone.active = false;
    view.sending = true;
    assert!(!Gate::check(&view, false, next).allowed());
    view.sending = false;
    view.folders.busy = true;
    assert!(!Gate::check(&view, false, next).allowed());
    view.folders.busy = false;
    view.media.active = true;
    assert!(!Gate::check(&view, false, next).allowed());
    view.media.active = false;
    view.peer = None;
    view.code = Some(("peer".into(), "123456".into()));
    assert!(!Gate::check(&view, false, next).allowed());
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
