//! Local activity, following shared/ui-timeline.js. This page only projects
//! the current snapshot. Opt-in previews and searches are scoped to this
//! page and session. Never persist a second history or write search text.
use super::*;
use gpui_kit::component::input::{Input, InputState};
use std::time::{SystemTime, UNIX_EPOCH};
use twindesk_runtime::{View, recent, transfer_size};

const BATCH: usize = 12;

#[derive(Clone, Copy, Default)]
struct Filters {
    hidden: bool,
    page: Option<Page>,
    received: Option<bool>,
    expanded: bool,
    hours: Option<u64>,
}

// Keep visibility across page changes in this app process only. Never store
// event rows, search strings or session data in the UI preferences.
impl Global for Filters {}

impl Filters {
    fn allows(self, page: Page, received: bool) -> bool {
        self.page.is_none_or(|p| p == page) && self.received.is_none_or(|r| r == received)
    }
}

#[derive(Clone, Copy)]
enum Detail<'a> {
    Hidden,
    File(&'a str),
    Clip(&'a recent::Entry, usize),
    Notice(&'a str, &'a str),
}

struct Event<'a> {
    detail: Detail<'a>,
    page: Page,
    kind: &'static str,
    received: bool,
    bytes: u64,
    at_ms: u64,
}

#[derive(Default)]
struct Activity<'a> {
    events: Vec<Event<'a>>,
    // Sent notifications have no preview or individual receipt. Keep their
    // session totals separate from the eight recent incoming notifications.
    notifications: [u32; 2],
}

impl<'a> Activity<'a> {
    fn restricted(state: &View) -> bool {
        // The primary worker remains Home while a tablet borrows input.
        state.presentation_until.is_some() || state.mode == Mode::Driven || state.alternate_input
    }

    fn clips_enabled(state: &View, filter: Filters) -> bool {
        let p = &state.settings;
        p.clipboard
            && !p.recent.paused
            && p.recent.size > 0
            && filter.page.is_none_or(|page| page == Page::Clipboard)
    }

    fn read(
        state: &'a View,
        filter: Filters,
        now: u64,
        query: Option<&str>,
        hits: &[(usize, usize)],
    ) -> Self {
        let mut result = Self::default();
        if filter.hidden || Self::restricted(state) {
            return result;
        }
        let p = &state.settings;
        let preview = query.is_some();
        let needle = query.unwrap_or_default();
        let matches = |text: &str| needle.is_empty() || text.to_lowercase().contains(needle);
        if p.save_history {
            for file in state.history.iter() {
                if filter.allows(Page::Files, file.received) && matches(&file.name) {
                    result.events.push(Event {
                        detail: if preview {
                            Detail::File(&file.name)
                        } else {
                            Detail::Hidden
                        },
                        page: Page::Files,
                        kind: "文件共享",
                        received: file.received,
                        bytes: file.bytes,
                        at_ms: file.at.saturating_mul(1000),
                    });
                }
            }
        }
        if Self::clips_enabled(state, filter) {
            // The worker caps ordinary entries separately from favorites.
            // Search hits are in entry order, never keep clipboard payloads.
            let mut found = hits.iter().copied().peekable();
            for (index, item) in state.recent.entries.iter().enumerate() {
                let offset = if needle.is_empty() {
                    0
                } else if let Some((_, offset)) = found.next_if(|(i, _)| *i == index) {
                    offset
                } else {
                    continue;
                };
                if filter.allows(Page::Clipboard, item.received) {
                    result.events.push(Event {
                        detail: if preview {
                            Detail::Clip(item, offset)
                        } else {
                            Detail::Hidden
                        },
                        page: Page::Clipboard,
                        kind: if item.temporary {
                            "临时接收"
                        } else if item.thumbnail.is_some() {
                            "图片"
                        } else {
                            "文本"
                        },
                        received: item.received,
                        bytes: item.bytes as u64,
                        at_ms: item.at_ms,
                    });
                }
            }
        }
        let dev = &state.device;
        let totals = needle.is_empty() && filter.hours.is_none();
        if state.peer.is_some() && dev.notification_ready() {
            let receive = if dev.original_notifications {
                p.device.receive_original_notifications
            } else {
                p.device.receive_notifications
            };
            if totals
                && filter.allows(Page::Notifications, false)
                && p.device.send_notifications
                && dev.can_send_notifications()
            {
                result.notifications[0] = dev.sent;
            }
            if filter.allows(Page::Notifications, true)
                && receive
                && dev.can_receive_notifications()
            {
                if totals {
                    result.notifications[1] = dev.received;
                }
                for (app, body, at_ms) in dev.visible_notices(&p.device) {
                    if matches(app) || matches(body) {
                        result.events.push(Event {
                            page: Page::Notifications,
                            received: true,
                            bytes: 0,
                            at_ms,
                            kind: "通知",
                            detail: if preview {
                                Detail::Notice(app, body)
                            } else {
                                Detail::Hidden
                            },
                        });
                    }
                }
            }
        }
        if let Some(hours) = filter.hours {
            let since = now.saturating_sub(hours * 3_600_000);
            result.events.retain(|e| (since..=now).contains(&e.at_ms));
        }
        result
            .events
            .sort_by_key(|event| std::cmp::Reverse(event.at_ms));
        result
    }
}

