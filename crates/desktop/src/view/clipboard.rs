use super::*;
use gpui_kit::component::input::{Input, InputState, Textarea};
use std::{
    sync::Weak,
    time::{SystemTime, UNIX_EPOCH},
};
use twindesk_runtime::recent::{
    Action as Recent, Entry, ImageProgress, MAX_SELECTION, MAX_TEXT_BYTES, SEPARATOR, Settings,
};

mod search;
pub(super) use search::Matches;

const PEER_NOT_RECEIVING: &str = "对方未接收文件，请在对方开启文件同步和接收权限。";
const PEER_NOT_SENDING: &str = "对方未自动发送文件，请检查对方的文件同步、发送权限和演示模式。";

// Keep the sidebar, transfer page and clipboard options in sync. An old
// peer that omits its sending policy must not trigger a rejection warning.
fn blocked_file_directions(state: &twindesk_runtime::View) -> (bool, bool) {
    let p = &state.settings;
    if !p.clipboard || !p.file_clipboard || state.peer.is_none() {
        return (false, false);
    }
    let peer = &state.recent;
    let send = p.send_clip
        && p.clip_targets.unwrap_or_default().includes(false)
        && p.send_files
        && state.presentation_until.is_none()
        && peer.peer_accepts.is_some()
        && (!peer.peer_files || peer.peer_accepts == Some(false));
    let receive = p.receive_clip && p.receive_files && peer.peer_sends_files == Some(false);
    (send, receive)
}

pub(super) fn file_copy_warning(state: &twindesk_runtime::View) -> Option<&'static str> {
    match blocked_file_directions(state) {
        (true, true) => Some(
            "对方未开启文件剪贴板收发。请在对方的「剪贴板」开启「同步系统剪贴板中的文件」，检查收发方向后重新复制。",
        ),
        (true, false) => Some(PEER_NOT_RECEIVING),
        (false, true) => Some(PEER_NOT_SENDING),
        _ => None,
    }
}

// Show the missing direction instead of implying the master switch covers
// system file copies. Old clients do not advertise whether they send files.
fn file_copy_hints(state: &twindesk_runtime::View) -> [&'static str; 2] {
    let p = &state.settings;
    if !p.clipboard || !p.file_clipboard {
        return ["两端都需开启共享剪贴板和文件同步，改完后请重新复制。", ""];
    }
    if state.peer.is_none() {
        return ["连接主电脑后再复制文件。", ""];
    }
    let (blocked_send, blocked_receive) = blocked_file_directions(state);
    let send = if !p.send_clip || !p.send_files {
        "本机发送需开启「共享本机剪贴板」和「发送文件」。"
    } else if !p.clip_targets.unwrap_or_default().includes(false) {
        "文件剪贴板仅支持主设备，请检查「剪贴板发送目标」。"
    } else if state.presentation_until.is_some() {
        "演示期间暂停自动发送文件。"
    } else if blocked_send {
        PEER_NOT_RECEIVING
    } else if state.recent.peer_accepts.is_none() {
        "等待对方确认剪贴板接收设置。"
    } else if !p.instant {
        "复制后切换到对方电脑才会发送文件。"
    } else if cfg!(target_os = "macos") {
        "在 Finder 按 ⌘C 复制本地文件后自动发送。"
    } else if cfg!(windows) {
        "在资源管理器按 Ctrl+C 复制本地文件后自动发送。"
    } else {
        "复制后自动发送文件，请等传输完成再粘贴。"
    };
    let receive = if !p.directory.is_absolute() {
        "请先选择接收文件夹，再开启文件接收"
    } else if !p.receive_clip || !p.receive_files {
        "本机接收需开启「接收对方的剪贴板」和「接收对方的文件」。"
    } else if blocked_receive {
        PEER_NOT_SENDING
    } else if state.recent.peer_sends_files.is_none() {
        "尚不清楚对方是否自动发送文件，请在对方检查文件同步设置。"
    } else if cfg!(target_os = "macos") {
        "等本次文件写入本机剪贴板，再到 Finder 的目标文件夹按 ⌘V。"
    } else if cfg!(windows) {
        "等本次文件写入本机剪贴板，再到资源管理器的目标文件夹按 Ctrl+V。"
    } else {
        "等本次文件写入本机剪贴板，再到目标文件夹粘贴。"
    };
    [send, receive]
}

