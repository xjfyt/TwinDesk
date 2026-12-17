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
        let work = cx.background_executor().spawn(async { Self::probe() });
        cx.spawn(async move |this, cx| {
            let access = work.await;
            let _ = this.update(cx, |desktop, cx| {
                desktop.access = access;
                cx.notify();
            });
        })
        .detach();
        Self {
            busy: true,
            ..Self::default()
        }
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
            self.access = Access::start(cx);
            cx.notify();
        }
    }
}