impl Desktop {
    pub(super) fn activity(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let english = self.state.settings.language == 1;
        let label = |zh: &'static str, en: &'static str| if english { en } else { zh };
        if Activity::restricted(&self.state) {
            return note(
                label(
                    "演示勿扰、对方控制本机或键鼠已切换到额外设备时，活动摘要已隐藏。",
                    "Activity is hidden during presentations, remote control and input sharing with an extra device.",
                ),
                false,
            );
        }
        let active = cx.try_global::<Filters>().copied().unwrap_or_default();
        let toggle = label("本次运行显示活动摘要", "Show activity this session");
        let help = label(
            "默认隐藏文件名和内容。离开本页即关闭预览和搜索。",
            "Names and content are hidden by default. Leaving this page closes previews and search.",
        );
        let mut options = card(dark).child(
            line().child(details(dark, toggle, help)).child(
                Switch::new("activity-visible")
                    .accessibility_label(toggle)
                    .checked(!active.hidden)
                    .color(rgb(ACCENT))
                    .on_click(cx.listener(|_, on: &bool, _, cx| {
                        cx.default_global::<Filters>().hidden = !*on;
                        cx.notify();
                    })),
            ),
        );
        if active.hidden {
            return options;
        }
        let session = self.state.session as usize;
        let show = window.use_keyed_state(("activity-details", session), cx, |_, _| false);
        let preview = *show.read(cx);
        let reveal = if preview {
            label("隐藏内容", "Hide content")
        } else {
            label("预览与搜索", "Preview & search")
        };
        let select = |id, title, selected, next: Filters| {
            segment(id, title, selected, dark).on_click(cx.listener(move |_, _, _, cx| {
                cx.set_global(Filters {
                    expanded: false,
                    ..next
                });
                cx.notify();
            }))
        };
        let mut sources = segments(dark);
        for (i, (name, page)) in [
            ("全部", None),
            ("剪贴板", Some(Page::Clipboard)),
            ("传输", Some(Page::Files)),
            ("通知", Some(Page::Notifications)),
        ]
        .into_iter()
        .enumerate()
        {
            sources = sources.child(select(
                ("activity-source", i),
                name,
                active.page == page,
                Filters { page, ..active },
            ));
        }
        let mut directions = segments(dark);
        for (i, (name, received)) in [
            ("双向", None),
            ("已发送", Some(false)),
            ("已接收", Some(true)),
        ]
        .into_iter()
        .enumerate()
        {
            directions = directions.child(select(
                ("activity-direction", i),
                name,
                active.received == received,
                Filters { received, ..active },
            ));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let mut periods = segments(dark);
        for (i, (title, hours)) in [
            (label("不限时间", "Any time"), None),
            (label("1 小时", "1h"), Some(1)),
            (label("24 小时", "24h"), Some(24)),
            (label("7 天", "7d"), Some(168)),
        ]
        .into_iter()
        .enumerate()
        {
            periods = periods.child(select(
                ("activity-period", i),
                title,
                active.hours == hours,
                Filters { hours, ..active },
            ));
        }
        options = options
            .child(divider(dark))
            .child(line().flex_wrap().child(sources).child(directions))
            .child(
                line()
                    .flex_wrap()
                    .child(periods)
                    .child(div().flex_1())
                    .child(button("activity-reveal", reveal).on_click(cx.listener(
                        move |_, _, _, cx| {
                            show.update(cx, |flag, _| *flag = !*flag);
                            cx.default_global::<Filters>().expanded = false;
                            cx.notify();
                        },
                    ))),
            );
        let mut query = String::new();
        let mut hits = Arc::<[(usize, usize)]>::default();
        let mut searching = false;
        if preview {
            let prompt = label(
                "搜索文件名、剪贴板和已授权通知",
                "Search files, clipboard and allowed notifications",
            );
            let input = window.use_keyed_state(("activity-query", session), cx, |window, cx| {
                InputState::new(window, cx).placeholder(prompt)
            });
            query = input.read(cx).value().trim().to_lowercase();
            if !query.is_empty() && Activity::clips_enabled(&self.state, active) {
                let results = window.use_keyed_state(("activity-matches", session), cx, |_, _| {
                    clipboard::Matches::default()
                });
                (hits, searching) = results.update(cx, |index, cx| {
                    index.lookup(&self.state.recent.entries, query.clone(), cx)
                });
            }
            options = options.child(
                line().child(
                    div().flex_1().min_w_0().child(
                        Input::new(&input)
                            .small()
                            .cleanable(true)
                            .aria_label(prompt),
                    ),
                ),
            );
        }
        let Activity {
            notifications,
            events,
        } = Activity::read(
            &self.state,
            active,
            now,
            preview.then_some(query.as_str()),
            &hits,
        );
        let status = if searching {
            label("正在搜索…", "Searching…").to_owned()
        } else {
            let total = events.len();
            if english {
                format!("{total} recent items")
            } else {
                format!("最近记录 · {total} 条")
            }
        };
        if preview
            && Activity::clips_enabled(&self.state, active)
            && let Some(notice) = self.state.recent.notice
        {
            let prefix = label("剪贴板最近操作", "Last clipboard action");
            options = options.child(
                literal_hint(dark, format!("{prefix} · {}", i18n::status(notice))).pb(px(6.)),
            );
        }
        let mut body = stack().child(options.child(literal_hint(dark, status).pb(px(8.))));
        if notifications != [0, 0] {
            let summary = ["已发送", "已接收"]
                .into_iter()
                .zip(notifications)
                .filter(|(_, count)| *count > 0)
                .map(|(direction, count)| format!("{} {count}", tr(direction)))
                .collect::<Vec<_>>()
                .join(" · ");
            body = body.child(
                card(dark).child(
                    line()
                        .child(dot(rgb(0xff6961), 7.))
                        .child(literal_details(
                            dark,
                            format!("{} · {}", tr("通知"), tr("本次连接")),
                            summary,
                        ))
                        .child(
                            button("activity-notifications", "查看")
                                .accessibility_label(label("打开通知", "Open Notifications"))
                                .on_click(cx.listener(|app, _, _, cx| {
                                    app.navigate(Page::Notifications, cx)
                                })),
                        ),
                ),
            );
        }
        if events.is_empty() {
            if notifications == [0, 0] && !searching {
                let empty = match active.page {
                    Some(Page::Files) if !self.state.settings.save_history => label(
                        "传输记录已关闭，可在「通用」中开启。",
                        "Transfer history is off. Turn it on in General.",
                    ),
                    Some(Page::Clipboard) if self.state.settings.recent.paused => label(
                        "剪贴板记录已暂停，可在「剪贴板」中恢复。",
                        "Clipboard history is paused. Resume it in Clipboard.",
                    ),
                    _ if !query.is_empty()
                        || active.hours.is_some()
                        || active.page.is_some()
                        || active.received.is_some() =>
                    {
                        label("当前筛选条件下没有活动。", "No matching activity.")
                    }
                    _ => label(
                        "暂无活动。开启最近记录、传输记录或通知同步后，摘要会显示在这里。",
                        "No activity yet. Enable clipboard history, transfer history or notification sync to see summaries.",
                    ),
                };
                body = body.child(note(empty, false));
            }
            return body;
        }

        let mut list = card(dark);
        let limit = if active.expanded { events.len() } else { BATCH };
        for (i, event) in events.iter().take(limit).enumerate() {
            let page = event.page;
            let title = if page == Page::Clipboard {
                format!("{} · {}", tr("剪贴板"), tr(event.kind))
            } else {
                tr(event.kind).to_owned()
            };
            let direction = tr(if event.received {
                "已接收"
            } else {
                "已发送"
            });
            let meta = if page == Page::Notifications {
                direction.to_owned()
            } else {
                format!("{direction} · {}", transfer_size(event.bytes))
            };
            let color = match page {
                Page::Clipboard => 0x30b0c7,
                Page::Notifications => 0xff6961,
                _ => ACCENT,
            };
            let age = i18n::age(now.saturating_sub(event.at_ms) / 1000);
            // Materialize only visible rows. Do not put previews in button
            // labels, cached results, diagnostics, or the settings index.
            let content = match event.detail {
                Detail::Hidden => None,
                Detail::File(name) => Some(name.to_owned()),
                Detail::Clip(item, off) if item.thumbnail.is_none() => Some(item.excerpt(off)),
                Detail::Clip(..) => None,
                Detail::Notice(app, "") => Some(app.to_owned()),
                Detail::Notice(app, body) => Some(format!("{app} · {body}")),
            };
            let open = format!("{} · {title} · {meta} · {age}", tr("打开"));
            list = list.when(i > 0, |el| el.child(divider(dark))).child(
                line()
                    .child(dot(rgb(color), 7.))
                    .child(match content {
                        None => literal_details(dark, title, meta),
                        Some(text) => div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(div().truncate().child(text))
                            .child(literal_hint(dark, format!("{title} · {meta}")).truncate()),
                    })
                    .child(literal_hint(dark, age))
                    .when_some(
                        match event.detail {
                            Detail::Clip(item, _)
                                if self.state.peer.is_some() && self.state.mode == Mode::Home =>
                            {
                                Some(item.id)
                            }
                            _ => None,
                        },
                        |line, id| {
                            line.child(
                                button(("activity-copy", id as usize), "复制")
                                    .tooltip(tr("仅复制到本机"))
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        let live = app.runtime.snapshot();
                                        if live.peer.is_some()
                                            && live.session == app.state.session
                                            && live.session as usize == session
                                            && live.mode == Mode::Home
                                            && !Activity::restricted(&live)
                                            && Activity::clips_enabled(&live, active)
                                            && live.recent.entries.iter().any(|item| item.id == id)
                                        {
                                            app.action(
                                                Action::Recent(recent::Action::Copy(id)),
                                                cx,
                                            );
                                        }
                                    })),
                            )
                        },
                    )
                    .child(
                        button(("activity-open", i), "查看")
                            .accessibility_label(open)
                            .on_click(cx.listener(move |app, _, _, cx| app.navigate(page, cx))),
                    ),
            );
        }
        if events.len() > BATCH {
            let text = if active.expanded {
                label("收起", "Show less")
            } else {
                label("查看全部", "Show all")
            };
            list = list
                .child(divider(dark))
                .child(line().justify_center().child(
                    button("activity-more", format!("{text} · {}", events.len())).on_click(
                        cx.listener(|_, _, _, cx| {
                            let filters = cx.default_global::<Filters>();
                            filters.expanded = !filters.expanded;
                            cx.notify();
                        }),
                    ),
                ));
        }
        body.child(list)
    }
}

