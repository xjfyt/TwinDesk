//! Only a local click may request the interactive, fixed-purpose setup helper.
#[cfg(windows)]
fn helper() -> Option<std::path::PathBuf> {
    use std::os::windows::fs::MetadataExt;
    let exe = std::env::current_exe().ok()?;
    let base = exe.parent()?;
    let helpers = base.join("helpers");
    let path = helpers.join("TwinDesk-display.exe");
    for component in [base, helpers.as_path(), path.as_path()] {
        let meta = component.symlink_metadata().ok()?;
        if meta.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    path.is_file().then_some(path)
}

#[cfg(windows)]
pub(crate) fn available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| helper().is_some())
}

#[cfg(windows)]
pub(crate) fn install() -> Result<(), String> {
    use std::{
        os::windows::ffi::OsStrExt,
        ptr::{null, null_mut},
    };
    use windows_sys::{
        Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
        core::w,
    };
    let path = helper().ok_or("请使用完整的 Windows 安装包")?;
    let exe: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            w!("runas"),
            exe.as_ptr(),
            w!("--install"),
            null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if result <= 32 {
        return Err("已取消或无法启动虚拟显示驱动安装程序".to_string());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn available() -> bool {
    false
}

#[cfg(not(windows))]
pub(crate) fn install() -> Result<(), String> {
    Err("仅支持 Windows".to_owned())
}
