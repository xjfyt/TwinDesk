//! Keep the desktop process and its installed shortcut in one Windows taskbar group.
use gpui_kit::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWLP_HINSTANCE, GetSystemMetrics, GetWindowLongPtrW, ICON_BIG, ICON_SMALL, IMAGE_ICON,
    LR_SHARED, LoadImageW, PostMessageW, SM_CXICON, SM_CXSMICON, WM_SETICON,
};

// Preserve the ID used by existing Start menu shortcuts across all versions.
pub(crate) const APP_ID: &str = "org.twindesk.rust";

pub(crate) fn set_icons(window: &Window) {
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(raw) = handle.as_raw() else {
        return;
    };
    let hwnd = raw.hwnd.get() as _;
    // GPUI supplies a class icon. Also give Explorer per-window large and
    // small icons, including when launched without a Start menu shortcut.
    // SAFETY: hwnd belongs to this live window. Resource 1 is embedded by
    // build.rs. Shared handles remain valid for the lifetime of the process.
    unsafe {
        let module = GetWindowLongPtrW(hwnd, GWLP_HINSTANCE) as *mut std::ffi::c_void;
        if module.is_null() {
            return;
        }
        for (kind, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
            let size = GetSystemMetrics(metric);
            let icon = LoadImageW(
                module,
                std::ptr::without_provenance(1),
                IMAGE_ICON,
                size,
                size,
                LR_SHARED,
            );
            if !icon.is_null() {
                // Posting avoids synchronous re-entry during GPUI window setup.
                PostMessageW(hwnd, WM_SETICON, kind as usize, icon as isize);
            }
        }
    }
}

#[test]
fn installed_shortcut_and_process_share_taskbar_identity() {
    let installer = include_str!("../../../scripts/windows.iss");
    let entry = installer
        .lines()
        .find(|s| s.starts_with(r#"Name: "{commonprograms}\TwinDesk";"#))
        .expect("installed TwinDesk shortcut");
    assert!(entry.contains(&format!(r#"AppUserModelID: "{APP_ID}""#)));
    assert!(entry.contains(r#"; Filename: "{app}\TwinDesk.exe";"#));
    assert!(entry.contains(r#"IconFilename: "{app}\TwinDesk.exe"; IconIndex: 0"#));
}

#[test]
fn windows_can_extract_the_embedded_taskbar_icon() {
    use std::{os::windows::ffi::OsStrExt, ptr::null_mut};
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, PrivateExtractIconsW};

    let exe: Vec<u16> = std::env::current_exe()
        .unwrap()
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    for size in [16, 24, 32, 48, 64, 128, 256] {
        let mut icon = null_mut();
        // SAFETY: the file path is NUL terminated, and we request one owned
        // icon at index zero, exactly as the installed shortcut does.
        unsafe {
            let count =
                PrivateExtractIconsW(exe.as_ptr(), 0, size, size, &mut icon, null_mut(), 1, 0);
            assert!(count == 1 && !icon.is_null(), "missing {size}px icon");
            DestroyIcon(icon);
        }
    }
}
