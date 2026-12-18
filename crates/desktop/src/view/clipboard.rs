use super::*;
use gpui_kit::component::input::{Input, InputState, Textarea};
use std::{
    sync::Weak,
    time::{SystemTime, UNIX_EPOCH},
};
use twindesk_runtime::recent::{Action as Recent, Entry, Settings};

// Cursor blinks and transfer progress also repaint this view. Only scan the
// full text again when the query or the worker's immutable snapshot changes.
struct Matches {
    source: Weak<[Entry]>,
    query: String,
    indices: Vec<usize>,
}

impl Matches {
    fn new(entries: &Arc<[Entry]>, query: String) -> Self {
        let indices = entries
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| entry.matches(&query).then_some(i))
            .collect();
        Self {
            source: Arc::downgrade(entries),
            query,
            indices,
        }
    }
}

fn caption(entry: &Entry) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let minutes = now.as_secs().saturating_sub(entry.at_ms / 1000) / 60;
    let age = i18n::age(minutes * 60);
    let direction = tr(if entry.received { "接收" } else { "发送" });
    let size = match entry.bytes {
        n @ 0..1024 => format!("{n} B"),
        n @ 1024..1_048_576 => format!("{} KB", n.div_ceil(1024)),
        n => format!("{:.1} MB", n as f64 / 1_048_576.),
    };
    format!("{direction} · {age} · {size}")
}

fn recent_row(
    entry: &Entry,
    quick: bool,
    dark: bool,
    window: &mut Window,
    cx: &mut Context<Desktop>,
) -> Div {
    let id = entry.id;
    let pinned = entry.pinned;
    let copy = div()
        .id(("recent-entry", id as usize))
        .h_flex()
        .flex_1()
        .min_w_0()
        .gap(px(10.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|s| s.bg(rgba(0x80808019)))
        .on_click(
            cx.listener(move |app, _, _, cx| app.action(Action::Recent(Recent::Copy(id)), cx)),
        )
        .when_some(entry.thumbnail.as_ref(), |el, png| {
            let image = window.use_keyed_state(("recent-thumbnail", id as usize), cx, |_, _| {
                Arc::new(Image::from_bytes(ImageFormat::Png, png.to_vec()))
            });
            el.child(
                img(image.read(cx).clone())
                    .size(px(42.))
                    .flex_none()
                    .object_fit(ObjectFit::Contain),
            )
        })
        .child(
            div()
                .v_flex()
                .min_w_0()
                .flex_1()
                .child(div().truncate().child(if entry.thumbnail.is_some() {
                    entry.preview.replacen("图片 · ", tr("图片 · "), 1)
                } else {
                    entry.preview.to_string()
                }))
                .child(hint(dark, caption(entry)).truncate()),
        );
    line()
        .gap(px(6.))
        .child(copy)
        .when(quick && cfg!(windows), |r| {
            #[cfg(windows)]
            let r = r.child(
                button(("recent-return", id as usize), "粘贴回原窗口").on_click(
                    cx.listener(move |app, _, window, cx| app.paste_history(id, window, cx)),
                ),
            );
            r
        })
        .child(
            button(("recent-copy", id as usize), "复制")
                .tooltip(tr("仅复制到本机"))
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.action(Action::Recent(Recent::Copy(id)), cx)
                })),
        )
        .child(
            button(
                ("recent-pin", id as usize),
                if pinned { "取消收藏" } else { "收藏" },
            )
            .when(pinned, |b| b.text_color(rgb(ACCENT)))
            .on_click(cx.listener(move |app, _, _, cx| {
                app.action(Action::Recent(Recent::Pin(id, !pinned)), cx)
            })),
        )
        .child(
            button(("recent-remove", id as usize), "删除")
                .ghost()
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.action(Action::Recent(Recent::Remove(id)), cx)
                })),
        )
}

