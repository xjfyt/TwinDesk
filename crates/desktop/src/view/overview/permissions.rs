//! Local settings and live sessions are different. Never infer that a peer
//! has accepted a capability just because its preference is enabled here.
use super::*;
use twindesk_runtime::View;

fn directions(send: bool, receive: bool) -> &'static str {
    match (send, receive) {
        (true, true) => "允许收发",
        (true, false) => "仅发送",
        (false, true) => "仅接收",
        _ => "已关闭",
    }
}

fn clipboard(p: &Preferences) -> &'static str {
    directions(p.clipboard && p.send_clip, p.clipboard && p.receive_clip)
}

fn stop_sending(p: &mut Preferences) {
    p.send_clip = false;
    p.device.send_notifications = false;
}

fn can_change_sharing(v: &View) -> bool {
    v.port != 0
        && v.peer.is_some()
        && v.mode == Mode::Home
        && !v.alternate_input
        && !v.professional.busy
        && v.code.is_none()
}

fn can_stop(v: &View) -> bool {
    can_change_sharing(v)
        && ((v.settings.clipboard && v.settings.send_clip) || v.settings.device.send_notifications)
}

impl Desktop {
    fn presentation_controls(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let v = &self.state;
        let epoch = v.session;
        let until = v.presentation_until;
        let disabled = self.saving || !can_change_sharing(v);
        let control = |minutes: u16, title: &'static str| {
            button(("present", usize::from(minutes)), title)
                .disabled(disabled)
                .on_click(cx.listener(move |app, _, _, cx| {
                    let now = app.runtime.snapshot();
                    if !app.saving
                        && app.state.session == epoch
                        && now.session == epoch
                        && can_change_sharing(&now)
                        && now.presentation_until == until
                    {
                        app.action(Action::Presentation(minutes), cx);
                    }
                }))
        };
        let mut panel = div().v_flex().pb(px(10.));
        let mut controls = row("演示勿扰");
        if let Some(end) = until {
            let minutes = end
                .saturating_duration_since(Instant::now())
                .as_millis()
                .div_ceil(60_000);
            let remaining = if v.settings.language == 1 {
                format!("{minutes} min left")
            } else {
                format!("剩余 {minutes} 分钟")
            };
            controls = controls
                .child(dot(rgb(ACCENT), 6.))
                .child(hint(dark, remaining))
                .child(control(0, "结束勿扰"));
        } else {
            for (minutes, label) in [(15, "15 分钟"), (30, "30 分钟"), (60, "60 分钟")] {
                controls = controls.child(control(minutes, label));
            }
        }
        panel = panel.child(controls).child(hint(
            dark,
            "暂停主连接的剪贴板自动发送和通知转发，静音通知横幅并拒绝新影音邀请。",
        ));
        if until.is_some() {
            panel = panel.child(hint(
                dark,
                "接收、手动发送、文件传输和现有影音继续。到时或断开即结束，按最新设置运行。",
            ));
        }
        if !can_change_sharing(v) && (v.mode != Mode::Home || v.alternate_input) {
            panel = panel.child(hint(dark, "请先将键鼠切回本机。"));
        }
        panel
    }

    pub(super) fn sharing_review(
        &self,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let v = &self.state;
        let p = &v.settings;
        let expanded = window.use_keyed_state("review-sharing", cx, |_, _| false);
        let open = *expanded.read(cx);
        let mut overview = card(dark).child(
            line()
                .child(details(
                    dark,
                    "共享范围",
                    "查看本机收发设置和其他已连接设备的权限。",
                ))
                .child(
                    button("show-sharing", if open { "收起" } else { "查看" }).on_click(
                        move |_, _, cx| {
                            expanded.update(cx, |show, cx| {
                                *show = !*show;
                                cx.notify();
                            })
                        },
                    ),
                ),
        );
        if v.peer.is_some() {
            overview = overview
                .child(divider(dark))
                .child(self.presentation_controls(dark, cx));
        }
        if !open {
            return overview;
        }
        let entry =
            |id: &'static str, title: &'static str, description: &'static str, page: Page| {
                line().child(details(dark, title, description)).child(
                    button(id, "管理")
                        .ghost()
                        .on_click(cx.listener(move |app, _, _, cx| app.navigate(page, cx))),
                )
            };
        let input = match (p.mouse && p.drive, p.mouse && p.driven) {
            (true, true) => "允许双向控制",
            (true, false) => "仅控制对方",
            (false, true) => "仅允许对方控制",
            _ => "已关闭",
        };
        let folders = match (
            p.send_files && p.folders.directory(false).is_some(),
            p.send_files && p.receive_files && p.folders.directory(true).is_some(),
        ) {
            (true, true) => "只读共享和双向同步",
            (true, false) => "只读共享",
            (false, true) => "双向同步",
            _ => "已关闭",
        };
        let sending = v.media.streams.iter().any(|s| s.live && s.sending);
        let receiving = v.media.streams.iter().any(|s| s.live && !s.sending);
        let media = if sending && receiving {
            "正在收发影音"
        } else if sending {
            "正在共享本机影音"
        } else if receiving {
            "正在接收影音"
        } else if !v.media.streams.is_empty() {
            "等待确认或启动"
        } else {
            "未共享"
        };
        overview = overview.child(divider(dark)).child(
            hint(
                dark,
                "主设备 · 以下为本机设置，实际收发还需对方支持并允许。",
            )
            .pt(px(8.)),
        );
        for item in [
            entry("review-input", "鼠标", input, Page::Mouse),
            entry(
                "review-keyboard",
                "键盘",
                if p.keyboard { "已开启" } else { "已关闭" },
                Page::Keyboard,
            ),
            entry("review-clipboard", "剪贴板", clipboard(p), Page::Clipboard),
            entry(
                "review-notifications",
                "通知",
                directions(
                    p.device.send_notifications,
                    p.device.receive_notifications || p.device.receive_original_notifications,
                ),
                Page::Notifications,
            ),
            entry(
                "review-files",
                "文件",
                directions(p.send_files, p.receive_files),
                Page::Files,
            ),
            entry("review-folders", "文件夹", folders, Page::Folders),
            entry("review-media", "影音共享", media, Page::Media),
        ] {
            overview = overview.child(item).child(divider(dark));
        }
        if can_stop(v) {
            let epoch = v.session;
            overview = overview
                .child(
                    line().child(
                        button("stop-clip-notify", "关闭剪贴板和通知发送")
                            .disabled(self.saving)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                let now = app.runtime.snapshot();
                                if epoch == app.state.session
                                    && now.session == epoch
                                    && can_stop(&now)
                                    && now.save_revision == app.state.save_revision
                                {
                                    app.save(stop_sending, cx);
                                }
                            })),
                    ),
                )
                .child(divider(dark));
        }
        if let Some(extra) = self.file_peer.as_ref().map(|r| r.snapshot())
            && let Some(name) = extra.peer
        {
            let access = match (
                p.send_files && extra.settings.send_files,
                v.alternate_input || v.edge_enabled,
            ) {
                (true, true) => "单向发送文件 · 已授权键鼠切换",
                (false, true) => "已授权键鼠切换",
                (true, false) => "仅发送文件",
                (false, false) => "文件发送已关闭",
            };
            overview = overview.child(Self::other_device(
                dark,
                "review-extra",
                "额外连接",
                name,
                access,
                cx,
            ));
        }
        if let Some(phone) = &v.phone.peer {
            let access = if v.phone.backup.open {
                "相册增量导入"
            } else if v.phone.gallery.open {
                "相册浏览"
            } else if v.phone.browser.open {
                "只读目录浏览"
            } else {
                "仅文件传输"
            };
            let info = format!(
                "{} · {}",
                tr(access),
                tr(directions(p.send_files, p.receive_files))
            );
            overview = overview.child(Self::other_device(
                dark,
                "review-phone",
                "手机文件",
                phone.clone(),
                &info,
                cx,
            ));
        }
        overview
    }
    fn other_device(
        dark: bool,
        id: &'static str,
        role: &'static str,
        name: String,
        access: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        line()
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(format!("{} · {}", tr(role), name)))
                    .child(hint(dark, access.to_owned())),
            )
            .child(
                button(id, "管理")
                    .ghost()
                    .on_click(cx.listener(|app, _, _, cx| app.navigate(Page::Connection, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{Preferences, clipboard, stop_sending};

    #[test]
    fn quick_stop_preserves_receiving_files_and_per_app_choices() {
        let mut p = Preferences::default();
        p.clipboard = true;
        p.send_clip = true;
        p.receive_clip = true;
        p.send_files = true;
        p.device.send_notifications = true;
        p.device.receive_notifications = true;
        p.device.send_apps.insert("Example".into());
        let original = p.clone();
        stop_sending(&mut p);
        assert_eq!(clipboard(&p), "仅接收");
        assert!(!p.device.send_notifications);
        p.device.send_notifications = true;
        p.send_clip = true;
        assert_eq!(p, original);
        p.clipboard = false;
        assert_eq!(clipboard(&p), "已关闭");
    }
}
