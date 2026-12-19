//! The invited phone has its own identity and epoch. Never send a phone
//! confirmation or a shelf batch through the primary desktop session.
use super::*;
use gpui_kit::component::input::Input;
use twindesk_runtime::phone::{
    Action as Phone, BackupAction, BrowseAction, GalleryAction, PAGE, Permission, Selection,
};
mod backup;
mod browser;

fn one(index: usize) -> Selection {
    std::array::from_fn(|i| i == index)
}

fn pick(index: usize, dark: bool, selected: &Entity<Selection>, cx: &Context<Desktop>) -> Button {
    let selected = selected.clone();
    let on = selected.read(cx)[index];
    segment(
        ("phone-pick", index),
        if on { "已选" } else { "选择" },
        on,
        dark,
    )
    .on_click(move |_, _, cx| {
        selected.update(cx, |v, cx| {
            v[index] = !v[index];
            cx.notify();
        })
    })
}

fn batch(
    selected: &Entity<Selection>,
    available: Selection,
    import: Button,
    cx: &Context<Desktop>,
) -> Div {
    let selected = selected.clone();
    let current = *selected.read(cx);
    let all = available == current;
    let count = current.into_iter().filter(|on| *on).count();
    line()
        .child(div().flex_1().child(format!("{} · {count}", tr("已选"))))
        .child(
            button(
                "phone-select-all",
                if all { "清除选择" } else { "全选本页" },
            )
            .on_click(move |_, _, cx| {
                selected.update(cx, |v, cx| {
                    *v = if all { [false; PAGE] } else { available };
                    cx.notify();
                })
            }),
        )
        .child(import)
}

fn can_manage(state: &twindesk_runtime::View) -> bool {
    state.port != 0
        && state.mode == Mode::Home
        && !state.alternate_input
        && !state.professional.busy
        && state.code.is_none()
}

impl Desktop {
    fn phone_ready(&self) -> bool {
        !self.saving && can_manage(&self.state)
    }

    fn phone_command(&mut self, epoch: u64, action: Phone, cx: &mut Context<Self>) {
        if self.state.phone.session == epoch
            && (matches!(action, Phone::Close) || self.phone_ready())
        {
            self.forget_phone = false;
            self.submit(Command::Phone(epoch, action), cx);
        }
    }