// A write receipt is historical. The user may have copied something else,
// or the next batch may already be in flight. Ordinary transfer progress
// and manual paste tokens say nothing about the OS clipboard.
const PUBLISHED: &str = "已接收对方的剪贴板文件，可直接粘贴";

fn file_copy_event(state: &twindesk_runtime::View) -> Option<String> {
    let event = state.file_clipboard.as_str();
    if state.peer.is_none() || event.is_empty() {
        return None;
    }
    let message = if event == PUBLISHED {
        "上次已写入本机剪贴板。当前内容可能已变，请核对后再粘贴。"
    } else {
        event
    };
    Some(format!(
        "{} · {}",
        tr("文件剪贴板最近动态"),
        i18n::status(message)
    ))
}

pub(super) fn file_copy_guide(state: &twindesk_runtime::View, dark: bool) -> Div {
    let [send, receive] = file_copy_hints(state);
    div()
        .v_flex()
        .gap(px(3.))
        .child(hint(dark, send))
        .when(!receive.is_empty(), |el| el.child(hint(dark, receive)))
        .when_some(file_copy_event(state), |el, event| {
            el.child(div().text_size(px(12.)).child(event))
        })
}

#[derive(Clone, Copy, Default)]
struct Filters {
    pictures: Option<bool>,
    received: Option<bool>,
    pinned: bool,
}

impl Filters {
    fn accepts(self, entry: &Entry) -> bool {
        (!self.pinned || entry.pinned)
            && self.pictures.is_none_or(|v| v == entry.thumbnail.is_some())
            && self.received.is_none_or(|v| v == entry.received)
    }
}

type Selection = Entity<Option<Vec<u64>>>;

fn filter_group(
    id: &'static str,
    labels: [&'static str; 3],
    field: fn(&mut Filters) -> &mut Option<bool>,
    filters: &Entity<Filters>,
    dark: bool,
    cx: &App,
) -> Div {
    let mut current = *filters.read(cx);
    let active = *field(&mut current);
    let mut group = segments(dark);
    for (i, value) in [None, Some(false), Some(true)].into_iter().enumerate() {
        let filters = filters.clone();
        group = group.child(segment((id, i), labels[i], active == value, dark).on_click(
            move |_, _, cx| {
                filters.update(cx, |f, cx| {
                    *field(f) = value;
                    cx.notify();
                });
            },
        ));
    }
    group
}

fn caption(entry: &Entry, now: Duration) -> String {
    let minutes = now.as_secs().saturating_sub(entry.at_ms / 1000) / 60;
    let age = i18n::age(minutes * 60);
    let direction = tr(if entry.temporary {
        "临时接收"
    } else if entry.received {
        "接收"
    } else {
        "发送"
    });
    let size = match entry.bytes {
        n @ 0..1024 => format!("{n} B"),
        n @ 1024..1_048_576 => format!("{} KB", n.div_ceil(1024)),
        n => format!("{:.1} MB", n as f64 / 1_048_576.),
    };
    format!("{direction} · {age} · {size}")
}

// Reuse the small, sanitized thumbnail. Hovering must never fetch the full
// clipboard image, trigger a copy, or keep an evicted item alive.
struct PicturePreview {
    image: Weak<Image>,
    dark: bool,
}

impl Render for PicturePreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().when_some(self.image.upgrade(), |el, image| {
            el.p(px(6.))
                .rounded(px(10.))
                .shadow_md()
                .bg(rgb(if self.dark { 0x27272a } else { 0xffffff }))
                .child(img(image).size(px(96.)).object_fit(ObjectFit::Contain))
        })
    }
}

fn history_owner(state: &twindesk_runtime::View, epoch: u64) -> bool {
    state.session == epoch && state.mode == Mode::Home && !state.alternate_input
}

fn can_share_recent(state: &twindesk_runtime::View, epoch: u64) -> bool {
    history_owner(state, epoch)
        && state.peer.is_some()
        && state.settings.clipboard
        && state.settings.send_clip
        && state.recent.peer_accepts == Some(true)
        && state.recent.peer_history_only
}

// Never address a send by row position. IDs are unique across reloads, and
// both the runtime and clipboard worker recheck their own session and policy.
fn single_send_enabled(state: &twindesk_runtime::View, epoch: u64) -> bool {
    can_share_recent(state, epoch)
        && !state.settings.recent.paused
        && state.settings.recent.size > 0
}

struct RowActions {
    quick: bool,
    selecting: Option<Selection>,
    send: Option<(u64, usize)>,
    saving: bool,
    now: Duration,
}

