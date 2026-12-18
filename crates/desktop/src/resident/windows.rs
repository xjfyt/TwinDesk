use gpui_kit::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{ffi::OsString, io, os::windows::ffi::OsStrExt};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{
        IsIconic, SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow, ShowWindowAsync,
    },
};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE},
};

pub(crate) fn hwnd(window: &Window) -> Option<HWND> {
    // Window::window_handle() is GPUI's own, different handle.
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as HWND),
        _ => None,
    }
}

pub(super) fn hide(window: &Window) -> bool {
    // SAFETY: borrowed from the current window. Post the visibility change
    // rather than synchronously dispatching messages during WM_CLOSE.
    hwnd(window).is_some_and(|hwnd| unsafe { ShowWindowAsync(hwnd, SW_HIDE) != 0 })
}

pub(crate) fn show(hwnd: HWND) {
    // SAFETY: the tray handler calls this on the GUI thread immediately
    // after resolving the live GPUI window, outside GPUI's App borrow.
    unsafe {
        let mode = if IsIconic(hwnd) != 0 {
            SW_RESTORE
        } else {
            SW_SHOW
        };
        ShowWindow(hwnd, mode);
        SetForegroundWindow(hwnd);
    }
}

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
// Preserve Task Manager's per-name disabled state on upgrades. A different
// product may already use the short name, so never edit a foreign command.
const NAME: &str = "TwinDesk";

fn login_entry() -> io::Result<&'static str> {
    let key = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(RUN, KEY_QUERY_VALUE)?;
    let mut conflict = false;
    let current = command()?;
    for name in [NAME, "xjfyt.TwinDesk", "TwinDesk Rust"] {
        match key.get_value::<OsString, _>(name) {
            Ok(value) if value == current => return Ok(name),
            Ok(_) => conflict |= name == NAME,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    if conflict {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "TwinDesk 启动项已被其他程序或路径占用",
        ));
    }
    Err(io::Error::from(io::ErrorKind::NotFound))
}

// Task Manager can block a registered item without deleting the Run value.
// Only interpret known disabled states; Windows owns the approval record.
fn blocked_by_windows(name: &str) -> bool {
    let approved = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(approved, KEY_QUERY_VALUE)
        .and_then(|key| key.get_raw_value(name))
        .is_ok_and(|value| matches!(value.bytes.as_ref(), [3 | 7, 0, 0, 0, ..]))
}

fn command() -> io::Result<OsString> {
    let mut command = OsString::from("\"");
    command.push(std::env::current_exe()?);
    command.push("\" --login");
    Ok(command)
}

pub(super) fn login() -> Result<(bool, Option<&'static str>), String> {
    match login_entry() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((false, None)),
        Err(e) => Err(format!("无法读取登录启动项：{e}")),
        Ok(name) => {
            let hint = if blocked_by_windows(name) {
                Some(
                    "已注册，但 Windows 已禁用。请在「任务管理器 → 启动应用」中允许，或关闭此开关撤销。",
                )
            } else {
                None
            };
            Ok((true, hint))
        }
    }
}

pub(super) fn set_login(enabled: bool) -> Result<(), String> {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let name = match login_entry() {
        Ok(name) => name,
        Err(e) if e.kind() == io::ErrorKind::NotFound && enabled => NAME,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("无法读取登录启动项：{e}")),
    };
    if enabled {
        let command = command().map_err(|e| e.to_string())?;
        if command.encode_wide().count() > 260 {
            return Err("程序路径超过 Windows 启动项长度限制。".into());
        }
        user.create_subkey_with_flags(RUN, KEY_SET_VALUE)
            .and_then(|(key, _)| key.set_value(name, &command))
    } else {
        match user
            .open_subkey_with_flags(RUN, KEY_SET_VALUE)
            .and_then(|key| key.delete_value(name))
        {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
    .map_err(|e| e.to_string())
}
