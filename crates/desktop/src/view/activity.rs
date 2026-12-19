//! Local activity, following shared/ui-timeline.js. This page only projects
//! metadata from the current snapshot. No payloads, paths or extra history.
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};
use twindesk_runtime::{View, transfer_size};

const BATCH: usize = 12;

#[derive(Clone, Copy, Default)]
struct Filters {
    hidden: bool,
    page: Option<Page>,
    received: Option<bool>,
    expanded: bool,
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
struct Event {
    page: Page,
    kind: &'static str,
    received: bool,
    bytes: u64,
    at_ms: u64,
}

#[derive(Default)]
struct Activity {
    events: Vec<Event>,
    // Notifications don't have local timestamps. Show only the active
    // session's authorized counters, never invent a time or read a preview.
    notifications: [u32; 2],
}

impl Activity {
    fn restricted(state: &View) -> bool {
        // The primary worker remains Home while a tablet borrows input.
        state.presentation_until.is_some() || state.mode == Mode::Driven || state.alternate_input
    }

    fn read(state: &View, filter: Filters) -> Self {
        let mut result = Self::default();
        if filter.hidden || Self::restricted(state) {
            return result;
        }
        let p = &state.settings;
        if p.save_history {
            for file in state.history.iter() {
                if filter.allows(Page::Files, file.received) {
                    result.events.push(Event {
                        page: Page::Files,
                        kind: "文件共享",
                        received: file.received,
                        bytes: file.bytes,
                        at_ms: file.at.saturating_mul(1000),
                    });
                }
            }
        }
        if p.clipboard && !p.recent.paused && p.recent.size > 0 {
            for item in state.recent.entries.iter().take(p.recent.size) {
                if filter.allows(Page::Clipboard, item.received) {
                    result.events.push(Event {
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
        result
            .events
            .sort_by_key(|event| std::cmp::Reverse(event.at_ms));
        let dev = &state.device;
        if state.peer.is_some() && dev.notification_ready() {
            let receive = if dev.original_notifications {
                p.device.receive_original_notifications
            } else {
                p.device.receive_notifications
            };
            if filter.allows(Page::Notifications, false)
                && p.device.send_notifications
                && dev.can_send_notifications()
            {
                result.notifications[0] = dev.sent;
            }
            if filter.allows(Page::Notifications, true)
                && receive
                && dev.can_receive_notifications()
            {
                result.notifications[1] = dev.received;
            }
        }
        result
    }
}

impl Desktop {
    pub(super) fn activity(&self, dark: bool, _window: &mut Window, cx: &mut Context<Self>) -> Div {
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
            "只汇总已有记录，不显示文件名和正文。隐藏摘要不会清除记录。",
            "Summaries omit filenames and message content. Hiding them keeps the original records.",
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
        options = options
            .child(divider(dark))
            .child(line().flex_wrap().child(sources).child(directions));
        let mut body = stack().child(options);
        let Activity {
            notifications,
            events,
        } = Activity::read(&self.state, active);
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
            if notifications == [0, 0] {
                let empty = match active.page {
                    Some(Page::Files) if !self.state.settings.save_history => label(
                        "传输记录已关闭，可在「通用」中开启。",
                        "Transfer history is off. Turn it on in General.",
                    ),
                    Some(Page::Clipboard) if self.state.settings.recent.paused => label(
                        "剪贴板记录已暂停，可在「剪贴板」中恢复。",
                        "Clipboard history is paused. Resume it in Clipboard.",
                    ),
                    _ if active.page.is_some() || active.received.is_some() => {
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

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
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
            let meta = format!("{direction} · {}", transfer_size(event.bytes));
            let color = if page == Page::Clipboard {
                0x30b0c7
            } else {
                ACCENT
            };
            let age = i18n::age(now.saturating_sub(event.at_ms / 1000));
            let open = format!("{} · {title} · {meta} · {age}", tr("打开"));
            list = list.when(i > 0, |el| el.child(divider(dark))).child(
                line()
                    .child(dot(rgb(color), 7.))
                    .child(literal_details(dark, title, meta))
                    .child(literal_hint(dark, age))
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
        let activity = Activity::read(&view, filter);
        assert_eq!(
            activity.events.iter().map(|e| e.at_ms).collect::<Vec<_>>(),
            [3000, 2000]
        );
        assert_eq!(activity.notifications, [0, 7]);
        filter.page = Some(Page::Notifications);
        filter.received = None;
        let activity = Activity::read(&view, filter);
        assert!(activity.events.is_empty());
        assert_eq!(activity.notifications, [4, 7]);
    }

    #[test]
    fn hide_during_presentations_and_on_revocation() {
        let mut view = sample();
        let check = |view: &View, filter| {
            let activity = Activity::read(view, filter);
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