fn recent_row(
    entry: &Entry,
    offset: usize,
    actions: &RowActions,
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
        .when_some(entry.thumbnail.as_ref(), |el, png| {
            let image = window.use_keyed_state(("recent-thumbnail", id as usize), cx, |_, _| {
                Arc::new(Image::from_bytes(ImageFormat::Png, png.to_vec()))
            });
            let preview = Arc::downgrade(image.read(cx));
            el.child(
                div()
                    .id(("recent-picture", id as usize))
                    .flex_none()
                    .tooltip(move |_, cx| {
                        cx.new(|_| PicturePreview {
                            image: preview.clone(),
                            dark,
                        })
                        .into()
                    })
                    .child(
                        img(image.read(cx).clone())
                            .size(px(42.))
                            .object_fit(ObjectFit::Contain),
                    ),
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
                    entry.excerpt(offset)
                }))
                .child(hint(dark, caption(entry, actions.now)).truncate()),
        );
    if let Some(selection) = actions.selecting.clone() {
        let ids = selection.read(cx).as_deref().unwrap_or_default();
        let position = ids.iter().position(|&v| v == id);
        let full = ids.len() == MAX_SELECTION && position.is_none();
        let rank = position.map_or_else(|| "+".to_owned(), |i| (i + 1).to_string());
        return line().child(
            copy.when(full, |row| row.opacity(0.45).cursor_default())
                .child(
                    div()
                        .w(px(28.))
                        .text_center()
                        .rounded(px(6.))
                        .when(position.is_some(), |n| {
                            n.bg(rgb(ACCENT)).text_color(rgb(0xffffff))
                        })
                        .child(rank),
                )
                .on_click(move |_, _, cx| {
                    selection.update(cx, |selected, cx| {
                        if let Some(ids) = selected {
                            if let Some(index) = ids.iter().position(|&v| v == id) {
                                ids.remove(index);
                            } else if ids.len() < MAX_SELECTION {
                                ids.push(id);
                            }
                            cx.notify();
                        }
                    });
                }),
        );
    }
    let direct = actions
        .send
        .filter(|_| !entry.temporary && entry.thumbnail.is_none());
    line()
        .gap(px(6.))
        .child(copy.on_click(
            cx.listener(move |app, _, _, cx| app.action(Action::Recent(Recent::Copy(id)), cx)),
        ))
        .when(actions.quick && cfg!(windows), |r| {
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
        .when_some(direct, |line, (epoch, limit)| {
            let too_long = entry.bytes > limit;
            line.child(
                button(("recent-send-one", id as usize), "发到最近")
                    .ghost()
                    .disabled(too_long || actions.saving)
                    .tooltip(tr(if too_long {
                        "所选文字超过发送上限，请减少选择"
                    } else {
                        "发送至对方最近记录"
                    }))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        let live = app.runtime.snapshot();
                        if !too_long
                            && !app.saving
                            && !app.quick_history
                            && app.state.session == epoch
                            && single_send_enabled(&live, epoch)
                            && live.recent.entries.iter().any(|e| {
                                e.id == id
                                    && e.thumbnail.is_none()
                                    && !e.temporary
                                    && e.bytes <= live.settings.recent.max_kb.min(256) * 1024
                            })
                        {
                            app.action(Action::Recent(Recent::SendSelection(vec![id])), cx);
                        } else {
                            app.message = "连接、权限或记录已改变，请重新选择".into();
                            cx.notify();
                        }
                    })),
            )
        })
        .child(
            button(
                ("recent-pin", id as usize),
                if pinned { "取消收藏" } else { "收藏" },
            )
            .when(entry.temporary, |b| {
                b.disabled(true).tooltip(tr("临时接收的文字不能收藏"))
            })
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
        let filters =
            window.use_keyed_state(("recent-filters", session), cx, |_, _| Filters::default());
        let selection: Selection =
            window.use_keyed_state(("recent-selection", session), cx, |_, _| None);
        let active = *filters.read(cx);
        let query = search.read(cx).value().trim().to_lowercase();
        let matches =
            window.use_keyed_state(("recent-hits", session), cx, |_, _| Matches::default());
        let (indices, searching) =
            matches.update(cx, |hits, cx| hits.lookup(&recent.entries, query, cx));
        let choosing = selection.read(cx).is_some();
        let can_send = self.state.peer.is_some()
            && self.state.settings.clipboard
            && self.state.settings.send_clip
            && recent.peer_history_only;
        let visible = indices
            .iter()
            .map(|&(i, offset)| (&recent.entries[i], offset))
            .filter(|(entry, _)| active.accepts(entry) && (!choosing || entry.thumbnail.is_none()));
        let mut group = card(dark);
        if let Some(ids) = selection.read(cx) {
            // Keep the current search and filters fixed until the selection
            // is closed. Never merge an entry the user can no longer see.
            let selected = visible.clone().filter(|(e, _)| ids.contains(&e.id));
            let temporary = selected.clone().any(|(e, _)| e.temporary);
            let bytes = selected.clone().map(|(e, _)| e.bytes).sum::<usize>()
                + ids.len().saturating_sub(1) * SEPARATOR.len();
            let error = if searching {
                None
            } else if selected.count() != ids.len() {
                Some("所选记录已变化，请取消后重新选择")
            } else if bytes > MAX_TEXT_BYTES {
                Some("合并后超过 256 KiB，请减少所选文本")
            } else {
                None
            };
            let ids = ids.clone();
            let send_ids = ids.clone();
            let cancel = selection.clone();
            group = group
                .child(
                    line()
                        .flex_wrap()
                        .child(div().flex_1().child(format!(
                            "{} {}/{}",
                            tr("已选"),
                            ids.len(),
                            MAX_SELECTION
                        )))
                        .child(
                            button("recent-merge-cancel", "取消").on_click(move |_, _, cx| {
                                cancel.update(cx, |v, cx| {
                                    *v = None;
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            primary("recent-merge", "合并复制")
                                .disabled(searching || ids.len() < 2 || error.is_some())
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.action(Action::Recent(Recent::Merge(ids.clone())), cx);
                                })),
                        ),
                )
                .child(if let Some(message) = error {
                    note(message, true).mb(px(8.))
                } else {
                    hint(dark, "合并复制按点选顺序换行，仅复制到本机。").pb(px(8.))
                });
            if let Some(name) = &self.state.peer
                && can_send
            {
                let epoch = self.state.session;
                let current_selection = selection.clone();
                let disabled = searching
                    || error.is_some()
                    || temporary
                    || send_ids.is_empty()
                    || self.saving
                    || self.state.mode != Mode::Home
                    || self.state.alternate_input
                    || bytes > p.max_kb.min(256) * 1024;
                let detail = if temporary {
                    "临时接收的文字不能转发"
                } else if bytes > p.max_kb.min(256) * 1024 {
                    "所选文字超过发送上限，请减少选择"
                } else {
                    "按点选顺序发至对方最近记录，不改写双方剪贴板。"
                };
                group = group.child(divider(dark)).child(
                    line()
                        .child(literal_details(dark, name.clone(), tr(detail)))
                        .child(
                            button("recent-send-selection", "发送所选文字")
                                .disabled(disabled)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    let current = app.runtime.snapshot();
                                    if can_share_recent(&current, epoch)
                                        && app.state.session == epoch
                                        && current_selection.read(cx).as_ref() == Some(&send_ids)
                                        && !app.saving
                                        && !disabled
                                    {
                                        app.action(
                                            Action::Recent(Recent::SendSelection(send_ids.clone())),
                                            cx,
                                        );
                                    }
                                })),
                        ),
                );
            }
        } else {
            let pins = filters.clone();
            let pinned =
                segment("only-pins", "仅收藏", active.pinned, dark).on_click(move |_, _, cx| {
                    pins.update(cx, |value, cx| {
                        value.pinned = !value.pinned;
                        cx.notify();
                    })
                });
            let epoch = self.state.session;
            let original = Arc::downgrade(&recent.entries);
            let clear = button("recent-clear", "清空")
                .disabled(
                    searching
                        || !history_owner(&self.state, epoch)
                        || recent.entries.iter().all(|r| r.pinned),
                )
                .tooltip(tr("清空所有未收藏的记录"))
                .on_click(cx.listener(move |app, _, _, cx| {
                    let live = app.runtime.snapshot();
                    if history_owner(&live, epoch)
                        && app.state.session == epoch
                        && live.peer.is_some()
                        && original.ptr_eq(&Arc::downgrade(&live.recent.entries))
                    {
                        app.action(Action::Recent(Recent::Clear), cx)
                    } else {
                        app.message = "连接、权限或记录已改变，请重新选择".into();
                        cx.notify();
                    }
                }));
            let select = selection.clone();
            let can_select = visible
                .clone()
                .filter(|(e, _)| e.thumbnail.is_none())
                .nth(if can_send { 0 } else { 1 })
                .is_some();
            group = group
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
                        .when(!searching && !recent.entries.is_empty(), |line| {
                            line.child(hint(
                                dark,
                                format!("{} / {}", visible.clone().count(), recent.entries.len()),
                            ))
                        })
                        .child(pinned)
                        .child(clear),
                )
                .when(!recent.entries.is_empty(), |group| {
                    group.child(
                        line()
                            .pt(px(0.))
                            .gap(px(6.))
                            .flex_wrap()
                            .child(filter_group(
                                "recent-kind",
                                ["全部", "文本", "图片"],
                                |f| &mut f.pictures,
                                &filters,
                                dark,
                                cx,
                            ))
                            .child(filter_group(
                                "recent-direction",
                                ["双向", "已发送", "已接收"],
                                |f| &mut f.received,
                                &filters,
                                dark,
                                cx,
                            ))
                            .child(div().flex_1())
                            .child(
                                button("recent-select", "多选文本")
                                    .disabled(!can_select || searching)
                                    .tooltip(tr(if can_send {
                                        "选择 1 至 20 条发送，或 2 至 20 条合并复制"
                                    } else {
                                        "请选择 2 至 20 条文本"
                                    }))
                                    .on_click(move |_, _, cx| {
                                        select.update(cx, |v, cx| {
                                            *v = Some(Vec::new());
                                            cx.notify();
                                        })
                                    }),
                            ),
                    )
                });
        }
        group = group
            .when_some(recent.warning, |el, warning| {
                el.child(note(warning, true).mb(px(8.)))
            })
            .when_some(recent.notice, |el, notice| {
                el.child(hint(dark, notice).pb(px(8.)))
            });
        let empty = if self.state.peer.is_none() {
            "连接后可查看最近记录。"
        } else if searching {
            "正在搜索最近记录…"
        } else if !recent.entries.is_empty() {
            "没有匹配的记录。"
        } else if p.size == 0 {
            "最近记录已关闭。"
        } else if p.paused {
            "已暂停记录，剪贴板仍可同步。"
        } else {
            "同步过的文本和图片会显示在这里。"
        };
        let epoch = self.state.session;
        let direct = !choosing && !self.quick_history && single_send_enabled(&self.state, epoch);
        if direct
            && let Some(name) = self.state.peer.as_ref()
            && visible
                .clone()
                .any(|(e, _)| e.thumbnail.is_none() && !e.temporary)
        {
            group = group.child(
                line().child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .v_flex()
                        .child(
                            div()
                                .truncate()
                                .child(format!("{} · {name}", tr("发送至对方最近记录"))),
                        )
                        .child(hint(dark, "「发到最近」仅发送这条文字，不改写双方剪贴板。")),
                ),
            );
        }
        let actions = RowActions {
            quick: self.quick_history && self.state.mode == Mode::Home,
            selecting: choosing.then(|| selection.clone()),
            send: direct.then_some((epoch, p.max_kb.min(256) * 1024)),
            saving: self.saving,
            now: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
        };
        let mut list = div().v_flex().w_full().max_h(px(302.));
        let mut count = 0;
        for (entry, offset) in visible {
            count += 1;
            list = list
                .child(divider(dark))
                .child(recent_row(entry, offset, &actions, dark, window, cx));
        }
        if count == 0 {
            group = group.child(hint(dark, empty).py(px(14.)).text_center());
        } else {
            group = group
                .child(list.overflow_y_scrollbar().id(("recent-list", session)))
                .when(!choosing, |group| {
                    group.child(hint(dark, "点按记录仅复制到本机。清空时保留收藏。").py(px(8.)))
                });
        }
        group
    }

    fn history_limit(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let epoch = self.state.session;
        let current = self.state.settings.recent.keep_days;
        let allowed = history_owner(&self.state, epoch);
        let mut options = segments(dark);
        for (label, days) in [
            ("不限", 0),
            ("1 天", 1),
            ("7 天", 7),
            ("30 天", 30),
            ("365 天", 365),
        ] {
            options = options.child(
                segment(("keep-days", days as usize), label, current == days, dark)
                    .disabled(!allowed || self.saving || self.state.port == 0)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        let live = app.runtime.snapshot();
                        if history_owner(&live, epoch)
                            && app.state.session == epoch
                            && live.settings.recent.keep_days == current
                        {
                            app.save(|p| p.recent.keep_days = days, cx);
                        }
                    })),
            );
        }
        div()
            .v_flex()
            .child(
                line()
                    .flex_wrap()
                    .child(div().flex_1().child(tr("保留期限")))
                    .child(options),
            )
            .child(
                hint(
                    dark,
                    if allowed {
                        "缩短期限会清除过期的普通记录，收藏除外。离线时在下次连接后清理。"
                    } else {
                        "将键鼠切回本机后才能更改授权。"
                    },
                )
                .pb(px(8.)),
            )
    }

    fn clip_privacy(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = &self.state.settings.recent;
        let epoch = self.state.session;
        let receive_queue = Switch::new("receive-queue")
            .accessibility_label(tr("接收离线文字"))
            .color(rgb(ACCENT))
            .checked(p.receive_queue)
            .disabled(
                self.saving
                    || self.state.port == 0
                    || self.state.mode != Mode::Home
                    || self.state.alternate_input,
            )
            .on_click(cx.listener(move |app, on: &bool, _, cx| {
                let current = app.runtime.snapshot();
                if current.session == epoch
                    && app.state.session == epoch
                    && current.mode == Mode::Home
                    && !current.alternate_input
                {
                    app.save(|p| p.recent.receive_queue = *on, cx);
                }
            }));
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
            .child(self.switch("加密保存最近记录", flag!(recent.save), cx));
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
                self.history_limit(dark, cx),
                line()
                    .child(details(dark, "暂停记录", "继续同步，暂停期间不添加记录。"))
                    .child(self.switch("暂停记录", flag!(recent.paused), cx)),
                line()
                    .child(details(
                        dark,
                        "接收离线文字",
                        if !self.state.settings.clipboard
                            || !self.state.settings.receive_clip
                            || p.paused
                            || p.size == 0
                        {
                            "需开启剪贴板接收和最近记录，并取消暂停。"
                        } else {
                            "仅加到本次连接的最近记录，不写入剪贴板。关闭后清除临时记录。"
                        },
                    ))
                    .child(receive_queue),
                self.toggle("重复复制时移至顶部", flag!(recent.to_top), cx),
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
                self.toggle("共享本机剪贴板", flag!(send_clip), cx),
            ))
            .child(self.sharing_direction(
                dark,
                false,
                self.toggle("接收对方的剪贴板", flag!(receive_clip), cx),
            ));
        let file_warning = file_copy_warning(&self.state);
        let options = rows(
            dark,
            [
                if cfg!(target_os = "linux") {
                    line().child(hint(
                        dark,
                        "优先使用原生 Wayland 剪贴板，不支持时尝试 X11。",
                    ))
                } else {
                    self.toggle("Ctrl+Alt+H 打开最近记录", flag!(history_shortcut), cx)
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
                    .child(self.switch("同步图片", flag!(pictures), cx)),
                div()
                    .v_flex()
                    .child(self.toggle("同步系统剪贴板中的文件", flag!(file_clipboard), cx))
                    .child(
                        line()
                            .pt(px(0.))
                            .child(file_copy_guide(&self.state, dark).flex_1().min_w_0())
                            .child(button("open-file-sharing", "文件共享").on_click(
                                cx.listener(|app, _, _, cx| app.navigate(Page::Files, cx)),
                            )),
                    ),
            ],
        );
        let transfer;
        let status: &str = if !p.clipboard {
            "请先开启右上角的共享剪贴板。"
        } else if self.state.peer.is_none() {
            "连接后即可共享剪贴板。"
        } else if let Some(progress) = self.state.recent.image_progress {
            let (label, percent) = match progress {
                ImageProgress::Sending(n) => ("正在发送图片", n),
                ImageProgress::Receiving(n) => ("正在接收图片", n),
            };
            transfer = format!("{} · {percent}%", tr(label));
            &transfer
        } else {
            &self.state.clipboard
        };
        let peer_note = if p.clipboard
            && p.send_clip
            && p.clip_targets.unwrap_or_default().includes(false)
            && self.state.peer.is_some()
        {
            match self.state.recent.peer_accepts {
                None => Some("等待对方确认剪贴板接收设置。"),
                Some(false) => Some("对方未开启剪贴板接收。请在对方设备开启接收。"),
                Some(true) if p.pictures && !self.state.recent.peer_images => {
                    Some("对方暂不接收图片，仍可发送文字。")
                }
                Some(true) => None,
            }
        } else {
            None
        };
        let epoch = self.state.session;
        let editable = self.state.peer.is_some()
            && p.clipboard
            && self.state.mode == Mode::Home
            && !self.state.alternate_input;
        let submit = |history_only: bool| {
            cx.listener(move |app, _: &ClickEvent, _, cx| {
                let current = app.runtime.snapshot();
                if epoch != app.state.session
                    || current.session != epoch
                    || current.peer.is_none()
                    || !current.settings.clipboard
                    || current.mode != Mode::Home
                    || current.alternate_input
                    || (history_only
                        && (!current.settings.send_clip || !current.recent.peer_history_only))
                {
                    return;
                }
                let text = app.draft.read(cx).value();
                if text.is_empty() || text.len() > MAX_TEXT_BYTES || text.contains('\0') {
                    app.message = "请输入有效文字，最多 256 KiB".into();
                    cx.notify();
                    return;
                }
                let action = if history_only {
                    Action::Recent(Recent::SendText(text.to_string()))
                } else {
                    Action::Copy(text.to_string())
                };
                app.action(action, cx);
            })
        };
        let copy = primary("copy", "写入本机剪贴板")
            .disabled(!editable)
            .on_click(submit(false));
        let send = button("recent-send", "发送至对方最近记录")
            .disabled(!editable || !p.send_clip || !self.state.recent.peer_history_only)
            .on_click(submit(true));
        let editor = card(dark)
            .pt(px(12.))
            .child(
                Textarea::new(&self.draft)
                    .aria_label(tr("要复制的文本"))
                    .h(px(80.)),
            )
            .child(
                line()
                    .flex_wrap()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(hint(dark, "写入后将按剪贴板设置同步。")),
                    )
                    .child(button("clear-editor", "清空输入").on_click(cx.listener(
                        |app, _, window, cx| {
                            app.draft
                                .update(cx, |input, cx| input.set_value("", window, cx));
                        },
                    )))
                    .child(copy),
            )
            .child(divider(dark))
            .child(
                line()
                    .flex_wrap()
                    .child(details(
                        dark,
                        "发送上方文字",
                        if !p.send_clip {
                            "请先开启共享本机剪贴板。"
                        } else if self.state.recent.peer_history_only {
                            "仅供本次连接查看，不写入双方剪贴板。"
                        } else {
                            "需对方使用支持临时记录的版本并开启「接收离线文字」。"
                        },
                    ))
                    .child(send),
            )
            .when_some(self.state.recent.send_notice, |el, msg| {
                el.child(hint(dark, msg).pb(px(8.)))
            });

        stack()
            .when(!status.is_empty(), |el| {
                el.child(note(i18n::label(status.to_owned()), !p.clipboard))
            })
            .child(directions)
            .when(p.multi_device || p.clip_targets.is_some(), |el| {
                let extra = self.file_peer.as_ref().map(|w| w.snapshot());
                el.child(titled(
                    "剪贴板发送目标",
                    self.clip_targets(dark, extra.as_ref(), cx),
                ))
            })
            .when_some(
                file_warning
                    .or(peer_note)
                    .filter(|message| !file_copy_hints(&self.state).contains(message)),
                |el, message| el.child(note(message, file_warning.is_some())),
            )
            .child(titled("选项", options))
            .when_some(
                self.shortcuts.error.filter(|_| p.history_shortcut),
                |el, msg| el.child(note(msg, true)),
            )
            .child(titled("最近", self.recent_items(dark, window, cx)))
            .child(titled("隐私与记录", self.clip_privacy(dark, window, cx)))
            .child(titled("复制文本", editor))
            .child(self.text_outbox(dark, cx))
    }
}

