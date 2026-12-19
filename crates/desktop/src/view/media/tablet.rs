//! TD-155. The primary view never holds the track or a grant.
use super::*;
use twindesk_runtime::{
    View as Device,
    tablet_playback::{Button as Key, Status},
};

pub(in crate::view) fn local(primary: &Device, extra: &Device) -> bool {
    primary.tablet_active
        && primary.settings.multi_device
        && primary.peer.is_some()
        && !primary.professional.busy
        && !primary.via_service
        && primary.mode == Mode::Home
        && !primary.alternate_input
        && primary.presentation_until.is_none()
        && extra.tablet
        && extra.peer.is_some()
        && extra.mode == Mode::Home
        && !extra.tablet_reverse
        && !extra.alternate_input
}

impl Desktop {
    pub(super) fn tablet_player(
        &self,
        tablet: &twindesk_runtime::View,
        dark: bool,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let session = &self.state;
        let worker = self.file_peer.as_ref().filter(|_| session.tablet_active)?;
        let name = tablet.peer.as_ref().filter(|_| tablet.tablet)?;
        let player = &tablet.tablet_playback;
        let enabled = local(session, tablet);
        let title = lang.text("平板正在播放", "Tablet playback");
        let epoch = tablet.session;
        let primary = session.session;
        let control = |key: Key, label: &'static str| {
            let channel = worker.updates.clone();
            let action = player.action(key);
            button(("tablet-playback", key as usize), label)
                .disabled(!enabled && key != Key::Stop)
                .on_click(cx.listener(move |app, _, _, cx| {
                    let main = app.runtime.snapshot();
                    if let Some(worker) = app
                        .file_peer
                        .as_ref()
                        .filter(|worker| channel.same_channel(&worker.updates))
                        && let extra = worker.snapshot()
                        && extra.tablet
                        && extra.session == epoch
                        && extra.peer.is_some()
                        && (key == Key::Stop || (main.session == primary && local(&main, &extra)))
                    {
                        app.message = worker
                            .submit(Command::Act(epoch, Action::TabletPlayback(action)))
                            .err()
                            .map(|e| e.to_string())
                            .unwrap_or_default();
                    } else {
                        app.message = "连接已改变，请重新操作".to_owned();
                    }
                    cx.notify();
                }))
        };
        let decision = if player.requested() {
            control(Key::Stop, lang.text("停止共享", "Stop sharing"))
        } else {
            control(
                Key::Open,
                lang.text("请求查看与控制", "Ask to view and control"),
            )
        };
        let mut panel = card(dark).child(
            line()
                .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                .child(decision),
        );
        let busy = lang.text(
            "通道繁忙，请稍后重试。",
            "Connection busy. Try again shortly.",
        );
        let instructions = if !enabled {
            lang.text(
                "请将键鼠切回本机并结束演示后再操作。",
                "Return control here and end presentation mode to use playback controls.",
            )
        } else {
            match &player.status {
                Status::Off => lang.text(
                    "平板确认后，可在本次连接查看曲目信息、播放或切歌。声音留在平板上。",
                    "After approval, see track details and control playback for this connection. Audio stays on the tablet.",
                ),
                Status::Requesting | Status::Waiting => lang.text(
                    "请在 60 秒内打开平板 TwinDesk 的「媒体」页，点「允许本次」。",
                    "Within 60 seconds, open Media in TwinDesk on the tablet and tap Allow once.",
                ),
                Status::Permission => lang.text(
                    "在平板 TwinDesk 的「媒体」页检查通知使用权，再返回该页确认。",
                    "Check notification access from Media on the tablet, then return there to confirm.",
                ),
                Status::Idle => lang.text(
                    "已允许本次控制。请先在平板上播放音乐或视频。",
                    "Access granted. Start music or video on the tablet.",
                ),
                Status::Ended => lang.text(
                    "平板已结束请求或撤回授权。",
                    "The tablet ended the request or revoked access.",
                ),
                Status::Expired => lang.text(
                    "请求已超时。请检查平板版本及「媒体」模块，然后重试。",
                    "Request timed out. Check the tablet version and Media module, then retry.",
                ),
                Status::Busy => busy,
                Status::Playing(track) => {
                    let subtitle = [track.artist.as_str(), track.app.as_str()]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ");
                    let mut buttons = line().flex_wrap().gap(px(6.));
                    if track.prev {
                        buttons = buttons.child(control(Key::Previous, lang.text("上一首", "Previous")));
                    }
                    if track.toggle {
                        let label = if track.playing {
                            lang.text("暂停", "Pause")
                        } else {
                            lang.text("播放", "Play")
                        };
                        buttons = buttons.child(control(Key::Toggle, label));
                    }
                    if track.next {
                        buttons = buttons.child(control(Key::Next, lang.text("下一首", "Next")));
                    }
                    panel = panel.child(divider(dark))
                        .child(div().pt(px(8.)).truncate().child(track.title.clone()))
                        .child(literal_hint(dark, subtitle).truncate());
                    if track.toggle || track.prev || track.next {
                        panel = panel.child(buttons);
                    }
                    if player.congested {
                        busy
                    } else if track.playing {
                        lang.text("平板正在播放", "Playing on the tablet")
                    } else {
                        lang.text("播放已暂停", "Playback paused")
                    }
                }
            }
        };
        Some(titled(
            title,
            panel.child(hint(dark, instructions).pb(px(10.))),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{Device, Mode, local};
    #[test]
    fn playback_is_local_only_and_never_for_a_file_companion() {
        let mut main = Device {
            tablet_active: true,
            peer: Some("main".into()),
            ..Default::default()
        };
        let mut extra = Device {
            peer: Some("peer".into()),
            ..Default::default()
        };
        assert!(!local(&main, &extra));
        extra.tablet = true;
        assert!(local(&main, &extra));
        main.via_service = true;
        assert!(!local(&main, &extra));
        main.via_service = false;
        main.mode = Mode::Driven;
        assert!(!local(&main, &extra));
        main.mode = Mode::Home;
        extra.tablet_reverse = true;
        assert!(!local(&main, &extra));
    }
}