    pub(super) fn phone_pairing(
        &self,
        dark: bool,
        name: &str,
        code: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let epoch = self.state.phone.session;
        let shown = code.to_owned();
        card(dark)
            .border_1()
            .border_color(rgb(if dark { 0xffb340 } else { 0xe8a10c }))
            .child(
                line()
                    .child(
                        div()
                            .v_flex()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .truncate()
                                    .child(format!("{} · {name}", tr("手机文件"))),
                            )
                            .child(
                                div()
                                    .font_weight(FontWeight::BOLD)
                                    .text_size(px(22.))
                                    .child(shown.clone()),
                            ),
                    )
                    .child(button("phone-reject", "拒绝").on_click(
                        cx.listener(move |app, _, _, cx| {
                            app.phone_command(epoch, Phone::Close, cx)
                        }),
                    ))
                    .child(
                        primary("phone-confirm", "数字相同")
                            .disabled(!self.phone_ready())
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.phone_command(epoch, Phone::Confirm(shown.clone()), cx)
                            })),
                    ),
            )
            .child(
                hint(
                    dark,
                    if self.state.code.is_some() {
                        "请先处理主连接的配对请求。"
                    } else {
                        "请与手机核对六位数字。此配对仅用于文件收发。"
                    },
                )
                .pb(px(8.)),
            )
    }

    fn locate_mobile(&mut self, cx: &mut Context<Self>) {
        if !self.phone_ready() || !self.state.mobile_search_available() {
            return;
        }
        let Ok(ip) = self
            .mobile_address
            .read(cx)
            .value()
            .trim()
            .parse::<std::net::Ipv4Addr>()
        else {
            self.message = "请输入手机或平板的局域网 IPv4 地址".into();
            cx.notify();
            return;
        };
        if !twindesk_session::discovery::mobile_target(ip) || self.state.addresses.contains(&ip) {
            self.message = "请输入手机或平板的局域网 IPv4 地址".into();
            cx.notify();
            return;
        }
        if self
            .mobile_lookup
            .is_some_and(|(_, at)| at.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        self.mobile_lookup = Some((ip, Instant::now()));
        self.submit(Command::ProbeMobile(ip), cx);
        cx.spawn(async move |this, cx| {
            for seconds in [1, 3] {
                cx.background_executor()
                    .timer(Duration::from_secs(seconds))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn phone_files(
        &self,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.state;
        let phone = &state.phone;
        let epoch = phone.session;
        let enabled = state.settings.send_files || state.settings.receive_files;
        let ready = self.phone_ready();
        let mut body = card(dark).child(
            hint(
                dark,
                if state.tablet_connected {
                    "平板已连接。另一台手机可通过「仅传文件」同时在线。"
                } else {
                    "手机和平板独立配对，保留电脑主连接。Android 平板首次通过局域网配对，之后也可用 USB 数据线。"
                },
            )
            .py(px(10.)),
        );
        if phone.active {
            let name = phone.peer.as_ref().unwrap_or(&phone.target);
            if !state.tablet_active {
                body = body.child(
                    hint(
                        dark,
                        "本设备仅传文件。另一台 Android 平板可单独连接，使用键鼠和剪贴板。",
                    )
                    .pb(px(8.)),
                );
            }
            let close = if phone.peer.is_some() {
                "断开"
            } else {
                "取消"
            };
            body = body.child(divider(dark)).child(
                line()
                    .child(literal_details(
                        dark,
                        name.clone(),
                        i18n::status(&phone.status),
                    ))
                    .child(button("phone-close", close).on_click(cx.listener(
                        move |app, _, _, cx| app.phone_command(epoch, Phone::Close, cx),
                    ))),
            );
            if phone.peer.is_some() {
                body = body
                    .child(divider(dark))
                    .child(self.phone_transfer(dark, cx));
                if state.settings.receive_files {
                    if !phone.browser.open {
                        body = body
                            .child(divider(dark))
                            .child(self.phone_gallery(dark, window, cx));
                    }
                    if !phone.gallery.open {
                        body = body
                            .child(divider(dark))
                            .child(self.phone_browser(dark, window, cx));
                    }
                }
            } else if phone.code.is_none() {
                body = body.child(line()
                    .child(hint(dark,"请先退出旧的配对提示，在手机或平板上选择名称以「· Mobile」结尾的邀请。").flex_1().min_w_0())
                    .child(button("phone-resend","重新邀请")
                        .disabled(!ready || !phone.can_resend)
                        .on_click(cx.listener(move |app,_,_,cx| app.phone_command(epoch, Phone::Resend, cx)))));
            }
            if phone.peer.is_none() || self.file_peer.is_some() || state.peer.is_none() {
                return body;
            }
        }
        if !phone.active && !phone.status.is_empty() {
            body = body.child(literal_hint(dark, i18n::status(&phone.status)).pb(px(10.)));
        }
        if !phone.active
            && let Some(saved) = &phone.paired
        {
            let confirm = self.forget_phone;
            body = body.child(divider(dark)).child(
                line()
                    .child(literal_details(
                        dark,
                        saved.name.clone(),
                        tr(if confirm {
                            "仅移除手机文件配对"
                        } else {
                            "已配对"
                        }),
                    ))
                    .when(confirm, |el| {
                        el.child(button("phone-keep", "取消").on_click(cx.listener(
                            |app, _, _, cx| {
                                app.forget_phone = false;
                                cx.notify();
                            },
                        )))
                    })
                    .child(
                        button(
                            "phone-forget",
                            if confirm {
                                "确认移除"
                            } else {
                                "忘记设备"
                            },
                        )
                        .when(confirm, |b| b.danger())
                        .disabled(!ready)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if confirm && app.forget_phone {
                                app.phone_command(epoch, Phone::Forget, cx);
                            } else if app.state.phone.session == epoch && !app.state.phone.active {
                                app.forget_phone = true;
                                cx.notify();
                            }
                        })),
                    ),
            );
        }
        if !state.mobile_search_available() {
            return body;
        }
        let tip = if !enabled && state.tablet_active {
            "请先在「文件共享」开启发送或接收文件。"
        } else if state.mode != Mode::Home || state.alternate_input {
            "请先将键鼠切回本机。"
        } else {
            "请在同一局域网的手机或平板上打开 TwinDesk。未发现时，输入移动设备的 IP 查找。"
        };
        body = body.child(divider(dark)).child(
            line().child(hint(dark, tip).min_w_0().flex_1()).child(
                button("phone-refresh", "刷新")
                    .on_click(cx.listener(|app, _, _, cx| app.submit(Command::Refresh, cx))),
            ),
        );
        body = body.child(
            line()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.mobile_address).small().cleanable(true)),
                )
                .child(
                    button("find-tablet", "按 IP 查找")
                        .disabled(
                            !ready
                                || self
                                    .mobile_lookup
                                    .is_some_and(|(_, at)| at.elapsed() < Duration::from_secs(1)),
                        )
                        .on_click(cx.listener(|app, _, _, cx| app.locate_mobile(cx))),
                ),
        );
        if let Some((ip, at)) = self.mobile_lookup
            && !state
                .nearby
                .iter()
                .any(|d| d.platform.mobile() && d.addresses.iter().any(|a| *a.ip() == ip))
            && self.mobile_address.read(cx).value().trim() == ip.to_string()
        {
            body = body.child(hint(
                dark,
                if at.elapsed() < Duration::from_secs(4) {
                    "正在等待移动设备回应…"
                } else {
                    "未收到回应。请检查 IP、移动端的本地网络权限和 Wi-Fi 设备隔离。"
                },
            ));
        }
        if !state.tablet_active
            && let Some(paired) = &state.tablet_paired
        {
            let binding = paired.binding;
            let confirm = self.forget_tablet == Some(binding);
            body = body.child(divider(dark)).child(
                line()
                    .child(literal_details(dark, paired.name.clone(), tr("平板协作")))
                    .when(confirm, |el| {
                        el.child(button("cancel-forget-tablet", "取消").on_click(cx.listener(
                            |app, _, _, cx| {
                                app.forget_tablet = None;
                                cx.notify();
                            },
                        )))
                    })
                    .child(
                        button(
                            "forget-tablet",
                            if confirm {
                                "确认移除"
                            } else {
                                "忘记平板配对"
                            },
                        )
                        .when(confirm, |button| button.danger())
                        .disabled(!ready || state.tablet_active)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if confirm && app.forget_tablet == Some(binding) {
                                app.forget_tablet = None;
                                app.submit(Command::ForgetTablet(binding), cx);
                            } else {
                                app.forget_tablet = Some(binding);
                                cx.notify();
                            }
                        })),
                    ),
            );
        }
        if let Some(paired) = &state.tablet_paired
            && self.file_peer.is_none()
            && state.peer.is_some()
            && !state.via_service
        {
            body = body.child(divider(dark)).child(self.android_cable(
                dark,
                paired.binding,
                ready && state.may_add_tablet(&paired.id) && state.presentation_until.is_none(),
                cx,
            ));
        }
        let mut index = 0usize;
        let mut android_help = false;
        for d in state.nearby.iter().filter(|d| d.platform.mobile()) {
            if phone.active && (d.platform != Platform::Android || !state.may_add_tablet(&d.id))
                || state.tablet_active && !state.may_add_phone(&d.id)
            {
                continue;
            }
            if d.platform == Platform::Android && !android_help && !state.tablet_active {
                android_help = true;
                body = body.child(divider(dark)).child(hint(dark, if state.peer.is_none() {
                    "主电脑连接后可启用平板协作。仅传文件可直接邀请。"
                } else if state.via_service || state.presentation_until.is_some() {
                    "平板协作需退出演示模式，并使用普通桌面连接。"
                } else if self.file_peer.is_some() {
                    "请在额外电脑卡片点「保留文件连接」或关闭连接，再使用平板协作。"
                } else {
                    "平板协作将按本机设置同步剪贴板和收发文件。键鼠需 Android full 版和无障碍授权。"
                }));
            }
            let primary = state.paired.as_ref().is_some_and(|p| p.id == d.id);
            let other = phone.paired.as_ref().is_some_and(|p| p.id != d.id);
            let os = if d.platform == Platform::Ios {
                "iOS"
            } else {
                "Android"
            };
            for &addr in &d.addresses {
                let id = d.id.clone();
                let label = if primary {
                    "已用作主连接"
                } else if other {
                    "请先移除原手机"
                } else if d.invitation_sent {
                    "已邀请"
                } else {
                    "仅传文件"
                };
                body = body.child(divider(dark)).child(
                    line()
                        .child(literal_details(
                            dark,
                            d.name.clone(),
                            format!("{os} · {}", addr.ip()),
                        ))
                        .when(
                            d.platform == Platform::Android
                                && !primary
                                && state.may_add_tablet(&id),
                            |line| {
                                let target = id.clone();
                                let other =
                                    state.tablet_paired.as_ref().is_some_and(|p| p.id != target);
                                line.child(
                                    button(
                                        ("tablet-connect", index),
                                        if other {
                                            "请先移除原平板"
                                        } else if state.tablet_paired.is_some() {
                                            "连接到本机"
                                        } else {
                                            "平板协作"
                                        },
                                    )
                                    .disabled(
                                        !ready
                                            || other
                                            || state.peer.is_none()
                                            || state.tablet_active
                                            || state.via_service
                                            || state.presentation_until.is_some()
                                            || self.file_peer.is_some()
                                            || d.invitation_sent,
                                    )
                                    .on_click(cx.listener(
                                        move |app, _, _, cx| {
                                            app.invite_tablet(target.clone(), addr, cx)
                                        },
                                    )),
                                )
                            },
                        )
                        .when(!phone.active, |line| {
                            line.child(
                                button(("phone-invite", index), label)
                                    .disabled(
                                        !ready
                                            || !enabled
                                            || primary
                                            || other
                                            || d.invitation_sent
                                            || self.forget_phone,
                                    )
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        app.phone_command(
                                            epoch,
                                            Phone::Invite(id.clone(), addr),
                                            cx,
                                        )
                                    })),
                            )
                        }),
                );
                index += 1;
            }
        }
        body
    }

    fn phone_gallery(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        use GalleryAction::*;
        let phone = &self.state.phone;
        let gallery = &phone.gallery;
        let epoch = phone.session;
        let revision = gallery.revision;
        let ready = self.phone_ready();
        let action = |cx: &Context<Self>, id: ElementId, text: &'static str, a: GalleryAction| {
            button(id, text)
                .disabled(!ready || (gallery.loading && !matches!(a, Close)))
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.phone_command(epoch, Phone::Gallery(revision, a), cx);
                }))
        };
        let mut panel = div().v_flex().flex_none().pb(px(8.));
        if !gallery.open {
            panel = panel.child(
                line()
                    .child(details(
                        dark,
                        "手机相册",
                        "仅本次连接浏览照片和视频，手机可能从云端下载。",
                    ))
                    .child(action(cx, "gallery-open".into(), "浏览相册", Open)),
            );
            if let Some(msg) = gallery.notice {
                panel = panel.child(hint(dark, msg));
            }
            return panel;
        }
        if !ready {
            return panel.child(line().child(hint(dark, "请先将键鼠切回本机。")));
        }
        panel = panel.child(
            row("手机相册")
                .when(!phone.backup.open, |el| {
                    el.child(action(cx, "gallery-refresh".into(), "刷新", Refresh))
                })
                .child(action(cx, "gallery-close".into(), "关闭相册", Close)),
        );
        if !gallery.loading
            && gallery.backup
            && matches!(
                gallery.permission,
                Permission::Granted | Permission::Partial
            )
        {
            panel = panel.child(self.phone_backup(dark, cx));
            if phone.backup.open {
                return panel;
            }
        }
        let message = if gallery.loading {
            Some("正在读取手机相册…")
        } else {
            gallery.notice.or(match gallery.permission {
                Permission::Ask => Some("请在手机上确认照片权限。"),
                Permission::Denied => Some("请在手机系统设置中允许 TwinDesk 访问照片后刷新。"),
                Permission::Partial => Some("仅显示手机已授权的照片和视频。"),
                _ => None,
            })
        };
        if let Some(msg) = message {
            panel = panel.child(hint(dark, msg));
        }
        if gallery.permission == Permission::Ask {
            panel =
                panel.child(line().child(action(cx, "gallery-ask".into(), "请求照片权限", Ask)));
        }
        let selected = window.use_keyed_state(format!("gallery-{epoch}-{revision}"), cx, |_, _| {
            [false; PAGE]
        });
        let current = *selected.read(cx);
        let choosing = current.contains(&true);
        if !gallery.items.is_empty() {
            let available = std::array::from_fn(|i| i < gallery.items.len());
            let import = action(cx, "gallery-batch".into(), "导入所选", Import(current))
                .disabled(!choosing || phone.receiving);
            panel = panel.child(batch(&selected, available, import, cx));
        }
        for (index, photo) in gallery.items.iter().enumerate() {
            let mut preview = div()
                .size(px(48.))
                .flex_none()
                .rounded(px(6.))
                .overflow_hidden()
                .bg(rgba(0x80808016))
                .flex()
                .items_center()
                .justify_center();
            if let Some(frame) = &photo.thumbnail {
                // Keep the key alive for as long as the corresponding GPUI texture.
                let key = Arc::as_ptr(frame) as usize;
                let image = window.use_keyed_state(("gallery-thumb", key), cx, |_, cx| {
                    let image = Arc::new(RenderImage::new([frame.as_ref().clone()]));
                    let texture = image.clone();
                    let keep = Arc::downgrade(frame);
                    cx.on_release(move |_, cx| {
                        drop(keep);
                        cx.drop_image(texture, None);
                    })
                    .detach();
                    image
                });
                preview = preview.child(
                    img(image.read(cx).clone())
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                );
            } else {
                preview = preview.child(hint(dark, format!("{:02}", index + 1)));
            }
            let mut info = tr(if photo.video { "视频" } else { "照片" }).to_owned();
            let (width, height) = photo.dimensions;
            if width > 0 && height > 0 {
                info.push_str(&format!(" · {width} × {height}"));
            }
            if photo.size > 0 {
                info.push_str(&format!(
                    " · {}",
                    twindesk_runtime::transfer_size(photo.size)
                ));
            }
            panel = panel.child(
                line()
                    .child(preview)
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().child(photo.name.clone()))
                            .child(literal_hint(dark, info).truncate()),
                    )
                    .child(pick(index, dark, &selected, cx))
                    .when(!choosing, |el| {
                        el.child(
                            action(
                                cx,
                                ("gallery-save", index).into(),
                                "导入原件",
                                Import(one(index)),
                            )
                            .disabled(phone.receiving),
                        )
                    }),
            );
        }
        if !gallery.loading && (gallery.previous || gallery.next) {
            panel = panel.child(
                line()
                    .child(
                        action(cx, "gallery-prev".into(), "上一页", Previous)
                            .disabled(!gallery.previous),
                    )
                    .child(
                        action(cx, "gallery-next".into(), "下一页", Next).disabled(!gallery.next),
                    ),
            );
        }
        panel
    }

    pub(super) fn phone_transfer(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let phone = &self.state.phone;
        let epoch = phone.session;
        let ready = self.phone_ready();
        let paused = phone.paused;
        let mut body =
            div().v_flex().flex_none().child(
                line()
                    .when(self.page == Page::Files, |el| {
                        el.child(div().flex_1().min_w_0().truncate().child(format!(
                            "{} · {}",
                            tr("手机文件"),
                            phone.peer.as_deref().unwrap_or_default()
                        )))
                    })
                    .when(
                        matches!(self.page, Page::Connection | Page::Devices),
                        |el| {
                            el.child(
                                button("phone-add", "添加文件")
                                    .disabled(!ready || !self.state.settings.send_files)
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        app.choose(Choose::ShelfFiles, cx)
                                    })),
                            )
                            .child(button("phone-shelf", "文件暂存架").on_click(
                                cx.listener(|app, _, _, cx| app.navigate(Page::Files, cx)),
                            ))
                            .child(div().flex_1())
                        },
                    )
                    .child(
                        button(
                            "phone-send",
                            format!("{} ({})", tr("发送暂存架给手机"), self.shelf.len()),
                        )
                        .disabled(
                            !ready
                                || self.shelf.is_empty()
                                || !self.state.settings.send_files
                                || phone.sending
                                || paused,
                        )
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.phone_command(epoch, Phone::Send(app.shelf.clone()), cx)
                        })),
                    ),
            );
        if matches!(self.page, Page::Connection | Page::Devices) && !self.shelf.is_empty() {
            body = body
                .child(hint(dark, "将发送暂存架中的全部项目，请先核对文件和接收设备。").pb(px(8.)));
        }
        let sending = phone.sending || phone.progress[0].is_some();
        let receiving = phone.receiving || phone.progress[1].is_some();
        if sending || paused || receiving {
            let status = if paused {
                "发送已暂停"
            } else if sending && receiving {
                "正在双向传输"
            } else if sending {
                "正在发送"
            } else {
                "正在接收"
            };
            body = body.child(
                row(status)
                    .when(phone.sending || paused, |el| {
                        el.child(
                            button(
                                "phone-pause",
                                if paused {
                                    "继续发送"
                                } else {
                                    "暂停发送"
                                },
                            )
                            .disabled(!ready)
                            .on_click(cx.listener(
                                move |app, _, _, cx| {
                                    app.phone_command(epoch, Phone::Pause(!paused), cx)
                                },
                            )),
                        )
                    })
                    .child(
                        button("phone-cancel-files", "取消手机传输")
                            .disabled(!ready)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.phone_command(epoch, Phone::CancelFiles, cx)
                            })),
                    ),
            );
        }
        for (i, item) in phone.progress.iter().enumerate() {
            if let Some(item) = item {
                body = body.child(
                    literal_hint(dark, sharing::progress_text(item, i == 1, phone.paused))
                        .pb(px(8.)),
                );
            }
        }
        if !phone.files.is_empty() {
            body = body.child(literal_hint(dark, i18n::status(&phone.files)).pb(px(8.)));
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::{Mode, can_manage};

    #[test]
    fn phone_actions_can_coexist_with_a_primary_session_but_need_local_control() {
        let mut state = twindesk_runtime::View {
            port: 47800,
            peer: Some("desktop".into()),
            ..Default::default()
        };
        assert!(can_manage(&state));
        state.alternate_input = true;
        assert!(!can_manage(&state));
        state.alternate_input = false;
        state.mode = Mode::Driven;
        assert!(!can_manage(&state));
        state.mode = Mode::Home;
        state.professional.busy = true;
        assert!(!can_manage(&state));
        state.professional.busy = false;
        state.code = Some(("computer".into(), "123456".into()));
        assert!(!can_manage(&state));
    }
}
