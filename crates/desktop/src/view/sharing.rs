use super::*;
use gpui_kit::component::input::Textarea;

impl Desktop {
    pub(super) fn clipboard(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let p = &self.state.settings;
        let directions = rows(
            dark,
            [
                self.toggle("共享本机剪贴板", |p| &mut p.send_clip, cx),
                self.toggle("接收对方的剪贴板", |p| &mut p.receive_clip, cx),
            ],
        );
        let options = rows(
            dark,
            [
                self.choices(
                    dark,
                    "同步时机",
                    p.instant,
                    [("切换电脑时", false), ("立即同步", true)],
                    |p, value| p.instant = value,
                    cx,
                ),
                self.toggle("同步图片", |p| &mut p.pictures, cx),
            ],
        );
        let status = if !p.clipboard {
            "请先开启右上角的共享剪贴板。"
        } else if self.state.peer.is_none() {
            "连接后即可共享剪贴板。"
        } else {
            &self.state.clipboard
        };
        let copy = primary("copy", "写入本机剪贴板")
            .disabled(self.state.peer.is_none() || !p.clipboard)
            .on_click(cx.listener(|app, _, _, cx| {
                let text = app.draft.read(cx).value().to_string();
                app.action(Action::Copy(text), cx);
            }));
        let editor = card(dark)
            .pt(px(12.))
            .child(
                Textarea::new(&self.draft)
                    .aria_label("要复制的文本")
                    .h(px(80.)),
            )
            .child(
                line()
                    .child(hint(dark, status.to_owned()).flex_1().min_w_0())
                    .child(copy),
            );
        stack()
            .child(directions)
            .child(titled("选项", options))
            .child(titled("复制文本", editor))
    }

    pub(super) fn file_tabs(&self, dark: bool, tab: Entity<bool>, cx: &mut Context<Self>) -> Div {
        let selected = *tab.read(cx);
        let mut bar = glass(dark, false)
            .h_flex()
            .gap(px(6.))
            .rounded(px(12.))
            .p(px(4.));
        for (settings, label) in [(false, "发送与接收"), (true, "设置")] {
            let tab = tab.clone();
            let active = selected == settings;
            let item = if active { glass(dark, true) } else { div() };
            bar = bar.child(
                item.rounded(px(8.)).child(
                    button(label, label)
                        .ghost()
                        .aria_selected(active)
                        .on_click(move |_, _, cx| {
                            tab.update(cx, |value, cx| {
                                *value = settings;
                                cx.notify();
                            });
                        }),
                ),
            );
        }
        div().h_flex().flex_none().child(bar)
    }

