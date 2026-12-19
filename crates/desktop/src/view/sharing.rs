mod receipts;
mod targets;

use super::*;
use crate::delivery::Recipient;
use targets::{ShelfPlan, Target};
use twindesk_runtime::{Progress, transfer_size as size};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    Transfer,
    Outbox,
    Settings,
}

pub(super) fn progress_text(p: &Progress, received: bool, paused: bool) -> String {
    format!(
        "{} {} · {}",
        progress_direction(received, paused),
        p.title,
        progress_detail(p, received, paused)
    )
}

fn progress_direction(received: bool, paused: bool) -> &'static str {
    tr(if received {
        "正在接收"
    } else if paused {
        "发送已暂停"
    } else {
        "正在发送"
    })
}

fn progress_detail(p: &Progress, received: bool, paused: bool) -> String {
    let percent = p
        .bytes
        .saturating_mul(100)
        .checked_div(p.total)
        .unwrap_or(100);
    let mut label = format!("{percent}% · {} / {}", size(p.bytes), size(p.total));
    if paused && !received {
        return label;
    }
    if p.bytes == p.total {
        label.push_str(tr(if received {
            " · 正在校验和保存"
        } else {
            " · 等待确认"
        }));
    } else if p.waiting() {
        label.push_str(tr(" · 等待传输进度"));
    } else if p.speed > 0 {
        let secs = p.total.saturating_sub(p.bytes).div_ceil(p.speed);
        let eta = match secs {
            0..60 => format!("{secs}{}", tr(" 秒")),
            60..3600 => format!("{}{} {}{}", secs / 60, tr(" 分"), secs % 60, tr(" 秒")),
            _ => format!(
                "{}{} {}{}",
                secs / 3600,
                tr(" 小时"),
                secs % 3600 / 60,
                tr(" 分")
            ),
        };
        label.push_str(&format!(" · {}/s · {} {eta}", size(p.speed), tr("剩余约")));
    }
    label
}

// A pause only suspends our ordinary sends. Never advise the recipient to
// restart a completed transfer while the peer is still saving or verifying it.
fn transfer_advice(state: &twindesk_runtime::View) -> Option<&'static str> {
    state.peer.as_ref()?;
    if state.paused && state.sending {
        return Some("请核对接收端和下方传输状态，再点「继续发送」处理剩余项目。");
    }
    if state.stats.pressure != 0 && state.sending {
        return Some("为保障键鼠响应，已暂时降低发送速度。负载缓解后自动提速。");
    }
    if state
        .progress
        .iter()
        .flatten()
        .any(|(p, _)| p.bytes < p.total && p.waiting())
    {
        return Some("进度暂时没有变化，请检查两端连接和发送方是否暂停。无需重复添加文件。");
    }
    None
}

