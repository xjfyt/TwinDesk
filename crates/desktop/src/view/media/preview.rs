//! The page owns the request. Losing the lease revokes it even if the
//! command queue is saturated or the control button is never clicked.
use super::*;
use twindesk_runtime::tablet_preview::Status;

impl Desktop {
    pub(super) fn tablet_preview(
        &self,
        extra: &twindesk_runtime::View,
        dark: bool,
        lang: Language,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let primary = self.state.session;
        let worker = self
            .file_peer
            .as_ref()
            .filter(|_| self.state.tablet_active)?;
        let name = extra.peer.as_ref().filter(|_| extra.tablet)?;
        let epoch = extra.session;
        let channel = worker.updates.clone();
        let view = &extra.tablet_preview;
        let enabled = tablet_local(&self.state, extra) && window.is_window_active();
        let active = view.active();
        let lease = window.use_keyed_state("tablet-preview-owner", cx, |window, cx| {
            cx.observe_window_activation(
                window,
                |owner: &mut Option<flume::Sender<()>>, window, _| {
                    if !window.is_window_active() {
                        owner.take();
                    }
                },
            )
            .detach();
            None::<flume::Sender<()>>
        });
        if !enabled && lease.read(cx).is_some() {
            lease.update(cx, |value, _| {
                value.take();
            });
        }
        let label = if active {
            lang.text("停止预览", "Stop preview")
        } else {
            lang.text("请求预览", "Request preview")
        };
        let control = button("tablet-preview", label)
            .disabled(!enabled && !active)
            .on_click(cx.listener(move |app, _, window, cx| {
                if active {
                    lease.update(cx, |value, _| {
                        value.take();
                    });
                    return;
                }
                let main = app.runtime.snapshot();
                if let Some(worker) = app
                    .file_peer
                    .as_ref()
                    .filter(|w| channel.same_channel(&w.updates))
                    && let tablet = worker.snapshot()
                    && main.session == primary
                    && tablet.session == epoch
                    && tablet_local(&main, &tablet)
                    && app.page == Page::Media
                    && window.is_window_active()
                    && !tablet.tablet_preview.active()
                    && lease
                        .read(cx)
                        .as_ref()
                        .is_none_or(flume::Sender::is_disconnected)
                {
                    let (action, owner) = tablet.tablet_preview.request();
                    match worker.submit(Command::Act(epoch, Action::TabletPreview(action))) {
                        Ok(()) => {
                            lease.update(cx, |value, _| *value = Some(owner));
                            app.message.clear();
                        }
                        Err(e) => app.message = e.to_string(),
                    }
                } else {
                    app.message = "连接已改变，请重新操作".to_owned();
                }
                cx.notify();
            }));
        let help = if !enabled {
            lang.text(
                "请将键鼠切回本机并结束演示后再操作。",
                "Return control here and end presentation mode to preview.",
            )
        } else {
            match view.status {
            Status::Off=>lang.text("仅查看画面，最高 5 帧/秒，不传声音。离开本页或切换窗口即停止。","View only, up to 5 fps without audio. Leaving this page or switching windows stops the preview."),
            Status::Waiting=>lang.text("请在 60 秒内打开平板的「媒体」，点「允许本次」并确认系统录屏授权。","Within 60 seconds, open Media on the tablet, tap Allow once and confirm screen capture."),
            Status::Streaming if view.frame.is_none()=>lang.text("已获授权，等待平板画面。","Access granted. Waiting for the first frame."),
            Status::Streaming if view.interval_ms>200=>lang.text("连接繁忙，已降低预览帧率。离开本页或切换窗口即停止。","The connection is busy. Preview is running at a lower frame rate. Leaving this page or window stops it."),
            Status::Streaming=>lang.text("只读预览中，离开本页或切换窗口即停止。","View only. Leaving this page or switching windows stops the preview."),
            Status::Denied=>lang.text("平板未允许本次预览。","The tablet did not allow this preview."),
            Status::Ended=>lang.text("平板已结束预览。","The tablet ended the preview."),
            Status::Timeout=>lang.text("请求超时。请检查平板版本和「媒体」模块后重试。","Timed out. Check the tablet version and Media module, then try again."),
            Status::Error=>lang.text("预览中断，请检查平板录屏权限和连接后重试。","Preview interrupted. Check screen capture permission and the connection, then retry."),
        }
        };
        let mut panel = card(dark).child(
            line()
                .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                .child(control),
        );
        if enabled && let Some(frame) = &view.frame {
            panel = panel.child(frame_picture(
                div()
                    .w_full()
                    .h(px(320.))
                    .bg(rgb(0x101012))
                    .overflow_hidden(),
                frame,
                "tablet-preview-texture",
                window,
                cx,
            ));
        }
        Some(titled(
            lang.text("平板屏幕预览", "Tablet screen preview"),
            panel.child(hint(dark, help).pb(px(10.))),
        ))
    }
}