    fn send_zone(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let disabled = state.peer.is_none() || !state.settings.send_files;
        let title = if state.peer.is_none() {
            "连接后即可发送文件"
        } else if !state.settings.send_files {
            "请开启发送文件"
        } else {
            "将文件或文件夹拖到这里发送"
        };
        let zone =
            div()
                .id("send-zone")
                .v_flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(px(96.))
                .gap(px(5.))
                .rounded(px(10.))
                .border_1()
                .border_dashed()
                .border_color(rgba(if dark { 0xffffff40 } else { 0x00000030 }))
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    if disabled {
                        style
                    } else {
                        style.bg(rgba(0x0a84ff22)).border_color(rgb(ACCENT))
                    }
                })
                .on_drop(cx.listener(|app, paths: &ExternalPaths, _, cx| {
                    app.send(paths.paths().to_vec(), cx)
                }))
                .child(div().font_weight(FontWeight::MEDIUM).child(title))
                .when(!disabled, |el| el.child(hint(dark, "可一次发送多个项目")));
        let mut send = row("发送文件").gap(px(8.));
        for (label, kind) in [
            ("选择文件…", Choose::Files),
            ("选择文件夹…", Choose::Folders),
        ] {
            send = send.child(
                button(label, label)
                    .disabled(disabled)
                    .on_click(cx.listener(move |app, _, _, cx| app.choose(kind, cx))),
            );
        }
        card(dark)
            .pb(px(12.))
            .child(send.child(self.switch("发送文件", |p| &mut p.send_files, cx)))
            .child(zone)
    }

    fn file_clipboard(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let p = &state.settings;
        let disabled = state.peer.is_none() || !p.clipboard;
        let mut paste = row("文件剪贴板").gap(px(8.)).child(
            button("copy-files", "复制给对方")
                .disabled(disabled || !p.send_files || !p.send_clip)
                .on_click(cx.listener(|app, _, _, cx| app.copy_files(cx))),
        );
        if let Some((token, count)) = &state.paste {
            let token = token.clone();
            paste = paste.child(
                primary("paste-files", format!("粘贴 {count} 个文件"))
                    .disabled(disabled || !p.receive_clip || !p.receive_files)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.action(Action::PasteFiles(token.clone()), cx)
                    })),
            );
        }
        let instructions = if !p.clipboard {
            "请先在「剪贴板」开启共享，并允许相应的文件和剪贴板方向。"
        } else {
            "先在系统中复制文件，再点「复制给对方」。对方点击粘贴后，文件才传到接收目录。"
        };
        card(dark)
            .child(paste)
            .child(hint(dark, instructions).pb(px(10.)))
    }

    fn transfers(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let mut transfer = row(if state.paused {
            "发送已暂停"
        } else if state.progress[1].is_some() && (state.sending || state.progress[0].is_some()) {
            "正在双向传输"
        } else if state.progress[1].is_some() {
            "正在接收"
        } else if state.sending || state.progress[0].is_some() {
            "正在发送"
        } else if state.files.is_empty() {
            "暂无传输"
        } else {
            "传输状态"
        });
        if state.sending {
            let pause = !state.paused;
            transfer = transfer.child(
                button(
                    "pause-files",
                    if pause {
                        "暂停发送"
                    } else {
                        "继续发送"
                    },
                )
                .on_click(
                    cx.listener(move |app, _, _, cx| app.action(Action::PauseFiles(pause), cx)),
                ),
            );
        }
        transfer = transfer.child(
            button("cancel-files", "取消全部传输")
                .disabled(state.peer.is_none())
                .on_click(cx.listener(|app, _, _, cx| app.action(Action::CancelFiles, cx))),
        );
        card(dark)
            .child(transfer)
            .children(
                state
                    .progress
                    .iter()
                    .enumerate()
                    .filter_map(|(i, progress)| {
                        let (label, fraction) = progress.as_ref()?;
                        let color = if i == 1 {
                            good(dark)
                        } else if state.paused {
                            muted(dark)
                        } else {
                            rgb(ACCENT)
                        };
                        Some(
                            div()
                                .v_flex()
                                .gap(px(5.))
                                .pb(px(12.))
                                .child(hint(dark, label.clone()))
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(4.))
                                        .rounded_full()
                                        .bg(rgba(0x80808032))
                                        .child(
                                            div()
                                                .h_full()
                                                .w(relative(*fraction))
                                                .rounded_full()
                                                .bg(color),
                                        ),
                                ),
                        )
                    }),
            )
            .when(!state.files.is_empty(), |card| {
                card.child(hint(dark, state.files.clone()).pb(px(10.)))
            })
            .when_some(state.last_received.clone(), |card, path| {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                card.child(divider(dark)).child(
                    row(format!("最近接收：{name}")).child(
                        button("reveal-received", "在文件夹中显示")
                            .on_click(cx.listener(move |_, _, _, cx| cx.reveal_path(&path))),
                    ),
                )
            })
    }

    fn file_settings(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let p = &state.settings;
        let instructions = if cfg!(windows) {
            "在文件资源管理器中，按 Ctrl+Alt+C 直接共享选中的文件，按 Ctrl+Alt+V 将对方的文件粘贴到当前文件夹。"
        } else {
            "在 Finder 中，按 Control+Option+C 直接共享选中的文件，按 Control+Option+V 将对方的文件粘贴到当前文件夹。"
        };
        let shortcuts = card(dark)
            .child(self.toggle("使用系统文件快捷键", |p| &mut p.file_shortcuts, cx))
            .child(hint(dark, instructions))
            .child(
                hint(
                    dark,
                    "仅在键鼠位于本机时生效，需开启共享剪贴板和相应的文件与剪贴板方向。",
                )
                .pb(px(10.)),
            )
            .when_some(self.shortcuts.error, |card, message| {
                card.child(note(message, true).mb(px(10.)))
            });
        let edge_hint = if !p.edge_drag {
            "跨屏拖放已关闭，仍可在「发送与接收」中选择文件。"
        } else if !p.mouse || !(p.drive || p.driven) {
            "请开启共享鼠标，并至少选择一个控制方向。"
        } else if !p.send_files {
            "拖到对方需开启发送文件。"
        } else if !state.helper_installed {
            "跨屏拖放需要安装原生助手。"
        } else if state.peer.is_none() {
            "连接后，按住文件拖过屏幕边缘即可发送。"
        } else if !state.can_drag_to_peer {
            "对方尚未允许拖入，请检查对方的鼠标控制、接收文件和跨屏拖放设置。"
        } else if !p.drive {
            "对方控制本机时，可以选中本机文件并拖回对方屏幕。"
        } else {
            "对方已允许拖入。按住文件拖过屏幕边缘，在目标文件夹松开。"
        };
        let edge = line()
            .child(details(dark, "在电脑间拖动文件", edge_hint))
            .child(self.switch("在电脑间拖动文件", |p| &mut p.edge_drag, cx));
        stack()
            .child(titled("快捷键", shortcuts))
            .child(titled("传输", card(dark).child(edge)))
    }

    pub(super) fn files(&self, dark: bool, settings: bool, cx: &mut Context<Self>) -> Div {
        if settings {
            return self.file_settings(dark, cx);
        }
        let state = &self.state;
        let p = &state.settings;
        let receive = if p.directory.is_absolute() {
            self.toggle("接收对方的文件", |p| &mut p.receive_files, cx)
        } else {
            row("请先选择接收文件夹，再开启文件接收")
        };
        let path = if p.directory.is_absolute() {
            p.directory.display().to_string()
        } else {
            "尚未选择".to_owned()
        };
        let folder = line().child(details(dark, "保存到", path)).child(
            button("directory", "更改…")
                .disabled(self.saving || state.port == 0)
                .on_click(cx.listener(|app, _, _, cx| app.choose(Choose::Destination, cx))),
        );
        stack()
            .child(self.send_zone(dark, cx))
            .child(titled("传输", self.transfers(dark, cx)))
            .when(!state.drag.is_empty(), |el| {
                el.child(note(state.drag.clone(), false))
            })
            .child(titled("接收", rows(dark, [receive, folder])))
            .child(self.file_clipboard(dark, cx))
            .child(self.history(dark, cx))
    }
}
