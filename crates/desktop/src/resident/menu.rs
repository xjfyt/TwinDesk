//! Shared desktop shortcuts. Navigation never toggles a sharing permission,
//! changes the input target, or forwards an action to a selected peer.
use super::Desktop;
use crate::Page;
use gpui_kit::Context;
use twindesk_core::Mode;
use twindesk_runtime::{Action, View};

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Command {
    Show,
    Home,
    Open(Page),
    Quit,
}

// Keep the original D-Bus IDs for Show, General and Quit even though their
// positions have changed. Menu labels are localized on the GPUI thread.
pub(super) const GENERAL: i32 = 2;
pub(super) const HOME: i32 = 4;
pub(super) const ITEMS: [(i32, &str, Command); 13] = [
    (1, "显示 TwinDesk", Command::Show),
    (HOME, "返回本机", Command::Home),
    (5, "连接", Command::Open(Page::Connection)),
    (6, "多设备", Command::Open(Page::Devices)),
    (7, "鼠标", Command::Open(Page::Mouse)),
    (8, "键盘", Command::Open(Page::Keyboard)),
    (9, "剪贴板", Command::Open(Page::Clipboard)),
    (13, "随手发", Command::Open(Page::Chat)),
    (10, "文件共享", Command::Open(Page::Files)),
    (11, "活动", Command::Open(Page::Activity)),
    (12, "诊断", Command::Open(Page::Diagnostics)),
    (GENERAL, "通用设置…", Command::Open(Page::General)),
    (3, "退出 TwinDesk", Command::Quit),
];

pub(super) fn command(id: i32) -> Option<Command> {
    ITEMS.iter().find(|item| item.0 == id).map(|item| item.2)
}

fn can_return(state: &View) -> bool {
    state.peer.is_some()
        && (state.mode != Mode::Home || state.alternate_input || state.controls.direct.exclusive())
}

impl Desktop {
    /// Use the same session-bound action as the Mouse page. The primary
    /// router revokes a companion loan before reacquiring the local helper.
    pub(super) fn tray_home(&mut self, cx: &mut Context<Self>) {
        if can_return(&self.state) {
            self.action(Action::Home, cx);
        }
    }

    pub(super) fn tray_open(&mut self, page: Page, cx: &mut Context<Self>) {
        self.quick_history = false;
        self.navigate(page, cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_are_unique_and_home_cannot_start_control() {
        for (id, _, expected) in ITEMS {
            assert!(id > 0 && command(id) == Some(expected));
            assert_eq!(ITEMS.iter().filter(|entry| entry.0 == id).count(), 1);
        }
        assert!(command(0).is_none() && command(-1).is_none() && command(i32::MAX).is_none());
        assert!(command(1) == Some(Command::Show));
        assert!(command(2) == Some(Command::Open(Page::General)));
        assert!(command(3) == Some(Command::Quit));
        assert!(command(4) == Some(Command::Home));
        let mut state = View::default();
        assert!(!can_return(&state));
        state.peer = Some("peer".into());
        assert!(!can_return(&state));
        state.alternate_input = true;
        assert!(can_return(&state));
        state.alternate_input = false;
        for mode in [Mode::Driving, Mode::Driven] {
            state.mode = mode;
            assert!(can_return(&state));
        }
        state.peer = None;
        assert!(!can_return(&state));
    }
}