impl Desktop {
    fn recent_items(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let recent = &self.state.recent;
        let p = &self.state.settings.recent;
        let session = self.state.session as usize;
        let search = window.use_keyed_state(("recent-search", session), cx, |window, cx| {
            InputState::new(window, cx).placeholder(tr("搜索最近记录"))
        });
        let pinned = window.use_keyed_state(("recent-pins", session), cx, |_, _| false);
        let only_pins = *pinned.read(cx);
        let query = search.read(cx).value().trim().to_lowercase();
        let matches = window.use_keyed_state(("recent-hits", session), cx, |_, _| {
            Matches::new(&recent.entries, query.clone())
        });
        let indices = matches.update(cx, |hits, _| {
            if hits.query != query || !hits.source.ptr_eq(&Arc::downgrade(&recent.entries)) {
                *hits = Matches::new(&recent.entries, query);
            }
            hits.indices.clone()
        });
        let filter = segment("only-pins", "仅收藏", only_pins, dark).on_click(move |_, _, cx| {
            pinned.update(cx, |value, cx| {
                *value = !*value;
                cx.notify();
            })
        });
        let clear = button("recent-clear", "清空")
            .disabled(recent.entries.iter().all(|r| r.pinned))
            .tooltip(tr("清空所有未收藏的记录"))
            .on_click(cx.listener(|app, _, _, cx| app.action(Action::Recent(Recent::Clear), cx)));
        let mut group = card(dark)
            .child(
                line()
                    .child(
                        div().min_w_0().flex_1().child(
                            Input::new(&search)
                                .small()
                                .cleanable(true)
                                .aria_label(tr("搜索最近记录")),
                        ),
                    )
                    .child(filter)
                    .child(clear),
            )
            .when_some(recent.warning, |el, warning| {
                el.child(note(warning, true).mb(px(8.)))
            })
            .when_some(recent.notice, |el, notice| {
                el.child(hint(dark, notice).pb(px(8.)))
            });
        let empty = if self.state.peer.is_none() {
            "连接后可查看最近记录。"
        } else if !recent.entries.is_empty() {
            "没有匹配的记录。"
        } else if p.size == 0 {
            "最近记录已关闭。"
        } else if p.paused {
            "已暂停记录，剪贴板仍可同步。"
        } else {
            "同步过的文本和图片会显示在这里。"
        };
        let mut list = div().v_flex().w_full().max_h(px(302.));
        let mut count = 0;
        for entry in indices
            .into_iter()
            .map(|i| &recent.entries[i])
            .filter(|entry| !only_pins || entry.pinned)
        {
            count += 1;
            list = list.child(divider(dark)).child(recent_row(
                entry,
                self.quick_history && self.state.mode == Mode::Home,
                dark,
                window,
                cx,
            ));
        }
        if count == 0 {
            group = group.child(hint(dark, empty).py(px(14.)).text_center());
        } else {
            group = group
                .child(list.overflow_y_scrollbar().id(("recent-list", session)))
                .child(hint(dark, "点按记录仅复制到本机。清空时保留收藏。").py(px(8.)));
        }
        group
    }

