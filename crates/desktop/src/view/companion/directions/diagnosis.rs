//! Read-only, per-row observations. Never infer the other devices' network
//! health from the primary link, or a grant from a compatibility default.
use super::*;
use crate::delivery::PeerSlot;
use crate::view::diagnostics::{can_copy, sample_hint, sample_summary};
use twindesk_runtime::{ReportedInput as Input, transfer_size};
use twindesk_session::link::Stats;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Device {
    Primary,
    Computer,
    Tablet,
    FileComputer,
    Phone,
}

struct Report<'a> {
    device: Device,
    stats: &'a Stats,
    files: [bool; 2],
    // Outbound local settings and a separate report from the selected peer.
    input: Option<(Input, Input)>,
    tablet: Option<&'a View>,
}

fn local_input(p: &Preferences, primary: bool) -> Input {
    match (p.drive, p.mouse, p.keyboard) {
        (true, true, true) => Input::Both,
        (true, true, false) => Input::Mouse,
        (true, false, true) if primary && p.hotkey_switch == 2 => Input::Keyboard,
        _ => Input::Unavailable,
    }
}

fn input_label(mode: Input) -> &'static str {
    match mode {
        Input::Unknown => "未声明",
        Input::Unavailable => "不可用",
        Input::Both => "鼠标和键盘",
        Input::Mouse => "仅鼠标",
        Input::Keyboard => "仅键盘",
    }
}

fn inspect<'a>(main: &'a View, role: Role<'a>, file_only: bool) -> Report<'a> {
    let p = &main.settings;
    let (device, peer) = match role {
        Role::Primary => (Device::Primary, main),
        Role::Extra(peer) if file_only => (Device::FileComputer, peer),
        Role::Extra(peer) if peer.tablet => (Device::Tablet, peer),
        Role::Extra(peer) => (Device::Computer, peer),
        Role::Phone => {
            return Report {
                device: Device::Phone,
                stats: &main.phone.stats,
                files: [p.send_files, p.receive_files],
                input: None,
                tablet: None,
            };
        }
    };
    let tablet = device == Device::Tablet;
    let remote = if tablet {
        // The tablet reports its forward policy independently of a temporary
        // reverse-control grant. Only the local adapter supplies these codes.
        match peer.tablet_reason.as_str() {
            "ready" if peer.tablet_ready && peer.tablet_keyboard_reported => {
                if peer.tablet_keyboard {
                    Input::Both
                } else {
                    Input::Mouse
                }
            }
            "paused" | "accessibility" | "adb" | "display" => Input::Unavailable,
            _ => Input::Unknown,
        }
    } else {
        peer.controls.reported_input
    };
    Report {
        device,
        stats: &peer.stats,
        files: [
            p.send_files && peer.settings.send_files && (!tablet || p.tablet_sharing.send_files),
            p.receive_files
                && peer.settings.receive_files
                && (device == Device::Primary || (tablet && p.tablet_sharing.receive_files)),
        ],
        input: (!file_only).then_some((local_input(p, device == Device::Primary), remote)),
        tablet: tablet.then_some(peer),
    }
}