#[cfg(test)]
mod tests {
    use super::{Activity, Arc, Filters, Instant, Mode, Page, View};
    use twindesk_runtime::Transfer;

    fn sample() -> View {
        let mut view = View {
            peer: Some("peer".into()),
            ..Default::default()
        };
        let settings = Arc::make_mut(&mut view.settings);
        settings.save_history = true;
        settings.device.send_notifications = true;
        settings.device.receive_notifications = true;
        view.device.ready = true;
        view.device.sent = 4;
        view.device.received = 7;
        for (at, received) in [(2, true), (8, false), (3, true)] {
            Arc::make_mut(&mut view.history).push_back(Transfer {
                name: "private".into(),
                at,
                bytes: 128,
                received,
            });
        }
        view
    }

    #[test]
    fn newest_first_with_direction_and_session_filters() {
        let view = sample();
        let mut filter = Filters {
            received: Some(true),
            ..Default::default()
        };
        let activity = Activity::read(&view, filter, 9000, None, &[]);
        assert_eq!(
            activity.events.iter().map(|e| e.at_ms).collect::<Vec<_>>(),
            [3000, 2000]
        );
        assert_eq!(activity.notifications, [0, 7]);
        filter.page = Some(Page::Notifications);
        filter.received = None;
        let activity = Activity::read(&view, filter, 9000, None, &[]);
        assert!(activity.events.is_empty());
        assert_eq!(activity.notifications, [4, 7]);
    }

