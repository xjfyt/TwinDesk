use super::paste::Target;
use std::{
    env,
    ffi::OsString,
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Command, Stdio},
    ptr::{self, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::GlobalFree,
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard,
                SetClipboardData,
            },
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        },
        UI::{
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
                SendInput, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
            },
            Shell::DROPFILES,
            WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, GetClassNameW, GetForegroundWindow,
                GetWindowThreadProcessId, HWND_MESSAGE,
            },
        },
    },
    w,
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

pub(super) fn paste(expected: Target, paths: &[PathBuf]) -> Result<(), &'static str> {
    const FAILED: &str = "文件已保存，无法写入系统剪贴板";
    const MANUAL: &str = "文件已复制，请在目标窗口手动粘贴";
    const CF_HDROP: u32 = 15;
    let mut list = Vec::new();
    for path in paths {
        // Canonical paths returned by Rust use the verbatim disk prefix;
        // shell consumers expect a normal drive path. Never publish UNC.
        let text = path.to_str().ok_or(FAILED)?;
        let disk = text.strip_prefix(r"\\?\").unwrap_or(text);
        if disk.as_bytes().get(1) != Some(&b':') {
            return Err(FAILED);
        }
        list.extend(std::ffi::OsStr::new(disk).encode_wide());
        list.push(0);
    }
    list.push(0);
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        fWide: 1,
        ..Default::default()
    };
    // CF_HDROP owns one moveable block containing DROPFILES and a double-NUL
    // terminated UTF-16 list. Ownership passes only on SetClipboardData success.
    unsafe {
        let block = GlobalAlloc(GMEM_MOVEABLE, size_of::<DROPFILES>() + list.len() * 2);
        if block.is_null() {
            return Err(FAILED);
        }
        let data = GlobalLock(block).cast::<DROPFILES>();
        if data.is_null() {
            GlobalFree(block);
            return Err(FAILED);
        }
        data.write(header);
        ptr::copy_nonoverlapping(list.as_ptr(), data.add(1).cast(), list.len());
        GlobalUnlock(block);
        let owner = CreateWindowExW(
            0,
            w!("STATIC"),
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            null_mut(),
            ptr::null(),
        );
        let mut written = false;
        let mut sequence = 0;
        if !owner.is_null() {
            if OpenClipboard(owner) != 0 {
                written = target() == Some(expected)
                    && EmptyClipboard() != 0
                    && !SetClipboardData(CF_HDROP, block).is_null();
                sequence = GetClipboardSequenceNumber();
                CloseClipboard();
            }
            DestroyWindow(owner);
        }
        if !written {
            GlobalFree(block);
            return Err(FAILED);
        }
        if target()
            != Some(Target {
                sequence: sequence.into(),
                ..expected
            })
            || [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN, VK_V]
                .iter()
                .any(|key| GetAsyncKeyState(*key as i32) < 0)
        {
            return Err(MANUAL);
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
            return Err(MANUAL);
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
