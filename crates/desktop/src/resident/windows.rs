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

pub(super) fn hwnd(window: &Window) -> Option<HWND> {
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

pub(super) fn show(hwnd: HWND) {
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
const NAME: &str = "TwinDesk Rust";

// Task Manager can block a registered item without deleting the Run value.
// Only interpret known disabled states; Windows owns the approval record.
fn blocked_by_windows() -> bool {
    let approved = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(approved, KEY_QUERY_VALUE)
        .and_then(|key| key.get_raw_value(NAME))
        .is_ok_and(|value| matches!(value.bytes.as_ref(), [3 | 7, 0, 0, 0, ..]))
}

fn command() -> io::Result<OsString> {
    let mut command = OsString::from("\"");
    command.push(std::env::current_exe()?);
    command.push("\" --login");
    Ok(command)
}

pub(super) fn login() -> Result<(bool, Option<&'static str>), String> {
    let entry = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(RUN, KEY_QUERY_VALUE)
        .and_then(|key| key.get_value::<OsString, _>(NAME));
    match entry {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((false, None)),
        Err(e) => Err(format!("无法读取登录启动项：{e}")),
        Ok(value) => {
            let current = command().map_err(|e| e.to_string())?;
            let hint = if value != current {
                Some("登录项指向其他路径。关闭后重新开启可改用当前程序。")
            } else if blocked_by_windows() {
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
    if enabled {
        let command = command().map_err(|e| e.to_string())?;
        if command.encode_wide().count() > 260 {
            return Err("程序路径超过 Windows 启动项长度限制。".into());
        }
        user.create_subkey_with_flags(RUN, KEY_SET_VALUE)
            .and_then(|(key, _)| key.set_value(NAME, &command))
    } else {
        match user
            .open_subkey_with_flags(RUN, KEY_SET_VALUE)
            .and_then(|key| key.delete_value(NAME))
        {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
    .map_err(|e| e.to_string())
}