impl Report<'_> {
    fn file_label(&self) -> &'static str {
        match self.files {
            [true, true] => "允许收发文件",
            [true, false] => "仅发送文件",
            [false, true] => "仅接收文件",
            [false, false] => "文件收发已关闭",
        }
    }

    fn age(&self) -> Option<u64> {
        self.stats.sampled_at.map(|at| at.elapsed().as_secs())
    }

    fn summary(&self) -> String {
        // No names, addresses, paths, worker strings, peer IDs or content.
        let s = self.stats;
        let mut text = format!(
            "TwinDesk {} · {} {}\nDevice: {:?} · files (send/receive): {}/{}",
            option_env!("TWINDESK_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
            std::env::consts::OS,
            std::env::consts::ARCH,
            self.device,
            self.files[0],
            self.files[1]
        );
        if let Some((local, peer)) = self.input {
            text.push_str(&format!(
                "\nInput (local offer/peer accepts): {local:?}/{peer:?}"
            ));
        }
        if let Some(tablet) = self.tablet {
            let reason = match tablet.tablet_reason.as_str() {
                known @ ("ready" | "paused" | "accessibility" | "adb" | "display") => known,
                _ => "unknown",
            };
            text.push_str(&format!(" · tablet: {reason}"));
        }
        text.push_str(&sample_summary(s, self.input.is_some()));
        text
    }

    fn readings(&self) -> Option<String> {
        let s = self.stats;
        s.sampled_at?;
        let jitter = s
            .jitter_ms
            .map_or_else(|| "—".into(), |ms| format!("{ms} ms"));
        let mut line = format!("{} · {jitter}", tr("心跳抖动"));
        if self.input.is_some() {
            line.push_str(&format!(
                "    {} · {}/64",
                tr("本机键鼠队列峰值"),
                s.input_peak
            ));
        }
        Some(line)
    }

    fn panel(&self, dark: bool, copy: Button) -> Div {
        let s = self.stats;
        let (age, traffic) = if let Some(n) = self.age() {
            let age = if n == 0 {
                tr("刚刚").to_owned()
            } else {
                format!("{n} {}", tr("秒前"))
            };
            let rtt = s.rtt_ms.map_or_else(|| "—".into(), |n| format!("{n} ms"));
            let rate = format!(
                "RTT {rtt}  ·  ↑ {}/s  ·  ↓ {}/s",
                transfer_size(s.tx_bps),
                transfer_size(s.rx_bps)
            );
            (age, rate)
        } else {
            (tr("等待采样").to_owned(), "—".to_owned())
        };
        let mut panel = div()
            .v_flex()
            .gap(px(5.))
            .min_w_0()
            .text_size(px(12.))
            .line_height(px(18.))
            .rounded(px(7.))
            .bg(rgb(ACCENT).alpha(if dark { 0.12 } else { 0.06 }))
            .p(px(10.))
            .mb(px(8.))
            .child(
                div()
                    .h_flex()
                    .gap(px(8.))
                    .child(literal_details(
                        dark,
                        format!("{} · {} · {age}", tr("已连接"), tr("网络采样")),
                        traffic,
                    ))
                    .child(copy),
            )
            .when_some(self.readings(), |el, line| el.child(line))
            .when_some(sample_hint(s), |el, text| el.child(hint(dark, text)));
        if let Some((local, remote)) = self.input {
            panel = panel.child(format!(
                "{} · {}    {} · {}",
                tr("本机控制设置"),
                tr(input_label(local)),
                tr("对方接收能力"),
                tr(input_label(remote))
            ));
            if self.tablet.is_none() {
                match remote {
                    Input::Unknown => {
                        panel = panel.child(hint(
                            dark,
                            "尚未收到对方的键鼠设置。旧版可能不提供这项信息。",
                        ))
                    }
                    Input::Unavailable => {
                        panel = panel.child(hint(
                            dark,
                            "对方暂不接受控制。请在对方电脑检查共享开关、锁定状态和助手是否就绪。",
                        ))
                    }
                    _ => {}
                }
            }
        }
        if let Some(peer) = self.tablet {
            panel = panel.child(hint(dark, tablet_hint(peer)));
        }
        panel
            .child(format!(
                "{} · {}",
                tr("本机文件权限"),
                tr(self.file_label())
            ))
            .child(hint(
                dark,
                "摘要仅含版本、系统、状态和指标，复制后可能随剪贴板同步。",
            ))
    }
}