    fn clip_privacy(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = &self.state.settings.recent;
        let apps = window.use_keyed_state("clip-skip-apps", cx, |window, cx| {
            InputState::new(window, cx)
                .default_value(p.skip_apps.join(", "))
                .placeholder(if cfg!(windows) {
                    "keepass.exe, bitwarden.exe"
                } else {
                    "1Password, com.apple.Notes"
                })
        });
        let parsed = Settings::parse_apps(&apps.read(cx).value());
        let apply = button("apply-skip-apps", "应用")
            .disabled(
                self.saving
                    || self.state.port == 0
                    || !matches!(&parsed, Ok(v) if v != &p.skip_apps),
            )
            .on_click(cx.listener({
                let apps = apps.clone();
                move |app, _, _, cx| {
                    if let Ok(names) = Settings::parse_apps(&apps.read(cx).value()) {
                        app.save(|p| p.recent.skip_apps = names, cx);
                    }
                }
            }));
        let description = if cfg!(target_os = "linux") {
            "按 X11 窗口类名排除。原生 Wayland 无法识别来源，有排除项时只接收不发送。"
        } else if cfg!(windows) {
            "按剪贴板所有者的程序名排除，多个名称用逗号分隔。"
        } else {
            "按复制时的前台应用名称或包标识符排除，多个名称用逗号分隔。"
        };
        let exclusions = div()
            .v_flex()
            .py(px(10.))
            .gap(px(4.))
            .child(tr("排除这些应用"))
            .child(hint(dark, description))
            .child(
                line()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&apps).small().aria_label(tr("排除这些应用"))),
                    )
                    .child(apply),
            )
            .when_some(parsed.err(), |el, error| el.child(note(error, true)))
            .child(hint(
                dark,
                "排除的内容不发送、不记录。系统标记为私密的内容始终跳过。",
            ));
        let storage = line()
            .child(details(
                dark,
                "加密保存最近记录",
                if p.save {
                    "使用本机账户保护，关闭后删除已保存的记录。"
                } else {
                    "仅保留在内存中，断开连接后清除。"
                },
            ))
            .child(self.switch("加密保存最近记录", |p| &mut p.recent.save, cx));
        rows(
            dark,
            [
                self.choices(
                    dark,
                    "最大发送文本",
                    p.max_kb,
                    [("16 KB", 16), ("64 KB", 64), ("256 KB", 256)],
                    |p, n| p.recent.max_kb = n,
                    cx,
                ),
                self.choices(
                    dark,
                    "最近记录",
                    p.size,
                    [
                        ("关闭", 0),
                        ("10 条", 10),
                        ("20 条", 20),
                        ("50 条", 50),
                        ("100 条", 100),
                    ],
                    |p, n| p.recent.size = n,
                    cx,
                ),
                line()
                    .child(details(dark, "暂停记录", "继续同步，暂停期间不添加记录。"))
                    .child(self.switch("暂停记录", |p| &mut p.recent.paused, cx)),
                self.toggle("重复复制时移至顶部", |p| &mut p.recent.to_top, cx),
                if cfg!(target_os = "linux") {
                    line().child(hint(dark, "仅保留在内存中，断开连接后清除。"))
                } else {
                    storage
                },
                exclusions,
            ],
        )
    }

    pub(super) fn clipboard(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = &self.state.settings;
        if self.quick_history {
            return stack()
                .child(line().child(div().flex_1().child(tr("最近"))).child(
                    button("close-history", "返回剪贴板设置").on_click(cx.listener(
                        |app, _, _, cx| {
                            app.quick_history = false;
                            cx.notify();
                        },
                    )),
                ))
                .child(self.recent_items(dark, window, cx));
        }
        let directions = div()
            .h_flex()
            .w_full()
            .gap(px(14.))
            .child(self.sharing_direction(
                dark,
                true,
                self.toggle("共享本机剪贴板", |p| &mut p.send_clip, cx),
            ))
            .child(self.sharing_direction(
                dark,
                false,
                self.toggle("接收对方的剪贴板", |p| &mut p.receive_clip, cx),
            ));
        let options = rows(
            dark,
            [
                if cfg!(target_os = "linux") {
                    line().child(hint(
                        dark,
                        "优先使用原生 Wayland 剪贴板，不支持时尝试 X11。",
                    ))
                } else {
                    self.toggle("Ctrl+Alt+H 打开最近记录", |p| &mut p.history_shortcut, cx)
                },
                self.choices(
                    dark,
                    "同步时机",
                    p.instant,
                    [("切换电脑时", false), ("立即同步", true)],
                    |p, value| p.instant = value,
                    cx,
                ),
                line()
                    .child(details(dark, "同步图片", "包括截图，单张最多 10 MB。"))
                    .child(self.switch("同步图片", |p| &mut p.pictures, cx)),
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
                    .aria_label(tr("要复制的文本"))
                    .h(px(80.)),
            )
            .child(line().justify_end().child(copy));
        stack()
            .when(!status.is_empty(), |el| {
                el.child(note(i18n::label(status.to_owned()), !p.clipboard))
            })
            .child(directions)
            .child(titled("选项", options))
            .when_some(
                self.shortcuts.error.filter(|_| p.history_shortcut),
                |el, msg| el.child(note(msg, true)),
            )
            .child(titled("最近", self.recent_items(dark, window, cx)))
            .child(titled("隐私与记录", self.clip_privacy(dark, window, cx)))
            .child(titled("复制文本", editor))
    }
}
