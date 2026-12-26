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
            SendInput, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL,
            VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_V,
        },
        WindowsAndMessaging::{
            GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
            SetForegroundWindow,
        },
    },
};

/// Called once on a local diagnostic click. Windows reports logical key
/// state, which does not distinguish a physical press from an injected one.
pub(crate) fn pressed_modifiers() -> Vec<&'static str> {
    // SAFETY: only the eight fixed virtual-key codes below are passed by value.
    modifier_names(|vk| unsafe { GetAsyncKeyState(i32::from(vk)) })
}

fn modifier_names(mut state: impl FnMut(u16) -> i16) -> Vec<&'static str> {
    [
        (VK_LCONTROL, "左 Ctrl"),
        (VK_RCONTROL, "右 Ctrl"),
        (VK_LSHIFT, "左 Shift"),
        (VK_RSHIFT, "右 Shift"),
        (VK_LMENU, "左 Alt"),
        (VK_RMENU, "右 Alt"),
        (VK_LWIN, "左 Win"),
        (VK_RWIN, "右 Win"),
    ]
    .into_iter()
    // Only the high bit indicates down. Ignore the recent-press bit.
    .filter_map(|(vk, label)| (state(vk) < 0).then_some(label))
    .collect()
}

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
        send_paste(|keys| {
            SendInput(keys.len() as u32, keys.as_ptr(), size_of::<INPUT>() as i32) as usize
        })
        .then_some(())
        .ok_or(manual)
    }
}

fn send_paste(mut send: impl FnMut(&[INPUT]) -> usize) -> bool {
    // Match windows-helper/src/Native.cs MARK. A local paste must not
    // enter the physical hotkey or forwarding path during a handoff.
    const HELPER_MARK: usize = 0x4D53_0000;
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
                dwExtraInfo: HELPER_MARK,
                ..Default::default()
            },
        },
    });
    let release = match send(&keys) {
        4 => return true,
        2 => &keys[2..],
        1 | 3 => &keys[3..],
        _ => return false,
    };
    // Even cleanup can be a short write. Give each remaining up one
    // independent retry, so a rejected V-up cannot strand Ctrl.
    for key in release.iter().skip(send(release)) {
        send(std::slice::from_ref(key));
    }
    false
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

#[test]
fn modifier_check_reads_only_the_eight_sides_once() {
    let mut checked = Vec::new();
    let names = modifier_names(|vk| {
        checked.push(vk);
        i16::MIN
    });
    assert_eq!(
        checked,
        [
            VK_LCONTROL,
            VK_RCONTROL,
            VK_LSHIFT,
            VK_RSHIFT,
            VK_LMENU,
            VK_RMENU,
            VK_LWIN,
            VK_RWIN
        ]
    );
    assert_eq!(
        names,
        [
            "左 Ctrl",
            "右 Ctrl",
            "左 Shift",
            "右 Shift",
            "左 Alt",
            "右 Alt",
            "左 Win",
            "右 Win"
        ]
    );
}

#[test]
fn modifier_check_ignores_press_history_and_preserves_sides() {
    assert!(modifier_names(|_| 1).is_empty());
    let names = modifier_names(|vk| match vk {
        VK_RCONTROL | VK_LSHIFT => i16::MIN,
        VK_RMENU | VK_LWIN => i16::MIN | 1,
        VK_LCONTROL => 1,
        _ => 0,
    });
    assert_eq!(names, ["右 Ctrl", "左 Shift", "右 Alt", "左 Win"]);
}

#[test]
fn paste_marks_local_input_and_retries_only_unreleased_keys() {
    for (sent, cleaned, retry) in [
        (0, 0, vec![]),
        (1, 1, vec![VK_CONTROL]),
        (2, 0, vec![VK_V, VK_CONTROL, VK_V, VK_CONTROL]),
        (2, 1, vec![VK_V, VK_CONTROL, VK_CONTROL]),
        (3, 0, vec![VK_CONTROL, VK_CONTROL]),
        (4, 0, vec![]),
    ] {
        let mut calls = 0;
        let mut ups = Vec::new();
        let ok = send_paste(|keys| {
            calls += 1;
            for key in keys {
                assert_eq!(key.r#type, INPUT_KEYBOARD);
                // All entries in this batch are initialized as keyboard input.
                let key = unsafe { key.Anonymous.ki };
                assert_eq!(key.dwExtraInfo, 0x4D53_0000);
                if calls > 1 {
                    assert_eq!(key.dwFlags, KEYEVENTF_KEYUP);
                    ups.push(key.wVk);
                }
            }
            match calls {
                1 => sent,
                2 => cleaned,
                _ => keys.len(),
            }
        });
        assert_eq!(ok, sent == 4);
        assert_eq!(ups, retry);
    }
}