// Link updates normally redraw the age themselves. While the selected row
// is visible, age the last sample even if no further events arrive.
pub(super) fn refresh_age(window: &mut Window, cx: &mut Context<Desktop>) {
    let clock =
        window.use_keyed_state::<(Cell<Instant>, Task<()>)>("device-sample-age", cx, |_, cx| {
            let task = cx.spawn(async move |this, cx| {
                let interval = Duration::from_secs(1);
                loop {
                    cx.background_executor().timer(interval).await;
                    if this
                        .update(cx, |state, cx| {
                            if state.0.get().elapsed() >= interval {
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
            (Cell::new(Instant::now()), task)
        });
    clock.read(cx).0.set(Instant::now());
}

fn current(main: &View, to: &Recipient, slot: Option<PeerSlot<'_>>) -> Option<String> {
    if !can_copy(main) {
        return None;
    }
    let role = match to {
        Recipient::Primary(epoch) if *epoch == main.session && main.peer.is_some() => Role::Primary,
        Recipient::Phone(epoch)
            if *epoch == main.phone.session && main.phone.active && main.phone.peer.is_some() =>
        {
            Role::Phone
        }
        Recipient::Extra(..) | Recipient::SecondaryPc(..) => {
            let (view, channel, revision) = slot?;
            if to.file_session(channel, revision) != Some(view.session)
                || view.peer.is_none()
                || !can_copy(view)
                || (view.tablet
                    && (matches!(to, Recipient::SecondaryPc(..))
                        || !main.tablet_connected
                        || !main.tablet_active
                        || main.peer.is_none()))
            {
                return None;
            }
            Role::Extra(view)
        }
        _ => return None,
    };
    Some(inspect(main, role, matches!(to, Recipient::SecondaryPc(..))).summary())
}

pub(super) fn inspector(
    app: &Desktop,
    role: Role,
    to: &Recipient,
    expanded: &Entity<Option<Recipient>>,
    dark: bool,
    cx: &Context<Desktop>,
) -> (Button, Option<Div>) {
    let selected = expanded.read(cx).as_ref().is_some_and(|r| r.matches(to));
    let id = to.role();
    let choice = expanded.clone();
    let target = to.clone();
    let toggle = button((id, 10usize), if selected { "收起" } else { "诊断" })
        .ghost()
        .disabled(cx.has_active_drag())
        .on_click(cx.listener(move |_, _, _, cx| {
            if cx.has_active_drag() {
                return;
            }
            choice.update(cx, |current, _| {
                *current = (!selected).then(|| target.clone())
            });
            cx.notify();
        }));
    if !selected {
        return (toggle, None);
    }
    let report = inspect(&app.state, role, matches!(to, Recipient::SecondaryPc(..)));
    let target = to.clone();
    let choice = expanded.clone();
    let copy = button((id, 11usize), "复制诊断摘要")
        .disabled(
            cx.has_active_drag()
                || !can_copy(&app.state)
                || matches!(role, Role::Extra(peer) if !can_copy(peer)),
        )
        .on_click(cx.listener(move |app, _, window, cx| {
            if !window.is_window_active()
                || cx.has_active_drag()
                || app.page != Page::Devices
                || !choice.read(cx).as_ref().is_some_and(|r| r.matches(&target))
            {
                return;
            }
            let worker = target.worker(app);
            let peer = worker.map(Runtime::snapshot);
            let slot = peer
                .as_ref()
                .zip(worker)
                .map(|(v, r)| (v, &r.updates, app.pc_revision));
            if let Some(summary) = current(&app.runtime.snapshot(), &target, slot) {
                cx.write_to_clipboard(ClipboardItem::new_string(summary));
                app.message = tr("已复制诊断摘要").into();
            } else {
                app.message = tr("连接已改变，请重新操作").into();
            }
            cx.notify();
        }));
    (toggle, Some(report.panel(dark, copy)))
}

#[cfg(test)]
mod tests {
    use super::{
        Arc, Device, Duration, Input, Instant, Mode, Recipient, Role, Stats, View, current,
        inspect, sample_hint,
    };

    fn connected(rtt: u64) -> View {
        let mut v = View {
            session: 42,
            peer: Some("sensitive-name".into()),
            identity: "sensitive-id".into(),
            files: "sensitive-path".into(),
            clipboard: "sensitive-clipboard".into(),
            stats: Stats {
                sampled_at: Some(Instant::now()),
                rtt_ms: Some(rtt),
                ..Default::default()
            },
            ..Default::default()
        };
        let p = Arc::make_mut(&mut v.settings);
        p.send_files = true;
        p.receive_files = true;
        p.mouse = true;
        p.keyboard = true;
        p.drive = true;
        v
    }

    #[test]
    fn each_row_uses_its_own_sample_and_only_explicit_input_reports() {
        let mut main = connected(5);
        main.controls.can_take = true;
        main.controls.helper_ready = true;
        let first = inspect(&main, Role::Primary, false);
        assert_eq!(first.input, Some((Input::Both, Input::Unknown)));
        assert_eq!(first.files, [true, true]);
        assert!(first.summary().contains("RTT (ms): 5"));
        let mut extra = connected(120);
        extra.controls.reported_input = Input::Mouse;
        let companion = inspect(&main, Role::Extra(&extra), false);
        assert_eq!(companion.input, Some((Input::Both, Input::Mouse)));
        assert_eq!(companion.files, [true, false]);
        assert!(companion.summary().contains("RTT (ms): 120"));
        let computer = inspect(&main, Role::Extra(&extra), true);
        assert_eq!(computer.device, Device::FileComputer);
        assert!(computer.input.is_none());
        assert_eq!(computer.files, [true, false]);
        let phone = inspect(&main, Role::Phone, false);
        assert!(phone.input.is_none());
        assert!(phone.readings().is_none());
        assert!(phone.summary().contains("No network sample"));
        assert!(!phone.summary().contains("RTT"));
        main.phone.stats = Stats {
            sampled_at: Some(Instant::now() - Duration::from_secs(11)),
            rtt_ms: Some(83),
            ..Default::default()
        };
        let phone = inspect(&main, Role::Phone, false);
        assert!(phone.age().unwrap() >= 11);
        assert!(phone.summary().contains("RTT (ms): 83"));
        assert!(!phone.summary().contains("queue"));
        assert!(!phone.readings().unwrap().contains("/64"));
        for r in [
            inspect(&main, Role::Primary, false),
            inspect(&main, Role::Extra(&extra), true),
            phone,
        ] {
            assert!(!r.summary().contains("sensitive"));
        }
    }

    #[test]
    fn old_or_missing_samples_do_not_claim_current_congestion() {
        let mut main = connected(5);
        main.stats.pressure = 2;
        main.stats.input_peak = 32;
        main.stats.jitter_ms = Some(7);
        let live = inspect(&main, Role::Primary, false);
        let readings = live.readings().unwrap();
        assert!(readings.contains("7 ms") && readings.contains("32/64"));
        assert!(sample_hint(live.stats).unwrap().contains("本机键鼠队列"));
        assert!(live.summary().contains("local queue peak: 32/64"));
        main.stats.input_peak = 0;
        assert_eq!(sample_hint(&main.stats), Some("传输仍在限速"));
        main.stats.heartbeat_pressure = 2;
        assert!(sample_hint(&main.stats).unwrap().contains("心跳"));
        main.stats.sampled_at = Some(Instant::now() - Duration::from_secs(9));
        let stale = inspect(&main, Role::Primary, false);
        assert!(sample_hint(stale.stats).unwrap().contains("上次读数"));
        assert!(stale.summary().contains("(stale)"));
        main.stats.sampled_at = None;
        assert!(sample_hint(&main.stats).is_none());
    }

    #[test]
    fn tablet_caps_local_file_access_and_does_not_infer_legacy_keyboard_access() {
        let mut main = connected(5);
        let mut peer = connected(120);
        peer.tablet = true;
        peer.tablet_ready = true;
        peer.tablet_keyboard = true;
        peer.tablet_reason = "ready".into();
        peer.controls.reported_input = Input::Both;
        let p = Arc::make_mut(&mut main.settings);
        p.tablet_sharing.send_files = false;
        p.tablet_sharing.receive_files = true;
        let reported = |tablet: &View| inspect(&main, Role::Extra(tablet), false).input.unwrap().1;
        assert_eq!(reported(&peer), Input::Unknown);
        peer.tablet_keyboard_reported = true;
        assert_eq!(reported(&peer), Input::Both);
        peer.tablet_keyboard = false;
        assert_eq!(reported(&peer), Input::Mouse);
        peer.tablet_ready = false;
        peer.tablet_reason = "accessibility".into();
        assert_eq!(reported(&peer), Input::Unavailable);
        peer.tablet_reason = "sensitive-remote-detail".into();
        let tablet = inspect(&main, Role::Extra(&peer), false);
        assert_eq!(tablet.files, [false, true]);
        assert_eq!(tablet.input.unwrap().1, Input::Unknown);
        assert!(!tablet.summary().contains("sensitive"));
        Arc::make_mut(&mut main.settings).receive_files = false;
        assert_eq!(inspect(&main, Role::Extra(&peer), false).files, [false; 2]);
    }

    #[test]
    fn copying_is_bound_to_the_visible_session_worker_and_position() {
        let mut main = connected(5);
        let mut peer = connected(120);
        let channel = flume::bounded(1).1;
        let target = Recipient::Extra(42, channel.clone(), 7);
        let slot = Some((&peer, &channel, 7));
        let summary = current(&main, &target, slot).unwrap();
        assert!(summary.contains("RTT (ms): 120") && !summary.contains("sensitive"));
        assert!(current(&main, &target, Some((&peer, &flume::bounded(1).1, 7))).is_none());
        assert!(current(&main, &target, Some((&peer, &channel, 8))).is_none());
        let second = Recipient::SecondaryPc(42, channel.clone(), 7);
        assert!(!target.matches(&second));
        assert!(!current(&main, &second, slot).unwrap().contains("Input"));
        assert!(current(&main, &Recipient::Group(vec![target.clone()]), slot).is_none());
        main.alternate_input = true;
        assert!(current(&main, &target, slot).is_none());
        main.alternate_input = false;
        main.presentation_until = Some(Instant::now());
        assert!(current(&main, &target, slot).is_none());
        main.presentation_until = None;
        peer.mode = Mode::Driving;
        assert!(current(&main, &target, Some((&peer, &channel, 7))).is_none());
        peer.mode = Mode::Home;
        peer.tablet = true;
        let slot = Some((&peer, &channel, 7));
        assert!(current(&main, &target, slot).is_none());
        main.tablet_active = true;
        main.tablet_connected = true;
        assert!(current(&main, &target, slot).is_some());
        assert!(current(&main, &second, slot).is_none());
        peer.session += 1;
        assert!(current(&main, &target, Some((&peer, &channel, 7))).is_none());
    }

    #[test]
    fn reconnect_and_loss_of_local_control_block_a_stale_copy() {
        let mut main = connected(5);
        let pc = Recipient::Primary(main.session);
        main.phone.active = true;
        main.phone.peer = Some("sensitive-phone".into());
        main.phone.session = 20;
        let phone = Recipient::Phone(20);
        assert!(current(&main, &pc, None).is_some());
        assert!(current(&main, &phone, None).is_some());
        main.mode = Mode::Driven;
        assert!(current(&main, &pc, None).is_none());
        assert!(current(&main, &phone, None).is_none());
        main.mode = Mode::Home;
        main.peer = None;
        assert!(current(&main, &pc, None).is_none());
        assert!(current(&main, &phone, None).is_some());
        main.peer = Some("new".into());
        main.session += 1;
        main.phone.session += 1;
        assert!(current(&main, &pc, None).is_none());
        assert!(current(&main, &phone, None).is_none());
    }
}
