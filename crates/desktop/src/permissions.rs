//! Read-only probes for the local interactive application. The sign-in
//! process never opens GPUI and never calls these user-session APIs.
use super::Desktop;
use gpui_kit::Context;

#[derive(Default)]
pub(super) struct Access {
    pub busy: bool,
    #[cfg(target_os = "macos")]
    pub accessibility: bool,
    #[cfg(target_os = "macos")]
    pub input_monitoring: bool,
    #[cfg(windows)]
    pub elevated: bool,
    pub helper: bool,
}

impl Access {
    pub fn start(cx: &mut Context<Desktop>) -> Self {
        let mut access = Self::default();
        access.refresh(cx);
        access
    }

    // Keep the last result visible while returning from System Settings.
    fn refresh(&mut self, cx: &mut Context<Desktop>) {
        self.busy = true;
        let work = cx.background_executor().spawn(async { Self::probe() });
        cx.spawn(async move |this, cx| {
            let access = work.await;
            let _ = this.update(cx, |desktop, cx| {
                desktop.access = access;
                cx.notify();
            });
        })
        .detach();
    }

    pub fn missing_input(&self) -> Option<&'static str> {
        #[cfg(target_os = "macos")]
        if self.helper {
            return match (self.accessibility, self.input_monitoring) {
                (false, false) => Some("键鼠共享缺少「辅助功能」和「输入监控」权限。"),
                (false, true) => Some("键鼠共享缺少「辅助功能」权限。"),
                (true, false) => Some("键鼠共享缺少「输入监控」权限。"),
                (true, true) => None,
            };
        }
        None
    }

    fn probe() -> Self {
        #[cfg(target_os = "macos")]
        #[link(name = "ApplicationServices", kind = "framework")]
        unsafe extern "C" {
            fn AXIsProcessTrusted() -> u8;
            fn CGPreflightListenEventAccess() -> bool;
        }
        #[cfg(windows)]
        #[link(name = "shell32")]
        unsafe extern "system" {
            fn IsUserAnAdmin() -> i32;
        }
        // SAFETY: the system functions take no arguments, borrow no pointers,
        // and report current access without requesting or changing permissions.
        Self {
            busy: false,
            helper: twindesk_runtime::helper_installed(),
            #[cfg(target_os = "macos")]
            accessibility: unsafe { AXIsProcessTrusted() != 0 },
            #[cfg(target_os = "macos")]
            input_monitoring: unsafe { CGPreflightListenEventAccess() },
            #[cfg(windows)]
            elevated: unsafe { IsUserAnAdmin() != 0 },
        }
    }
}

impl Desktop {
    pub(super) fn refresh_access(&mut self, cx: &mut Context<Self>) {
        if !self.access.busy {
            self.access.refresh(cx);
            cx.notify();
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::Access;

    #[test]
    fn mac_access_reports_only_the_missing_permissions_without_prompting() {
        let mut access = Access::default();
        assert_eq!(access.missing_input(), None);
        access.helper = true;
        assert!(access.missing_input().unwrap().contains("和"));
        access.accessibility = true;
        assert_eq!(
            access.missing_input(),
            Some("键鼠共享缺少「输入监控」权限。")
        );
        access.accessibility = false;
        access.input_monitoring = true;
        assert_eq!(
            access.missing_input(),
            Some("键鼠共享缺少「辅助功能」权限。")
        );
        access.accessibility = true;
        assert_eq!(access.missing_input(), None);
    }
}
