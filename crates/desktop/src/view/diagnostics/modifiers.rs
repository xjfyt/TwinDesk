//! A single, local observation. Keep it out of runtime snapshots, logs, and
//! clipboard summaries. Neither rendering nor window activation samples keys.
use super::*;
use twindesk_runtime::View;

const LIFETIME: Duration = Duration::from_secs(15);

struct Sample {
    connection: (u64, bool),
    at: Instant,
    keys: Vec<&'static str>,
}

fn connection(v: &View) -> (u64, bool) {
    // Disconnect clears the peer without advancing the session counter.
    (v.session, v.peer.is_some())
}

fn local(v: &View) -> bool {
    v.mode == Mode::Home
        && !v.alternate_input
        && !v.controls.direct.exclusive()
        && v.presentation_until.is_none()
}

fn check(
    shown: &View,
    live: &View,
    foreground: bool,
    query: impl FnOnce() -> Vec<&'static str>,
) -> Option<Sample> {
    (foreground && connection(shown) == connection(live) && local(shown) && local(live)).then(
        || Sample {
            connection: connection(live),
            at: Instant::now(),
            keys: query(),
        },
    )
}

impl Sample {
    fn valid(&self, v: &View, now: Instant) -> bool {
        self.connection == connection(v)
            && local(v)
            && now.saturating_duration_since(self.at) < LIFETIME
    }

    fn label(&self) -> String {
        if self.keys.is_empty() {
            tr("检查时 Windows 未报告有修饰键按下。").into()
        } else {
            let names = self
                .keys
                .iter()
                .map(|key| tr(key))
                .collect::<Vec<_>>()
                .join(" · ");
            format!("{}  {names}", tr("检查时 Windows 报告按下的键"))
        }
    }
}

pub(super) fn panel(v: &View, dark: bool, window: &mut Window, cx: &mut Context<Desktop>) -> Div {
    let result = window.use_keyed_state::<Option<(Sample, Task<()>)>>(
        "modifier-result",
        cx,
        |window, cx| {
            cx.observe_window_activation(window, |sample, window, cx| {
                if !window.is_window_active() {
                    sample.take();
                    cx.notify();
                }
            })
            .detach();
            None
        },
    );
    let foreground = window.is_window_active();
    if result
        .read(cx)
        .as_ref()
        .is_some_and(|(s, _)| !foreground || !s.valid(v, Instant::now()))
    {
        result.update(cx, |sample, _| *sample = None);
    }
    let sample = result.read(cx).as_ref().map(|(s, _)| s);
    let advice = if !local(v) {
        "请先收回键鼠、停止手柄直通并退出演示模式。"
    } else if sample.is_some_and(|s| !s.keys.is_empty()) {
        "若已松手，请单独按下再松开上面显示的键，然后重新检查。"
    } else {
        "松开 Ctrl、Shift、Alt 和 Win 后，用鼠标点击检查。只检查一次，不会模拟按键。"
    };
    let label = sample.map(Sample::label);
    let warning = sample.is_some_and(|s| !s.keys.is_empty());
    let rendered = connection(v);
    let button = button("check-modifiers", "检查修饰键")
        .disabled(!foreground || !local(v))
        .on_click(cx.listener(move |app, _, window, cx| {
            let foreground = app.page == Page::Diagnostics
                && window.is_window_active()
                && rendered == connection(&app.state);
            let sample = check(
                &app.state,
                &app.runtime.snapshot(),
                foreground,
                crate::integration::pressed_modifiers,
            );
            result.update(cx, |value, cx| {
                // Replacing or clearing a result cancels its one-shot redraw.
                // Expiry never depends on process metrics or queries keys again.
                *value = sample.map(|sample| {
                    let expiry = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(LIFETIME).await;
                        let _ = this.update(cx, |_, cx| cx.notify());
                    });
                    (sample, expiry)
                });
            });
            cx.notify();
        }));
    div()
        .v_flex()
        .gap(px(6.))
        .py(px(9.))
        .child(
            div()
                .h_flex()
                .gap(px(10.))
                .child(hint(dark, advice).min_w_0().flex_1())
                .child(button),
        )
        .when_some(label, |panel, text| panel.child(note(text, warning)))
}

#[cfg(test)]
mod tests {
    use super::{Instant, LIFETIME, Mode, View, check};

    #[test]
    fn check_requires_local_control_in_both_snapshots_and_the_foreground() {
        let shown = View::default();
        let mut live = shown.clone();
        let never = || panic!("disallowed check must not query the keyboard");
        assert!(check(&shown, &live, false, never).is_none());
        live.session += 1;
        assert!(check(&shown, &live, true, never).is_none());
        live.session = shown.session;
        for mode in [Mode::Driving, Mode::Driven] {
            live.mode = mode;
            assert!(check(&shown, &live, true, never).is_none());
            assert!(check(&live, &shown, true, never).is_none());
        }
        live.mode = Mode::Home;
        live.alternate_input = true;
        assert!(check(&shown, &live, true, never).is_none());
        live.alternate_input = false;
        live.presentation_until = Some(Instant::now());
        assert!(check(&shown, &live, true, never).is_none());
    }

    #[test]
    fn disconnect_invalidates_the_online_result_before_the_next_session() {
        let online = View {
            session: 9,
            peer: Some("peer".into()),
            ..Default::default()
        };
        let mut offline = online.clone();
        offline.peer = None;
        let sample = check(&online, &online, true, || vec!["左 Ctrl"]).unwrap();
        assert!(!sample.valid(&offline, sample.at));
        assert!(check(&online, &offline, true, || panic!("stale online button")).is_none());
        assert!(check(&offline, &online, true, || panic!("stale offline button")).is_none());
        assert!(check(&offline, &offline, true, Vec::new).is_some());
    }

    #[test]
    fn offline_results_expire_and_cannot_follow_a_handoff_or_reconnection() {
        let mut v = View::default();
        let sample = check(&v, &v, true, || vec!["左 Ctrl", "右 Alt"]).unwrap();
        assert!(sample.valid(&v, sample.at));
        assert!(sample.label().contains("Ctrl") && sample.label().contains("Alt"));
        assert!(!sample.valid(&v, sample.at + LIFETIME));
        v.alternate_input = true;
        assert!(!sample.valid(&v, sample.at));
        v.alternate_input = false;
        v.session += 1;
        assert!(!sample.valid(&v, sample.at));
        let clear = check(&v, &v, true, Vec::new).unwrap();
        assert!(!clear.label().contains("Ctrl"));
    }
}
