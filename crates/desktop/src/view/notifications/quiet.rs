//! TD-160. These preferences suppress local banners only. They grant no
//! notification permissions and are never sent to another device.
use super::*;
use device::QuietHours;
use gpui_kit::component::input::{Input, InputState};

fn clock(minutes: u16) -> String {
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

fn minutes(value: &str) -> Option<u16> {
    let value = value.trim();
    let (h, m) = value.split_once(':')?;
    if !(1..=2).contains(&h.len())
        || m.len() != 2
        || !h.bytes().chain(m.bytes()).all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let (h, m) = (h.parse::<u16>().ok()?, m.parse::<u16>().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

fn parse(start: &str, end: &str) -> Result<QuietHours, &'static str> {
    let (Some(start_minutes), Some(end_minutes)) = (minutes(start), minutes(end)) else {
        return Err("请用 24 小时制填写时间，例如 22:00。");
    };
    if start_minutes == end_minutes {
        return Err("开始和结束时间不能相同。全天静音请使用上方的勿扰开关。");
    }
    Ok(QuietHours {
        enabled: true,
        start_minutes,
        end_minutes,
    })
}

fn editable(v: &twindesk_runtime::View, epoch: u64) -> bool {
    v.session == epoch
        && v.mode == Mode::Home
        && !v.alternate_input
        && v.port != 0
        && !v.via_service
}

impl Desktop {
    pub(super) fn quiet_hours(
        &self,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let v = &self.state;
        let epoch = v.session;
        let saved = v.settings.device.quiet_hours;
        let locked = self.saving || !editable(v, epoch);
        let toggle = Switch::new("quiet-schedule")
            .accessibility_label(tr("定时勿扰"))
            .color(rgb(ACCENT))
            .checked(saved.enabled)
            .disabled(locked)
            .on_click(cx.listener(move |app, enabled: &bool, _, cx| {
                let current = app.runtime.snapshot();
                if editable(&current, epoch) && current.settings.device.quiet_hours == saved {
                    app.save(|p| p.device.quiet_hours.enabled = *enabled, cx);
                }
            }));
        let mut panel = card(dark).child(
            line()
                .child(details(
                    dark,
                    "定时勿扰",
                    "按本机时间暂停横幅，已允许的通知仍会出现在最近通知中。",
                ))
                .child(toggle),
        );
        if !saved.enabled {
            return panel;
        }
        // Only the open settings page needs a clock. The worker evaluates
        // the actual rule on delivery, independent of this status hint.
        let key = format!(
            "quiet-{}-{}-{}",
            epoch, saved.start_minutes, saved.end_minutes
        );
        let active =
            window.use_keyed_state::<(Option<bool>, Task<()>)>(key.clone(), cx, |_, cx| {
                let timer = cx.spawn(async move |this, cx| {
                    loop {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default();
                        cx.background_executor()
                            .timer(Duration::from_millis(
                                60_000 - (now.as_millis() % 60_000) as u64,
                            ))
                            .await;
                        if this
                            .update(cx, |value, cx| {
                                let next = saved.active();
                                if value.0 != next {
                                    value.0 = next;
                                    cx.notify();
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                // Drop the timer together with the page or saved schedule.
                (saved.active(), timer)
            });
        let status = if v.presentation_until.is_some() {
            "演示勿扰期间仅在此窗口显示对方通知。"
        } else if v.settings.device.quiet {
            "手动勿扰已开启，时段结束后仍会静音。"
        } else {
            match active.read(cx).0 {
                Some(true) => "当前在勿扰时段内",
                Some(false) => "当前不在勿扰时段内",
                None => "无法确认本地时间或时段，已暂停横幅。",
            }
        };
        let field = |id: &str, value: u16, window: &mut Window, cx: &mut Context<Self>| {
            window.use_keyed_state(format!("{key}-{id}"), cx, |window, cx| {
                InputState::new(window, cx)
                    .default_value(clock(value))
                    .placeholder("HH:MM")
            })
        };
        let start = field("start", saved.start_minutes, window, cx);
        let end = field("end", saved.end_minutes, window, cx);
        let draft = parse(&start.read(cx).value(), &end.read(cx).value());
        let input = |label: &'static str, field: &Entity<InputState>| {
            div()
                .h_flex()
                .gap(px(6.))
                .items_center()
                .child(hint(dark, label))
                .child(
                    div().w(px(86.)).child(
                        Input::new(field)
                            .small()
                            .disabled(locked)
                            .aria_label(tr(label)),
                    ),
                )
        };
        let fields = line()
            .flex_wrap()
            .child(input("开始时间", &start))
            .child(input("结束时间", &end));
        let save = button("save-quiet-schedule", "保存时段")
            .disabled(locked || draft.is_err() || draft == Ok(saved))
            .on_click(cx.listener(move |app, _, _, cx| {
                let current = app.runtime.snapshot();
                if editable(&current, epoch)
                    && current.settings.device.quiet_hours == saved
                    && let Ok(next) = parse(&start.read(cx).value(), &end.read(cx).value())
                {
                    app.save(|p| p.device.quiet_hours = next, cx);
                }
            }));
        let time = format!(
            "{} · {} – {}{}",
            tr(status),
            clock(saved.start_minutes),
            if saved.end_minutes < saved.start_minutes {
                format!("{} ", tr("次日"))
            } else {
                String::new()
            },
            clock(saved.end_minutes)
        );
        panel = panel
            .child(divider(dark))
            .child(fields.child(save))
            .child(literal_hint(dark, time).pb(px(8.)));
        if let Err(error) = draft {
            panel = panel.child(note(error, true).mb(px(8.)));
        }
        panel
    }

    pub(super) fn mute_app(&self, id: &str, index: usize, cx: &mut Context<Self>) -> Button {
        let v = &self.state;
        let epoch = v.session;
        let muted = v.settings.device.quiet_apps.contains(id);
        let id = id.to_owned();
        button(
            ("mute-notification", index),
            if muted {
                "恢复横幅"
            } else {
                "仅在窗口显示"
            },
        )
        .disabled(self.saving || !editable(v, epoch))
        .on_click(cx.listener(move |app, _, _, cx| {
            let current = app.runtime.snapshot();
            let p = &current.settings.device;
            if editable(&current, epoch)
                && !current.device.original_notifications
                && p.receive_notifications
                && p.receive_apps.contains(&id)
                && p.quiet_apps.contains(&id) == muted
            {
                app.save(
                    |prefs| {
                        if muted {
                            prefs.device.quiet_apps.remove(&id);
                        } else {
                            prefs.device.quiet_apps.insert(id.clone());
                        }
                    },
                    cx,
                );
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{Mode, QuietHours, clock, editable, minutes, parse};

    #[test]
    fn only_local_current_session_can_change_banners() {
        let mut v = twindesk_runtime::View {
            session: 9,
            port: 47800,
            ..Default::default()
        };
        assert!(editable(&v, 9));
        assert!(!editable(&v, 8));
        v.alternate_input = true;
        assert!(!editable(&v, 9));
        v.alternate_input = false;
        v.mode = Mode::Driven;
        assert!(!editable(&v, 9));
        v.mode = Mode::Home;
        v.via_service = true;
        assert!(!editable(&v, 9));
    }

    #[test]
    fn editor_round_trips_every_minute_and_rejects_ambiguous_inputs() {
        for n in 0..1440 {
            assert_eq!(minutes(&clock(n)), Some(n));
        }
        assert_eq!(
            parse("22:00", "7:00").unwrap(),
            QuietHours {
                enabled: true,
                ..Default::default()
            }
        );
        for invalid in [
            "", "24:00", "10:60", "07:00", "12:3", "+7:00", "6:07 PM", "9:30:00",
        ] {
            assert!(parse(invalid, "07:00").is_err());
        }
    }
}