#[cfg(test)]
mod file_copy_tests {
    use super::{Arc, PUBLISHED, file_copy_event, file_copy_hints, file_copy_warning};

    #[test]
    fn direct_history_send_requires_current_session_home_and_active_recording() {
        let mut state = twindesk_runtime::View {
            session: 3,
            peer: Some("primary".into()),
            ..Default::default()
        };
        let p = Arc::make_mut(&mut state.settings);
        p.clipboard = true;
        p.send_clip = true;
        let may_send = super::single_send_enabled;
        state.recent.peer_accepts = Some(true);
        assert!(!may_send(&state, 3));
        state.recent.peer_history_only = true;
        assert!(may_send(&state, 3));
        assert!(!may_send(&state, 2));
        state.alternate_input = true;
        assert!(!may_send(&state, 3));
        state.alternate_input = false;
        state.mode = super::Mode::Driven;
        assert!(!may_send(&state, 3));
        state.mode = super::Mode::Home;
        Arc::make_mut(&mut state.settings).recent.paused = true;
        assert!(!may_send(&state, 3));
        Arc::make_mut(&mut state.settings).recent.paused = false;
        Arc::make_mut(&mut state.settings).recent.size = 0;
        assert!(!may_send(&state, 3));
        Arc::make_mut(&mut state.settings).recent.size = 20;
        Arc::make_mut(&mut state.settings).send_clip = false;
        assert!(!may_send(&state, 3));
    }

