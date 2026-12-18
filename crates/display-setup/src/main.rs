#![cfg_attr(windows, windows_subsystem = "windows")]
//! Standalone, interactive installer. No service, network, or path arguments.
#[cfg(windows)]
mod driver;

#[cfg(windows)]
fn main() {
    use windows_sys::Win32::UI::{Shell::IsUserAnAdmin, WindowsAndMessaging::*};
    if !std::env::args_os().skip(1).eq(["--install"]) {
        return;
    }
    let show = |text: &str, flags| unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            driver::wide(text).as_ptr(),
            windows_sys::core::w!("TwinDesk · MttVDD"),
            flags,
        )
    };
    if unsafe { IsUserAnAdmin() } == 0 {
        show(
            "请从 TwinDesk 影音页发起安装并确认管理员提示。",
            MB_ICONWARNING,
        );
        return;
    }
    let confirm = "安装 MttVDD 虚拟显示驱动？\n\nWindows 将增加持久虚拟显示设备，可能短暂闪屏或改变窗口位置。停止共享或卸载 TwinDesk 后设备仍保留。不会安装 VddSwitch 服务或改写已有配置。\n\nInstall a persistent virtual display? Windows may rearrange windows. The device remains after sharing or uninstalling TwinDesk.";
    if show(confirm, MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION) != IDYES {
        return;
    }
    match driver::install() {
        Ok(message) => {
            show(message, MB_ICONINFORMATION);
        }
        Err(error) => {
            show(
                &format!("未完成安装 / Installation incomplete\n{error:#}"),
                MB_ICONERROR,
            );
        }
    }
}

#[cfg(not(windows))]
fn main() {}