    #[test]
    fn filenames_are_opt_in_and_time_filters_exclude_session_totals() {
        let mut view = sample();
        Arc::make_mut(&mut view.history)[1].name = "Design草图.png".into();
        let filter = Filters::default();
        let hidden = Activity::read(&view, filter, 9000, None, &[]);
        assert!(
            hidden
                .events
                .iter()
                .all(|e| matches!(e.detail, super::Detail::Hidden))
        );
        let search = Activity::read(&view, filter, 9000, Some("design草图"), &[]);
        assert_eq!(search.events.len(), 1);
        assert_eq!(search.notifications, [0, 0]);
        assert!(matches!(
            search.events[0].detail,
            super::Detail::File("Design草图.png")
        ));
        let hour = Filters {
            hours: Some(1),
            ..filter
        };
        let within = Activity::read(&view, hour, 3_608_000, None, &[]);
        assert_eq!(within.events.len(), 1);
        assert_eq!(within.notifications, [0, 0]);
        assert!(
            Activity::read(&view, hour, 3_608_001, None, &[])
                .events
                .is_empty()
        );
        Arc::make_mut(&mut view.settings).save_history = false;
        assert!(
            Activity::read(&view, filter, 9000, Some("design草图"), &[])
                .events
                .is_empty()
        );
    }

    #[test]
    fn hide_during_presentations_and_on_revocation() {
        let mut view = sample();
        let check = |view: &View, filter| {
            let activity = Activity::read(view, filter, 9000, None, &[]);
            assert!(activity.events.is_empty());
            assert_eq!(activity.notifications, [0, 0]);
        };
        check(
            &view,
            Filters {
                hidden: true,
                ..Default::default()
            },
        );
        view.presentation_until = Some(Instant::now());
        check(&view, Filters::default());
        view.presentation_until = None;
        view.mode = Mode::Driven;
        check(&view, Filters::default());
        view.mode = Mode::Home;
        view.alternate_input = true;
        check(&view, Filters::default());
        view.alternate_input = false;
        let p = Arc::make_mut(&mut view.settings);
        p.save_history = false;
        p.device.receive_notifications = false;
        p.device.send_notifications = false;
        check(&view, Filters::default());
        Arc::make_mut(&mut view.settings)
            .device
            .receive_notifications = true;
        view.peer = None;
        check(&view, Filters::default());
    }
}