    #[test]
    fn only_clipboard_events_report_a_write_and_never_claim_live_contents() {
        let mut state = twindesk_runtime::View {
            peer: Some("peer".into()),
            files: "已发送 1 个文件".into(),
            paste: Some(("manual".into(), 1)),
            ..Default::default()
        };
        assert_eq!(file_copy_event(&state), None);
        state.file_clipboard = PUBLISHED.into();
        let result = file_copy_event(&state).unwrap();
        assert!(result.contains("上次") && result.contains("可能已变"));
        assert!(!result.contains("可直接粘贴"));
        state.file_clipboard = "正在写入系统文件剪贴板…".into();
        assert!(
            file_copy_event(&state)
                .unwrap()
                .ends_with(&state.file_clipboard)
        );
        Arc::make_mut(&mut state.settings).file_clipboard = false;
        state.file_clipboard = "粘贴目录不可用，请重新选择".into();
        assert!(file_copy_event(&state).unwrap().contains("粘贴目录不可用"));
        state.peer = None;
        assert_eq!(file_copy_event(&state), None);
    }

    #[test]
    fn file_copy_waits_for_policy_and_honors_switch_only_and_presentation() {
        let mut state = twindesk_runtime::View {
            peer: Some("peer".into()),
            ..Default::default()
        };
        let p = Arc::make_mut(&mut state.settings);
        p.clipboard = true;
        p.send_clip = true;
        p.file_clipboard = true;
        p.send_files = true;
        p.instant = false;
        assert!(file_copy_hints(&state)[0].contains("等待"));
        state.recent.peer_accepts = Some(true);
        state.recent.peer_files = true;
        assert!(file_copy_hints(&state)[0].contains("切换"));
        state.presentation_until = Some(std::time::Instant::now());
        assert!(file_copy_hints(&state)[0].contains("演示"));
        // via_service selects a local Windows input helper. Clipboard workers
        // still run on the desktop. The pre-login node has no desktop View.
        state.via_service = true;
        state.presentation_until = None;
        state.file_clipboard = PUBLISHED.into();
        assert!(file_copy_event(&state).is_some());
        assert!(file_copy_hints(&state)[0].contains("切换"));
        state.recent.peer_files = false;
        assert!(file_copy_warning(&state).is_some());
    }