impl Desktop {
    // The local device always uses the accent, including in the reverse direction.
    pub(super) fn sharing_direction(&self, dark: bool, send: bool, controls: Div) -> Div {
        let state = &self.state;
        let endpoint = |local: bool| {
            let name = if local {
                state.name.as_str()
            } else {
                state
                    .peer
                    .as_deref()
                    .or_else(|| state.paired.as_ref().map(|p| p.name.as_str()))
                    .unwrap_or(tr("对方"))
            };
            let color = if local { rgb(ACCENT) } else { muted(dark) };
            let icon = div()
                .v_flex()
                .flex_none()
                .items_center()
                .gap(px(1.))
                .child(
                    div()
                        .w(px(20.))
                        .h(px(13.))
                        .border(px(1.6))
                        .border_color(color)
                        .rounded(px(2.)),
                )
                .child(
                    div()
                        .w(px(if local == cfg!(target_os = "macos") {
                            24.
                        } else {
                            7.
                        }))
                        .h(px(2.))
                        .rounded_full()
                        .bg(color),
                );
            div().h_flex().min_w_0().gap(px(6.)).child(icon).child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(name.to_owned()),
            )
        };
        let arrow = div()
            .h_flex()
            .flex_1()
            .min_w(px(22.))
            .text_color(muted(dark))
            .child(div().flex_1().h(px(1.)).bg(muted(dark).alpha(0.6)))
            .child(div().ml(px(-3.)).text_size(px(20.)).child("›"));
        card(dark)
            .min_w_0()
            .flex_1()
            .child(
                line()
                    .gap(px(8.))
                    .child(endpoint(send))
                    .child(arrow)
                    .child(endpoint(!send)),
            )
            .child(divider(dark))
            .child(controls)
    }

    pub(super) fn file_tabs(&self, dark: bool, tab: Entity<Tab>, cx: &mut Context<Self>) -> Div {
        let selected = *tab.read(cx);
        let mut bar = glass(dark, false)
            .h_flex()
            .gap(px(6.))
            .rounded(px(12.))
            .p(px(4.));
        for (section, label) in [
            (Tab::Transfer, "发送与接收"),
            (Tab::Outbox, "离线待发箱"),
            (Tab::Settings, "设置"),
        ] {
            let tab = tab.clone();
            let active = selected == section;
            let count = self.state.outbox.items.paths.len();
            let title = if section == Tab::Outbox && count > 0 {
                format!("{} ({count})", tr(label))
            } else {
                tr(label).to_owned()
            };
            let item = if active { glass(dark, true) } else { div() };
            bar = bar.child(
                item.rounded(px(8.)).child(
                    button(label, title)
                        .ghost()
                        .aria_selected(active)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if *tab.read(cx) == section {
                                return;
                            }
                            app.outbox_selection = Default::default();
                            app.delivery_selection.clear();
                            app.discard_outbox = None;
                            tab.update(cx, |value, cx| {
                                *value = section;
                                cx.notify();
                            });
                            cx.notify();
                        })),
                ),
            );
        }
        div().h_flex().flex_none().child(bar)
    }

    fn send_zone(&self, dark: bool, targets: &[Target], cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        if targets.is_empty() {
            return card(dark).pb(px(12.)).child(self.offline_zone(dark, cx));
        }
        let multiple = targets.len() > 1;
        let mut panel = card(dark).pb(px(12.));
        if multiple {
            panel = panel.child(self.recipient_buttons(targets, false, cx));
            let recipients = targets::selected(targets, &self.delivery_selection);
            if recipients.as_ref().is_none_or(|v| v.len() < 2) {
                panel = panel.child(
                    hint(
                        dark,
                        if recipients.is_none() {
                            "连接已改变，请核对接收设备后再发送"
                        } else {
                            "选中至少两个设备后，可一次选择文件或文件夹。下方各行仍单独发送。"
                        },
                    )
                    .pb(px(8.)),
                );
            } else if let Some(selected) = recipients {
                let disabled = targets
                    .iter()
                    .any(|t| t.disabled && selected.iter().any(|to| t.to.matches(to)));
                let mut actions = row(
                    if selected.iter().any(|to| matches!(to, Recipient::Phone(_))) {
                        "发给所选设备，含手机时最多 64 项"
                    } else {
                        "发给所选设备"
                    },
                )
                .gap(px(6.))
                .flex_wrap();
                for (label, folders) in [("选择文件…", false), ("选择文件夹…", true)] {
                    let targets = selected.clone();
                    actions = actions.child(
                        primary(("multi-choose", usize::from(folders)), label)
                            .disabled(disabled)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if targets::same_selection(&targets, &app.delivery_selection) {
                                    app.delivery_selection.clear();
                                    let group = Recipient::Group(targets.clone());
                                    app.choose(
                                        if folders {
                                            Choose::Folders(group)
                                        } else {
                                            Choose::Files(group)
                                        },
                                        cx,
                                    );
                                    cx.notify();
                                }
                            })),
                    );
                }
                panel = panel.child(actions);
            }
            panel = panel.child(divider(dark));
        }
        for (index, target) in targets.iter().enumerate() {
            if index > 0 {
                panel = panel.child(divider(dark));
            }
            let disabled = target.disabled;
            let role = target.role;
            let name = &target.name;
            let to = target.to.clone();
            let mut actions = line()
                .gap(px(8.))
                .child(dot(good(dark), 7.))
                .child(hint(dark, role))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .child(name.clone()),
                );
            for (label, kind) in [
                ("选择文件…", Choose::Files(to.clone())),
                ("选择文件夹…", Choose::Folders(to.clone())),
            ] {
                actions = actions.child(
                    button((label, target.key()), label)
                        .disabled(disabled)
                        .on_click(cx.listener(move |app, _, _, cx| app.choose(kind.clone(), cx))),
                );
            }
            let help = if !state.settings.send_files {
                "请开启发送文件"
            } else if disabled {
                "暂时无法发送，请检查输入归属与传输状态"
            } else if matches!(to, Recipient::Phone(_)) {
                "拖到这里发送给手机，最多 64 项"
            } else if multiple {
                "拖到这里发送给这台设备"
            } else {
                "将文件或文件夹拖到这里发送"
            };
            let zone = div()
                .id(("send-zone", target.key()))
                .flex()
                .items_center()
                .justify_center()
                .h(px(if multiple { 42. } else { 82. }))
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
                .on_drop(cx.listener(move |app, paths: &ExternalPaths, _, cx| {
                    if !disabled {
                        app.send_to(&to, paths.paths().to_vec(), cx);
                    }
                }))
                .child(hint(dark, help));
            panel = panel.child(actions).child(zone);
        }
        panel
    }

    fn offline_zone(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let disabled = self.state.mode != Mode::Home || self.state.alternate_input;
        let mut actions = row("离线暂存").gap(px(8.));
        for (label, kind) in [
            ("选择文件…", Choose::ShelfFiles),
            ("选择文件夹…", Choose::ShelfFolders),
        ] {
            actions = actions.child(
                button(label, label)
                    .disabled(disabled)
                    .on_click(cx.listener(move |app, _, _, cx| app.choose(kind.clone(), cx))),
            );
        }
        div().v_flex().child(actions).child(
            div()
                .id("offline-drop")
                .v_flex()
                .gap(px(5.))
                .py(px(16.))
                .items_center()
                .justify_center()
                .rounded(px(10.))
                .border_1()
                .border_dashed()
                .border_color(muted(dark).alpha(0.4))
                .drag_over::<ExternalPaths>(
                    move |s, _, _, _| if disabled { s } else { s.bg(rgba(0x0a84ff22)) },
                )
                .on_drop(cx.listener(move |app, paths: &ExternalPaths, _, cx| {
                    if !disabled {
                        app.add_shelf(paths.paths().to_vec(), cx);
                    }
                }))
                .child(tr("拖到这里暂存，连接后手动发送"))
                .when(
                    self.state.paired.is_some() && !cfg!(target_os = "linux"),
                    |el| {
                        el.child(hint(
                            dark,
                            "仅本机可用。要在退出后保留路径，请在离线待发箱中添加。",
                        ))
                    },
                ),
        )
    }

    fn file_clipboard(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let p = &state.settings;
        let epoch = state.session;
        let disabled = state.peer.is_none() || !p.clipboard;
        let mut paste = row("手动复制与粘贴").gap(px(8.)).flex_wrap().child(
            button("copy-files", "复制给对方")
                .disabled(disabled || !p.send_files || !p.send_clip)
                .on_click(cx.listener(move |app, _, _, cx| {
                    if app.state.session == epoch && app.state.peer.is_some() {
                        app.copy_files(cx);
                    } else {
                        app.message = "连接已改变，请重新操作".into();
                        cx.notify();
                    }
                })),
        );
        if let Some((token, count)) = &state.paste {
            let token = token.clone();
            paste = paste.child(
                primary(
                    "paste-files",
                    if p.language == 1 {
                        format!("Paste ({count})")
                    } else {
                        format!("粘贴 {count} 个文件")
                    },
                )
                .disabled(disabled || !p.receive_clip || !p.receive_files)
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.submit(Command::Act(epoch, Action::PasteFiles(token.clone())), cx)
                })),
            );
        }
        card(dark)
            .child(
                row("文件剪贴板").child(
                    button("open-clipboard", "剪贴板设置")
                        .on_click(cx.listener(|app, _, _, cx| app.navigate(Page::Clipboard, cx))),
                ),
            )
            .child(super::clipboard::file_copy_guide(state, dark).pb(px(10.)))
            .child(divider(dark))
            .child(paste)
    }

    fn transfers(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        // A click can be delivered after a reconnect and a state refresh.
        let epoch = state.session;
        let status = if state.paused {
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
        };
        let mut transfer = line().child(
            div()
                .v_flex()
                .min_w_0()
                .flex_1()
                .child(tr(status))
                .when_some(state.peer.as_ref(), |el, name| {
                    el.child(literal_hint(dark, format!("{} · {name}", tr("主设备"))).truncate())
                }),
        );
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
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.submit(Command::Act(epoch, Action::PauseFiles(pause)), cx)
                })),
            );
        }
        transfer = transfer.child(
            button("cancel-files", "取消全部传输")
                .disabled(state.peer.is_none())
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.submit(Command::Act(epoch, Action::CancelFiles), cx)
                })),
        );
        card(dark)
            .child(transfer)
            .when_some(transfer_advice(state), |card, advice| {
                card.child(
                    line().child(hint(dark, advice).min_w_0().flex_1()).child(
                        button("transfer-diagnostics", "连接诊断").ghost().on_click(
                            cx.listener(|app, _, _, cx| app.navigate(Page::Diagnostics, cx)),
                        ),
                    ),
                )
            })
            .children(
                state
                    .progress
                    .iter()
                    .enumerate()
                    .filter_map(|(i, progress)| {
                        let (item, fraction) = progress.as_ref()?;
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
                                .child(
                                    div()
                                        .h_flex()
                                        .gap(px(8.))
                                        .min_w_0()
                                        .child(dot(color, 6.))
                                        .child(hint(dark, progress_direction(i == 1, state.paused)))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .truncate()
                                                .child(item.title.clone()),
                                        ),
                                )
                                .child(literal_hint(
                                    dark,
                                    progress_detail(item, i == 1, state.paused),
                                ))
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
                card.child(hint(dark, i18n::status(&state.files)).pb(px(10.)))
            })
            .when_some(self.receipts(dark, window, cx), |card, items| {
                card.child(divider(dark)).child(items)
            })
    }

    fn file_settings(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let p = &state.settings;
        if cfg!(target_os = "linux") {
            let drag = if !p.edge_drag_supported() {
                card(dark).child(hint(
                    dark,
                    "跨屏拖放仅支持 X11。Wayland 下请使用文件发送或剪贴板。",
                ))
            } else {
                card(dark)
                    .child(self.toggle("在电脑间拖动文件", flag!(edge_drag), cx))
                    .child(hint(dark, "开启共享鼠标和发送文件后，可从 X11 文件管理器拖到对方，也可由对方拖回。").pb(px(10.)))
                    .child(hint(dark, "接收需允许对方控制、开启接收文件并设置目录。对方拖入后松开鼠标，文件保存在接收目录的新子目录中。暂不支持从远端拖回本机。").pb(px(10.)))
            };
            return stack()
                .child(titled(
                    "文件剪贴板",
                    card(dark)
                        .child(self.toggle("同步系统剪贴板中的文件", flag!(file_clipboard), cx))
                        .child(
                            hint(
                                dark,
                                "支持 GNOME 或 KDE 文件管理器的复制操作。剪切的文件不会自动发送。",
                            )
                            .pb(px(10.)),
                        ),
                ))
                .child(titled("传输", drag));
        }
        let instructions = crate::shortcuts::file_hint(p);
        let shortcuts = card(dark)
            .child(self.toggle("同步系统剪贴板中的文件", flag!(file_clipboard), cx))
            .child(super::clipboard::file_copy_guide(state, dark).pb(px(10.)))
            .child(divider(dark))
            .child(self.toggle("使用自定义文件快捷键", flag!(file_shortcuts), cx))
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
            .child(self.switch("在电脑间拖动文件", flag!(edge_drag), cx));
        stack()
            .child(titled("快捷键", shortcuts))
            .child(titled("传输", card(dark).child(edge)))
    }

    fn shelf(
        &self,
        dark: bool,
        targets: &[Target],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let local = self.state.mode == Mode::Home && !self.state.alternate_input;
        let plan = Arc::new(ShelfPlan::new(targets, &self.delivery_selection));
        let disabled = !plan.ready() || self.shelf.is_empty();
        let bulk = plan.clone();
        let paths = self.shelf.clone();
        let mut body = card(dark)
            .child(
                div()
                    .id("shelf-drop")
                    .py(px(10.))
                    .w_full()
                    .rounded(px(6.))
                    .drag_over::<ExternalPaths>(|s, _, _, _| s.bg(rgba(0x0a84ff22)))
                    .on_drop(cx.listener(|app, paths: &ExternalPaths, _, cx| {
                        app.add_shelf(paths.paths().to_vec(), cx)
                    }))
                    .child(hint(
                        dark,
                        "拖到这里暂存，发送时读取原文件。退出后清空列表。",
                    )),
            )
            .child(
                line()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(
                        button("shelf-files", "添加文件").disabled(!local).on_click(
                            cx.listener(|app, _, _, cx| app.choose(Choose::ShelfFiles, cx)),
                        ),
                    )
                    .child(
                        button("shelf-dirs", "添加文件夹")
                            .disabled(!local)
                            .on_click(
                                cx.listener(|app, _, _, cx| app.choose(Choose::ShelfFolders, cx)),
                            ),
                    )
                    .child(div().flex_1())
                    .child(
                        button("clear-shelf", "清空")
                            .disabled(!local || self.shelf.is_empty())
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.shelf.clear();
                                cx.notify();
                            })),
                    )
                    .child(
                        button(
                            "send-shelf",
                            format!("{} ({})", tr("全部发送"), paths.len()),
                        )
                        .disabled(disabled)
                        .on_click(
                            cx.listener(move |app, _, _, cx| bulk.submit(app, &paths, true, cx)),
                        ),
                    ),
            );
        if !self.shelf.is_empty() {
            if plan.picker {
                body = body.child(self.recipient_buttons(targets, true, cx));
            }
            if !plan.hint.is_empty() {
                body = body.child(literal_hint(dark, plan.hint.clone()).pb(px(10.)));
            }
        }
        let (paths_switch, show_paths) = self.shelf_path_switch(window, cx);
        body = body.children(paths_switch);
        for (index, path) in self.shelf.iter().enumerate() {
            let plan = plan.clone();
            let source = path.clone();
            let remove = source.clone();
            body = body.child(divider(dark)).child(
                line()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div().truncate().child(
                                    path.file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy()
                                        .into_owned(),
                                ),
                            )
                            .when(show_paths, |el| {
                                el.child(literal_hint(dark, path.display().to_string()).truncate())
                            }),
                    )
                    .child(
                        button(("send-staged", index), "发送")
                            .disabled(disabled)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                plan.submit(app, std::slice::from_ref(&source), false, cx)
                            })),
                    )
                    .child(
                        button(("remove-staged", index), "移除")
                            .disabled(!local)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.shelf.retain(|p| p != &remove);
                                cx.notify();
                            })),
                    ),
            );
        }
        body
    }

    pub(super) fn files(
        &self,
        dark: bool,
        tab: Tab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        match tab {
            Tab::Settings => return self.file_settings(dark, cx),
            Tab::Outbox if self.state.paired.is_none() => {
                return note("请先配对主设备，再使用离线待发箱。", false);
            }
            Tab::Outbox => {
                return stack()
                    .child(self.file_outbox(dark, cx))
                    .child(titled("传输", self.transfers(dark, window, cx)));
            }
            Tab::Transfer => (),
        }
        let state = &self.state;
        let p = &state.settings;
        let receive = if p.directory.is_absolute() {
            self.toggle("接收对方的文件", flag!(receive_files), cx)
        } else {
            row("请先选择接收文件夹，再开启文件接收")
        };
        let path = if p.directory.is_absolute() {
            p.directory.display().to_string()
        } else {
            "尚未选择".to_owned()
        };
        let folder = line()
            .child(
                div()
                    .v_flex()
                    .min_w_0()
                    .flex_1()
                    .child(tr("保存到"))
                    .child(literal_hint(dark, path).truncate()),
            )
            .child(
                button("directory", "更改…")
                    .disabled(self.saving || state.port == 0)
                    .on_click(cx.listener(|app, _, _, cx| app.choose(Choose::Destination, cx))),
            );
        let outgoing = div()
            .v_flex()
            .child(self.toggle("发送文件", flag!(send_files), cx))
            .child(divider(dark))
            .child(
                row("共享文件夹").child(
                    button("open-folders", "设置")
                        .on_click(cx.listener(|app, _, _, cx| app.navigate(Page::Folders, cx))),
                ),
            );
        let incoming = div()
            .v_flex()
            .child(receive)
            .child(divider(dark))
            .child(folder);
        let directions = div()
            .h_flex()
            .w_full()
            .gap(px(14.))
            .child(self.sharing_direction(dark, true, outgoing))
            .child(self.sharing_direction(dark, false, incoming));
        let targets = self.transfer_targets();
        stack()
            .child(self.send_zone(dark, &targets, cx))
            .when(
                state.sending || state.progress.iter().any(Option::is_some),
                |el| el.child(titled("传输", self.transfers(dark, window, cx))),
            )
            .child(titled("文件暂存架", self.shelf(dark, &targets, window, cx)))
            .when(state.phone.peer.is_some(), |el| {
                el.child(titled(
                    "手机文件",
                    card(dark).child(self.phone_transfer(dark, cx)),
                ))
            })
            .when(
                state.settings.multi_device || self.file_peer.is_some(),
                |el| el.child(titled("额外设备", self.companion(dark, cx))),
            )
            .child(self.file_clipboard(dark, cx))
            .child(directions)
            .when(!state.drag.is_empty(), |el| {
                el.child(note(state.drag.clone(), false))
            })
            .when(
                !state.sending && state.progress.iter().all(Option::is_none),
                |el| el.child(titled("传输", self.transfers(dark, window, cx))),
            )
            .child(self.history(dark, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::transfer_advice;
    use twindesk_runtime::View;

    #[test]
    fn guidance_follows_the_primary_connection_only() {
        let mut state = View {
            sending: true,
            ..Default::default()
        };
        state.stats.pressure = 2;
        assert!(transfer_advice(&state).is_none());
        state.peer = Some("peer".into());
        assert!(transfer_advice(&state).unwrap().contains("键鼠"));
        state.paused = true;
        assert!(transfer_advice(&state).unwrap().contains("继续发送"));
        state.sending = false;
        assert!(transfer_advice(&state).is_none());
    }
}
