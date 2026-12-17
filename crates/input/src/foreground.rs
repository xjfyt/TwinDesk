//! Local edge exclusions. Compare just the selected application name; neither
//! window titles nor executable paths enter the helper configuration or wire.
use std::path::PathBuf;

pub(super) fn excluded(apps: &[String]) -> bool {
    if apps.is_empty() {
        return false;
    }
    let Some(path) = executable() else {
        return false;
    };
    #[cfg(target_os = "macos")]
    let path = path
        .ancestors()
        .find(|p| p.extension().is_some_and(|ext| ext == "app"))
        .unwrap_or(&path);
    path.file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| apps.iter().any(|app| app.eq_ignore_ascii_case(name)))
}

#[cfg(target_os = "macos")]
fn executable() -> Option<PathBuf> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn GetFrontProcess(psn: *mut [u32; 2]) -> i16;
        fn GetProcessPID(psn: *const [u32; 2], pid: *mut i32) -> i32;
        fn proc_pidpath(pid: i32, buffer: *mut u8, size: u32) -> i32;
    }
    let mut psn = [0; 2];
    let mut pid = 0;
    let mut path = [0; 4096];
    // ProcessSerialNumber is two UInt32s. proc_pidpath writes at most `size`
    // bytes and returns the byte count without the terminating NUL.
    let len = unsafe {
        if GetFrontProcess(&mut psn) != 0 || GetProcessPID(&psn, &mut pid) != 0 {
            return None;
        }
        proc_pidpath(pid, path.as_mut_ptr(), path.len() as u32)
    };
    (len > 0).then(|| PathBuf::from(OsStr::from_bytes(&path[..len as usize])))
}

#[cfg(windows)]
fn executable() -> Option<PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
        UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    };
    let mut pid = 0;
    let mut path = [0; 32768];
    let mut len = path.len() as u32;
    // Query only the foreground image; close the handle on both outcomes.
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len);
        CloseHandle(process);
        (ok != 0).then(|| PathBuf::from(OsString::from_wide(&path[..len as usize])))
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn executable() -> Option<PathBuf> {
    None
}
