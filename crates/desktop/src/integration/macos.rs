use super::paste::Target;
use objc2::{class, msg_send, rc::autoreleasepool, runtime::AnyObject};
use objc2_foundation::NSString;
use std::{
    env,
    ffi::c_void,
    fs, io,
    path::{Path, PathBuf},
    ptr,
};

const BUNDLE: &str = "使用 TwinDesk 发送.workflow";
const INFO: &str = include_str!("Info.plist");
const WORKFLOW: &str = include_str!("document.wflow");

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> *mut c_void;
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventPostToPid(pid: i32, event: *mut c_void);
    fn CFRelease(item: *const c_void);
}

pub(super) fn target() -> Option<Target> {
    // All AppKit calls run on the GPUI thread; borrowed ObjC pointers stay
    // within this pool. Only the PID and pasteboard sequence leave it.
    autoreleasepool(|_| unsafe {
        let ws: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
        let app: *mut AnyObject = msg_send![ws, frontmostApplication];
        if app.is_null() {
            return None;
        }
        let pid: i32 = msg_send![app, processIdentifier];
        let id: *mut NSString = msg_send![app, bundleIdentifier];
        if pid <= 0
            || pid as u32 == std::process::id()
            || id.is_null()
            || matches!(
                (*id).to_string().as_str(),
                "com.apple.finder" | "com.apple.dock" | "com.apple.loginwindow"
            )
        {
            return None;
        }
        let pb: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
        let sequence: isize = msg_send![pb, changeCount];
        Some(Target {
            pid: pid as u32,
            sequence: sequence.try_into().ok()?,
        })
    })
}

pub(super) fn paste(expected: Target, paths: &[PathBuf]) -> Result<(), &'static str> {
    const FAILED: &str = "文件已保存，无法写入系统剪贴板";
    const MANUAL: &str = "文件已复制。请手动粘贴，或在系统设置中允许 TwinDesk 使用辅助功能。";
    // Construct file URLs directly, never a command, script or text selection.
    autoreleasepool(|_| unsafe {
        let files: *mut AnyObject = msg_send![class!(NSMutableArray), array];
        for path in paths {
            let name = NSString::from_str(path.to_str().ok_or(FAILED)?);
            let url: *mut AnyObject =
                msg_send![class!(NSURL), fileURLWithPath: &*name, isDirectory: false];
            if url.is_null() {
                return Err(FAILED);
            }
            let _: () = msg_send![files, addObject: url];
        }
        if target() != Some(expected) {
            return Err("应用或剪贴板已改变，文件仅保存到本机");
        }
        let pb: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
        // NSPasteboardContentsCurrentHostOnly: don't publish to Universal Clipboard.
        let _: isize = msg_send![pb, prepareForNewContentsWithOptions: 1usize];
        let ok: bool = msg_send![pb, writeObjects: files];
        if !ok {
            return Err(FAILED);
        }
        let sequence: isize = msg_send![pb, changeCount];
        if AXIsProcessTrusted() == 0
            || target()
                != Some(Target {
                    sequence: sequence as u64,
                    ..expected
                })
        {
            return Err(MANUAL);
        }
        // kVK_ANSI_V + kCGEventFlagMaskCommand. Address the captured process
        // rather than the global event stream if focus changes during posting.
        let down = CGEventCreateKeyboardEvent(ptr::null(), 9, true);
        let up = CGEventCreateKeyboardEvent(ptr::null(), 9, false);
        let complete = !down.is_null() && !up.is_null();
        for event in [down, up] {
            if !event.is_null() {
                if complete {
                    CGEventSetFlags(event, 1 << 20);
                    CGEventPostToPid(expected.pid as i32, event);
                }
                CFRelease(event);
            }
        }
        complete.then_some(()).ok_or(MANUAL)
    })
}

fn workflow(exe: &Path) -> io::Result<String> {
    let exe = exe
        .to_str()
        .filter(|p| !p.chars().any(char::is_control))
        .ok_or_else(|| io::Error::other("程序路径无效"))?;
    // Only the installed executable is shell syntax. Finder's entire
    // selection goes through argv, including quotes and shell metacharacters.
    let quoted = exe
        .replace('\'', "'\\''")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    Ok(WORKFLOW.replace("@EXECUTABLE@", &quoted))
}

pub(super) fn registration(change: Option<bool>) -> io::Result<bool> {
    let services = dirs::home_dir()
        .ok_or_else(|| io::Error::other("未找到用户目录"))?
        .join("Library/Services");
    install(&services, &env::current_exe()?, change)
}

fn install(services: &Path, exe: &Path, change: Option<bool>) -> io::Result<bool> {
    let bundle = services.join(BUNDLE);
    let contents = bundle.join("Contents");
    let info = contents.join("Info.plist");
    let document = contents.join("document.wflow");
    let expected = workflow(exe)?;
    if bundle.try_exists()? {
        if !bundle.symlink_metadata()?.is_dir()
            || !contents.symlink_metadata()?.is_dir()
            || !info.symlink_metadata()?.is_file()
            || !document.symlink_metadata()?.is_file()
            || fs::read_to_string(&info)? != INFO
        {
            return Err(io::Error::other("存在其他同名快速操作，请在「服务」中检查"));
        }
        if change == Some(false) {
            // Do not recursively delete files added by the user.
            fs::remove_file(document)?;
            fs::remove_file(info)?;
            fs::remove_dir(contents)?;
            fs::remove_dir(bundle)?;
            return Ok(false);
        }
        if change == Some(true) {
            let mut tmp = tempfile::NamedTempFile::new_in(&contents)?;
            std::io::Write::write_all(&mut tmp, expected.as_bytes())?;
            tmp.persist(document)?;
            return Ok(true);
        }
        return Ok(fs::read_to_string(document)? == expected);
    }
    if change != Some(true) {
        return Ok(false);
    }
    fs::create_dir_all(services)?;
    let stage = tempfile::tempdir_in(services)?;
    let contents = stage.path().join("Contents");
    fs::create_dir(&contents)?;
    fs::write(contents.join("document.wflow"), expected)?;
    fs::write(contents.join("Info.plist"), INFO)?;
    fs::rename(stage.path(), bundle)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_handles_quotes_and_never_claims_an_unrelated_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let exe = Path::new("/A ' <&$>/TwinDesk");
        let set = |change| install(dir.path(), exe, change);
        assert!(!set(None).unwrap());
        assert!(set(Some(true)).unwrap());
        assert!(set(None).unwrap());
        let contents = dir.path().join(BUNDLE).join("Contents");
        for file in ["Info.plist", "document.wflow"] {
            assert!(
                std::process::Command::new("/usr/bin/plutil")
                    .args(["-lint", "-s"])
                    .arg(contents.join(file))
                    .status()
                    .unwrap()
                    .success()
            );
        }
        assert!(
            workflow(exe)
                .unwrap()
                .contains(r#"'/A '\'' &lt;&amp;$&gt;/TwinDesk' --send-files "$@""#)
        );
        assert!(!set(Some(false)).unwrap());
        assert!(set(Some(true)).unwrap());
        fs::write(contents.join("Info.plist"), "unrelated").unwrap();
        assert!(set(Some(false)).is_err());
        assert!(contents.join("document.wflow").exists());
    }
}
