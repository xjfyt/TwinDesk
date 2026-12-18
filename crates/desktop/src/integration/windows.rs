use super::paste::Target;
use std::{
    env,
    ffi::OsString,
    io,
    os::windows::{ffi::OsStringExt, process::CommandExt},
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    System::DataExchange::GetClipboardSequenceNumber,
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
            SendInput, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
        },
        WindowsAndMessaging::{
            GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
            SetForegroundWindow,
        },
    },
};

pub(super) fn target() -> Option<Target> {
    let mut class = [0u16; 128];
    let mut pid = 0;
    unsafe {
        let hwnd = GetForegroundWindow();
        let len = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
        if len == 0
            || GetWindowThreadProcessId(hwnd, &mut pid) == 0
            || pid == std::process::id()
            || matches!(
                String::from_utf16_lossy(&class[..len as usize]).as_str(),
                "CabinetWClass" | "ExploreWClass" | "Progman" | "WorkerW" | "Shell_TrayWnd"
            )
        {
            return None;
        }
        let sequence = GetClipboardSequenceNumber();
        (sequence != 0).then_some(Target {
            hwnd: hwnd as usize,
            pid,
            sequence: sequence.into(),
        })
    }
}

pub(super) fn paste(expected: Target, paths: Vec<PathBuf>) -> Result<(), &'static str> {
    const MANUAL: &str = "文件已复制，请在目标窗口手动粘贴";
    let sequence =
        twindesk_runtime::publish_files(paths, expected.sequence, || target() == Some(expected))?
            .ok_or(MANUAL)?;
    paste_key(
        Target {
            sequence,
            ..expected
        },
        MANUAL,
    )
}

pub(super) fn history_ready(original: Target, panel: usize) -> bool {
    let mut pid = 0;
    let hwnd = original.hwnd as *mut _;
    unsafe {
        GetForegroundWindow() as usize == panel
            && GetClipboardSequenceNumber() as u64 == original.sequence
            && IsWindowVisible(hwnd) != 0
            && GetWindowThreadProcessId(hwnd, &mut pid) != 0
            && pid == original.pid
    }
}

pub(super) fn return_focus(original: Target, panel: usize) -> bool {
    history_ready(original, panel) && unsafe { SetForegroundWindow(original.hwnd as *mut _) != 0 }
}

pub(super) fn paste_key(expected: Target, manual: &'static str) -> Result<(), &'static str> {
    unsafe {
        if target() != Some(expected)
            || [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN, VK_V]
                .iter()
                .any(|key| GetAsyncKeyState(*key as i32) < 0)
        {
            return Err(manual);
        }
        let keys = [
            (VK_CONTROL, 0),
            (VK_V, 0),
            (VK_V, KEYEVENTF_KEYUP),
            (VK_CONTROL, KEYEVENTF_KEYUP),
        ]
        .map(|(key, flags)| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: key,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        });
        let sent = SendInput(4, keys.as_ptr(), size_of::<INPUT>() as i32);
        if sent != 4 {
            if sent != 0 {
                // A short write must not leave our Ctrl or V held.
                let release = if sent == 2 { &keys[2..] } else { &keys[3..] };
                SendInput(
                    release.len() as u32,
                    release.as_ptr(),
                    size_of::<INPUT>() as i32,
                );
            }
            return Err(manual);
        }
    }
    Ok(())
}

pub(super) fn registration(change: Option<bool>) -> io::Result<bool> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
    }
    let mut buffer = [0; 260];
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return Err(io::Error::other("无法定位 Windows 系统目录"));
    }
    let system = PathBuf::from(OsString::from_wide(&buffer[..len]));
    let mut child = Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"))
        .current_dir(system)
        .creation_flags(0x0800_0000)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env("TD_SHELL_EXE", env::current_exe()?)
        .env(
            "TD_SHELL_MODE",
            match change {
                Some(true) => "install",
                Some(false) => "remove",
                None => "check",
            },
        )
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-STA",
            "-Command",
            include_str!("register.ps1"),
        ])
        .spawn()?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(12) {
        if let Some(status) = child.try_wait()? {
            return match status.code() {
                Some(0) => Ok(true),
                Some(2) => Ok(false),
                Some(3) => Err(io::Error::other("存在其他同名菜单或快捷方式")),
                _ => Err(io::Error::other(
                    "请检查 PowerShell、发送到目录及用户注册表权限",
                )),
            };
        }
        thread::sleep(Duration::from_millis(40));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(io::Error::other("资源管理器菜单操作超时"))
}