    #[test]
    fn legacy_profiles_and_directional_file_grants_are_distinct() {
        let mut state = twindesk_runtime::View {
            peer: Some("peer".to_owned()),
            ..Default::default()
        };
        let settings = Arc::make_mut(&mut state.settings);
        settings.clipboard = true;
        settings.file_clipboard = false;
        settings.send_clip = true;
        settings.receive_clip = true;
        settings.send_files = true;
        settings.receive_files = true;
        settings.directory = std::env::temp_dir();
        assert!(file_copy_hints(&state)[0].contains("两端"));
        Arc::make_mut(&mut state.settings).file_clipboard = true;
        assert_eq!(file_copy_warning(&state), None);
        state.recent.peer_accepts = Some(true);
        assert!(file_copy_warning(&state).unwrap().contains("未接收"));
        state.recent.peer_sends_files = Some(false);
        assert!(
            file_copy_warning(&state)
                .unwrap()
                .contains("同步系统剪贴板中的文件")
        );
        state.recent.peer_sends_files = None;
        assert!(file_copy_hints(&state)[0].contains("对方未接收"));
        assert!(!file_copy_hints(&state)[1].contains("对方未自动发送"));
        state.recent.peer_files = true;
        state.recent.peer_sends_files = Some(false);
        assert!(file_copy_hints(&state)[1].contains("对方未自动发送"));
        Arc::make_mut(&mut state.settings).receive_files = false;
        assert!(file_copy_hints(&state)[1].contains("本机接收需"));
        assert_eq!(file_copy_warning(&state), None);
        state.peer = None;
        state.recent.peer_files = false;
        assert_eq!(file_copy_warning(&state), None);
    }
}
