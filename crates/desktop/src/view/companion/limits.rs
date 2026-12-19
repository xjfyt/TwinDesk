//! The tablet slot can be restricted before an invitation. An off master
//! switch always wins, even if the saved tablet preference is on.
use super::*;
use twindesk_runtime::TabletSharing;

#[derive(Clone, Copy)]
enum Scope {
    ClipOut,
    ClipIn,
    Pictures,
    FilesOut,
    FilesIn,
}
impl Scope {
    fn label(self) -> &'static str {
        match self {
            Self::ClipOut => "向平板发送剪贴板",
            Self::ClipIn => "接收平板剪贴板",
            Self::Pictures => "允许平板同步图片",
            Self::FilesOut => "向平板发送文件",
            Self::FilesIn => "接收平板文件",
        }
    }
    fn field(self, p: &mut TabletSharing) -> &mut bool {
        match self {
            Self::ClipOut => &mut p.send_clip,
            Self::ClipIn => &mut p.receive_clip,
            Self::Pictures => &mut p.pictures,
            Self::FilesOut => &mut p.send_files,
            Self::FilesIn => &mut p.receive_files,
        }
    }
    fn available(self, p: &Preferences) -> bool {
        match self {
            Self::ClipOut => p.clipboard && p.send_clip,
            Self::ClipIn => p.clipboard && p.receive_clip,
            Self::Pictures => {
                p.pictures
                    && p.clipboard
                    && ((p.send_clip && p.tablet_sharing.send_clip)
                        || (p.receive_clip && p.tablet_sharing.receive_clip))
            }
            Self::FilesOut => p.send_files,
            Self::FilesIn => p.receive_files,
        }
    }
}

impl Desktop {
    pub(in crate::view) fn tablet_sharing(
        &self,
        dark: bool,
        extra: Option<&View>,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.state;
        let prefs = &state.settings;
        let layout = Layout::read(state, extra);
        let binding = state.tablet_paired.as_ref().map(|p| p.binding);
        let blocked = self.saving
            || !can_arrange(state, extra)
            || state.presentation_until.is_some()
            || extra.is_some_and(|e| !e.tablet || e.peer.is_none());
        let mut panel = card(dark).child(
            hint(
                dark,
                "只限制平板协作，重连后保留。电脑之间的共享不变，灰色项目需先开启对应的共享设置。",
            )
            .py(px(8.)),
        );
        for scope in [
            Scope::ClipOut,
            Scope::ClipIn,
            Scope::Pictures,
            Scope::FilesOut,
            Scope::FilesIn,
        ] {
            let channel = self.file_peer.as_ref().map(|r| r.updates.clone());
            let label = scope.label();
            let allowed = scope.available(prefs);
            let mut sharing = prefs.tablet_sharing;
            let selected = *scope.field(&mut sharing);
            let control = Switch::new(label)
                .accessibility_label(tr(label))
                .color(rgb(ACCENT))
                .disabled(blocked || !allowed)
                .checked(selected && allowed)
                .on_click(cx.listener(move |app, on: &bool, _, cx| {
                    let live = app.runtime.snapshot();
                    let current = app.file_peer.as_ref().map(|w| &w.updates);
                    if !scope.available(&live.settings)
                        || live.presentation_until.is_some()
                        || live.tablet_paired.as_ref().map(|p| p.binding) != binding
                        || !(channel.is_none() && current.is_none()
                            || same_worker(channel.as_ref(), current))
                        || !app.layout_current(layout, cx)
                    {
                        app.message = "连接已改变，请重新操作".to_owned();
                        cx.notify();
                        return;
                    }
                    app.save(|p| *scope.field(&mut p.tablet_sharing) = *on, cx)
                }));
            panel = panel.child(row(label).child(control));
        }
        if extra.is_some_and(|p| p.sending || p.progress[1].is_some()) {
            panel = panel
                .child(hint(dark, "关闭文件方向会取消平板在该方向上进行中的传输。").pb(px(8.)));
        }
        panel
    }
}

#[cfg(test)]
mod tests {
    use super::{Preferences, Scope};
    #[test]
    fn tablet_switches_are_capped_by_main_directions() {
        let mut p = Preferences::default();
        p.clipboard = true;
        p.send_clip = false;
        p.receive_clip = true;
        p.pictures = true;
        p.send_files = true;
        p.receive_files = false;
        assert!(!Scope::ClipOut.available(&p));
        assert!(Scope::ClipIn.available(&p) && Scope::Pictures.available(&p));
        *Scope::ClipIn.field(&mut p.tablet_sharing) = false;
        assert!(!Scope::Pictures.available(&p));
        assert!(p.receive_clip && Scope::FilesOut.available(&p) && !Scope::FilesIn.available(&p));
    }
}
