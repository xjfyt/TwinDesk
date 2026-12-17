use std::{
    ffi::OsString,
    os::windows::{ffi::OsStringExt, process::CommandExt},
    path::PathBuf,
    process::Command,
    ptr::null_mut,
};
use windows_sys::{
    Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetClassNameW, GetForegroundWindow, IsWindowVisible,
    },
    w,
};

const CHANGED: &str = "前台窗口或标签页已切换，请重新按快捷键";

#[derive(PartialEq)]
struct View {
    window: usize,
    desktop: bool,
    tab: usize,
}

// Capture before starting PowerShell. Windows 11 tabs share a top-level HWND;
// only the visible ShellTabWindowClass may supply the selection/destination.
fn foreground() -> Result<Option<View>, String> {
    let window = unsafe { GetForegroundWindow() };
    let mut class = [0; 64];
    let len = unsafe { GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) };
    let desktop = match String::from_utf16_lossy(&class[..len as usize]).as_str() {
        "Progman" | "WorkerW" => true,
        "CabinetWClass" | "ExploreWClass" => false,
        "" => return Err(CHANGED.into()),
        _ => return Ok(None),
    };
    let mut tab = 0;
    if !desktop {
        let mut child = null_mut();
        loop {
            let next =
                unsafe { FindWindowExW(window, child, w!("ShellTabWindowClass"), null_mut()) };
            if next.is_null() {
                break;
            }
            child = next;
            if unsafe { IsWindowVisible(child) } != 0 {
                if tab != 0 {
                    return Err(CHANGED.into());
                }
                tab = child as usize;
            }
        }
        if !child.is_null() && tab == 0 {
            return Err(CHANGED.into());
        }
    }
    Ok(Some(View {
        window: window as usize,
        desktop,
        tab,
    }))
}

pub(super) fn query(mode: &str) -> Result<Option<Vec<PathBuf>>, String> {
    let Some(view) = foreground()? else {
        return Ok(None);
    };
    // Resolve the system executable without consulting PATH or the working directory.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
    }
    let mut buf = [0; 260];
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return Err("无法定位 Windows 系统目录".into());
    }
    let system = PathBuf::from(OsString::from_wide(&buf[..len]));
    let mut command = Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"));
    command
        .current_dir(system)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .env("TWINDESK_QUERY", mode)
        .env("TWINDESK_DESKTOP", if view.desktop { "1" } else { "0" })
        .env("TWINDESK_WINDOW", view.window.to_string())
        .env("TWINDESK_TAB", view.tab.to_string())
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-STA",
            "-Command",
            include_str!("explorer.ps1"),
        ]);
    let result = super::run(command)?;
    if foreground()?.as_ref() != Some(&view) {
        return Err(CHANGED.into());
    }
    Ok(result)
}
