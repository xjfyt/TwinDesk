//! Explicit, one-shot history paste. The clipboard worker returns only
//! its private write's sequence. A peer cannot submit any target handle.
use super::{Desktop, Mode, View, paste::Target, platform, tr};
use gpui_kit::*;
use std::time::{Duration, Instant};
use twindesk_runtime::Action;

const MANUAL: &str = "已停止自动粘贴，请核对剪贴板后手动粘贴";
const STALE: &str = "目标或剪贴板已变化，请重新打开最近记录";

#[derive(Clone, Copy)]
pub(super) struct Origin {
    target: Target,
    session: u64,
    opened: Instant,
    busy: bool,
}

impl Origin {
    fn valid(self, view: &View) -> bool {
        self.opened.elapsed() < Duration::from_secs(60)
            && view.session == self.session
            && view.mode == Mode::Home
            && !view.alternate_input
            && view.peer.is_some()
            && view.settings.clipboard
            && view.settings.history_shortcut
    }
}

impl Desktop {
    pub(crate) fn capture_history_target(&mut self) {
        let view = self.runtime.snapshot();
        self.integration.history = platform::target()
            .map(|target| Origin {
                target,
                session: self.state.session,
                opened: Instant::now(),
                busy: false,
            })
            .filter(|origin| origin.valid(&view));
    }

    fn history_active(&self, origin: Origin) -> bool {
        self.quick_history
            && self.page == crate::Page::Clipboard
            && self
                .integration
                .history
                .is_some_and(|o| o.opened == origin.opened)
            && origin.valid(&self.state)
            && origin.valid(&self.runtime.snapshot())
    }

    pub(crate) fn paste_history(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = crate::resident::windows::hwnd(window).map(|hwnd| hwnd as usize) else {
            return;
        };
        let Some(mut origin) = self.integration.history.filter(|o| {
            !o.busy && self.history_active(*o) && platform::history_ready(o.target, panel)
        }) else {
            self.message = tr(STALE).into();
            cx.notify();
            return;
        };
        origin.busy = true;
        self.integration.history = Some(origin);
        let (tx, rx) = flume::bounded(1);
        self.action(Action::Recall(id, origin.target.sequence, tx), cx);
        if !self.message.is_empty() {
            self.integration.history = None;
            return;
        }
        cx.spawn(async move |this, cx| {
            let reply = tokio::select! {
                result = rx.recv_async() => result.ok(),
                _ = cx.background_executor().timer(Duration::from_secs(4)) => None,
            };
            drop(rx);
            let copied = reply.and_then(Result::ok).map(|sequence| Target {
                sequence,
                ..origin.target
            });
            // SetForegroundWindow can synchronously dispatch window messages.
            // Call it outside the GPUI entity borrow.
            let focused = copied.filter(|target| {
                this.update(cx, |app, _| app.history_active(origin))
                    .unwrap_or(false)
                    && platform::return_focus(*target, panel)
            });
            if focused.is_some() {
                cx.background_executor()
                    .timer(Duration::from_millis(90))
                    .await;
            }
            let _ = this.update(cx, |app, cx| {
                if !app.history_active(origin) {
                    return;
                }
                app.integration.history = None;
                if let Some(target) = focused
                    && platform::paste_key(target, MANUAL).is_ok()
                {
                    app.quick_history = false;
                } else {
                    app.message = tr(if copied.is_some() { MANUAL } else { STALE }).into();
                }
                cx.notify();
            });
        })
        .detach();
    }
}
