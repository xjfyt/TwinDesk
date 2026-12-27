mod assessment;
#[cfg(windows)]
mod modifiers;

use super::*;
use crate::i18n::tr;
use assessment::Assessment;
use twindesk_runtime::{View, transfer_size};
use twindesk_session::link::{MotionGaps, Stats};

const SAMPLE_LIFETIME: Duration = Duration::from_secs(5);

pub(super) fn fresh(s: &Stats) -> bool {
    s.sampled_at
        .is_some_and(|at| at.elapsed() < SAMPLE_LIFETIME)
}

// A busy session may skip UI samples. Redraw once at expiry even if there
// are no further events. A newer sample replaces the previous window task.
pub(super) fn refresh_on_expiry(s: &Stats, window: &mut Window, cx: &mut Context<Desktop>) {
    let Some(at) = s.sampled_at.filter(|_| window.is_window_active()) else {
        return;
    };
    let deadline = at + SAMPLE_LIFETIME;
    if deadline <= Instant::now() {
        return;
    }
    let expiry = window.use_keyed_state::<Option<(Instant, Task<()>)>>(
        "primary-sample-expiry",
        cx,
        |_, _| None,
    );
    if expiry
        .read(cx)
        .as_ref()
        .is_some_and(|(last, _)| *last == at)
    {
        return;
    }
    expiry.update(cx, |value, cx| {
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(deadline.saturating_duration_since(Instant::now()))
                .await;
            let _ = this.update(cx, |_, cx| cx.notify());
        });
        *value = Some((at, task));
    });
}

pub(super) fn sample_hint(s: &Stats) -> Option<&'static str> {
    match Assessment::signal(s)? {
        Assessment::Sampling => None,
        Assessment::Stale => Some(Assessment::Stale.guidance().1),
        signal => Some(signal.guidance().0),
    }
}

pub(super) fn sample_summary(s: &Stats, include_input: bool) -> String {
    let Some(at) = s.sampled_at else {
        return "\nNo network sample".into();
    };
    let age = at.elapsed();
    let state = if age >= SAMPLE_LIFETIME {
        "stale"
    } else {
        "recent"
    };
    let ms = |value: Option<u64>| value.map_or_else(|| "-".to_owned(), |n| n.to_string());
    let mut text = format!(
        concat!(
            "\nSample age (s): {} ({}) · RTT (ms): {} · tx/rx (B/s): {}/{}",
            "\nPressure: {} · jitter (ms): {} · oldest pending (ms): {} · limited (s): {}"
        ),
        age.as_secs(),
        state,
        ms(s.rtt_ms),
        s.tx_bps,
        s.rx_bps,
        s.pressure,
        ms(s.jitter_ms),
        ms(s.pending_ms),
        s.pressure_secs,
    );
    if include_input {
        text.push_str(&format!(
            "\nObserved pressure, heartbeat/queue: {}/{} · local queue peak: {}/64",
            s.heartbeat_pressure,
            s.input_pressure(),
            s.input_peak
        ));
    } else {
        text.push_str(&format!("\nHeartbeat pressure: {}", s.heartbeat_pressure));
    }
    text
}

pub(super) fn can_copy(v: &View) -> bool {
    v.mode == Mode::Home
        && !v.alternate_input
        && !v.controls.direct.exclusive()
        && !v.professional.busy
        && v.code.is_none()
        && v.presentation_until.is_none()
}

fn primary_summary(rendered: (u64, bool), shown: &View, live: &View) -> Option<String> {
    // A disconnect clears the peer without advancing the session counter.
    [shown, live]
        .into_iter()
        .all(|v| can_copy(v) && (v.session, v.peer.is_some()) == rendered)
        .then(|| assessment::summary(live))
}

fn motion_gaps(gaps: MotionGaps) -> String {
    if gaps.count == 0 {
        return "—".into();
    }
    if gaps.count < 20 {
        return format!("— / — / {} ms · n={}", gaps.max_ms, gaps.count);
    }
    format!(
        "{} / {} / {} ms · n={}",
        gaps.p95_ms, gaps.p99_ms, gaps.max_ms, gaps.count
    )
}

#[cfg(target_os = "macos")]
const ACCESSIBILITY: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
#[cfg(target_os = "macos")]
const MONITORING: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent";

#[cfg(target_os = "macos")]
pub(super) fn input_warning(reason: &'static str, access: &crate::permissions::Access) -> Div {
    let target = if !access.accessibility {
        ACCESSIBILITY
    } else {
        MONITORING
    };
    row(reason)
        .bg(rgba(0xe8a10c27))
        .rounded(px(10.))
        .px(px(14.))
        .child(system_settings("input-settings", target))
}

fn indicator(dark: bool, diagnosis: Assessment) -> Rgba {
    match diagnosis {
        Assessment::Normal => good(dark),
        Assessment::Sampling | Assessment::Offline | Assessment::Pairing | Assessment::Stale => {
            muted(dark)
        }
        Assessment::Congested => rgb(if dark { 0xff6961 } else { 0xff3b30 }),
        _ => rgb(0xe8a10c),
    }
}

pub(super) fn network_status(dark: bool, stats: &Stats) -> Div {
    let (title, color) = if let Some(active) = Assessment::signal(stats) {
        (active.guidance().0, indicator(dark, active))
    } else if stats.rtt_ms.is_none() {
        ("等待有效的心跳样本", muted(dark))
    } else {
        ("当前未限速", good(dark))
    };
    let mut label = div().v_flex().flex_1().min_w_0().child(tr(title));
    if fresh(stats)
        && let Some(ms) = stats.rtt_ms
    {
        let timing = if let Some(jitter) = stats.jitter_ms {
            format!("RTT {ms} ms · {} {jitter} ms", tr("心跳抖动"))
        } else {
            format!("RTT {ms} ms")
        };
        label = label.child(hint(dark, timing));
    }
    line().child(dot(color, 7.)).child(label)
}

fn live_metrics(dark: bool, stats: &Stats) -> Div {
    let delay = |sample: Option<u64>| sample.map_or_else(|| "—".into(), |ms| format!("{ms} ms"));
    let values = [
        ("往返延迟", delay(stats.rtt_ms)),
        ("心跳抖动", delay(stats.jitter_ms)),
        ("未回心跳等待", delay(stats.pending_ms)),
        ("累计受限时间", format!("{} s", stats.pressure_secs)),
    ];
    line().children(values.into_iter().map(|(label, value)| {
        div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .child(hint(dark, label))
            .child(div().font_weight(FontWeight::MEDIUM).child(value))
    }))
}

fn status(dark: bool, ok: bool, yes: &'static str, no: &'static str) -> Div {
    div()
        .h_flex()
        .gap(px(7.))
        .child(dot(if ok { good(dark) } else { rgb(0xe8a10c) }, 7.))
        .child(tr(if ok { yes } else { no }))
}

#[cfg(any(target_os = "macos", windows))]
fn system_settings(id: &'static str, url: &'static str) -> Button {
    button(id, "打开设置").on_click(move |_, _, cx| cx.open_url(url))
}

impl Desktop {
    pub(super) fn diagnostics(
        &self,
        dark: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Sections {
        let v = &self.state;
        let english = v.settings.language == 1;
        let mut body = Vec::new();
        if !v.settings.setup_complete {
            let help = if english {
                "Check local access, then open TwinDesk on the other computer on this network. Select it under Connection and confirm the same six digits on both screens."
            } else {
                "先检查这台电脑的权限，再在同一网络的另一台电脑打开 TwinDesk。进入「连接」选择对方，核对两块屏幕上的六位数字后分别确认。"
            };
            body.push((
                "首次使用",
                card(dark)
                    .child(self.language_picker(dark, cx))
                    .child(divider(dark))
                    .child(hint(dark, help).pt(px(10.)))
                    .child(
                        line().justify_end().child(
                            primary("start-pairing", "开始连接")
                                .disabled(self.saving || v.port == 0)
                                .on_click(cx.listener(|app, _, _, cx| {
                                    app.save(|p| p.setup_complete = true, cx);
                                    app.navigate(Page::Connection, cx);
                                })),
                        ),
                    ),
            ));
        }
        let rendered = (v.session, v.peer.is_some());
        let diagnosis = Assessment::check(v);
        let (title, advice) = diagnosis.guidance();
        let observation = line()
            .child(dot(indicator(dark, diagnosis), 8.))
            .child(details(dark, title, advice))
            .when(
                v.settings.setup_complete && v.port != 0 && v.peer.is_none(),
                |line| {
                    line.child(button("diagnose-connect", "连接").on_click(cx.listener(
                        |app, _, _, cx| {
                            app.navigate(Page::Connection, cx);
                        },
                    )))
                },
            );
        body.push((
            "主连接快照",
            rows(
                dark,
                std::iter::once(observation)
                    .chain(
                        (v.peer.is_some() && v.stats.sampled_at.is_some())
                            .then(|| live_metrics(dark, &v.stats)),
                    )
                    .chain([line()
                        .child(
                            hint(
                                dark,
                                "摘要仅含版本、系统、状态和指标，复制后可能随剪贴板同步。",
                            )
                            .min_w_0()
                            .flex_1(),
                        )
                        .child(
                            button("copy-summary", "复制诊断摘要")
                                .disabled(!can_copy(v) || cx.has_active_drag())
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    if app.page != Page::Diagnostics
                                        || !window.is_window_active()
                                        || cx.has_active_drag()
                                    {
                                        return;
                                    }
                                    if let Some(text) = primary_summary(
                                        rendered,
                                        &app.state,
                                        &app.runtime.snapshot(),
                                    ) {
                                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                                        app.message = tr("已复制诊断摘要").into();
                                    } else {
                                        app.message = tr("连接已改变，请重新操作").into();
                                    }
                                    cx.notify();
                                })),
                        )]),
            ),
        ));
        let access = &self.access;
        let mut checks = card(dark).child(
            row("原生助手")
                .child(if access.busy {
                    div().child("…")
                } else {
                    status(dark, access.helper, "已安装", "未安装")
                })
                .child(
                    button("recheck", "刷新")
                        .disabled(access.busy)
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.refresh_access(cx);
                            app.submit(Command::Refresh, cx);
                            #[cfg(windows)]
                            app.submit(Command::Professional(ProOperation::Refresh), cx);
                        })),
                ),
        );
        #[cfg(target_os = "macos")]
        {
            for (name, allowed, url) in [
                ("辅助功能", access.accessibility, ACCESSIBILITY),
                ("输入监控", access.input_monitoring, MONITORING),
            ] {
                checks = checks.child(divider(dark)).child(
                    row(name)
                        .when(!access.busy, |line| {
                            line.child(status(dark, allowed, "已允许", "未授权"))
                        })
                        .child(system_settings(name, url)),
                );
            }
            checks = checks.child(hint(dark, if english {
                "Allow TwinDesk and any listed helper. If a switch is on but access is denied after an update, remove the old TwinDesk entry for that permission, add the current app from Applications, then quit and reopen TwinDesk."
            } else {
                "请允许 TwinDesk 和系统列出的助手。若更新后开关已打开但这里仍显示未授权，请仅在对应权限中移除旧 TwinDesk 条目，重新添加「应用程序」中的当前版本，再从菜单栏退出并重开。"
            }).pb(px(10.)));
        }
        #[cfg(windows)]
        {
            checks = checks
                .child(divider(dark))
                .child(
                    row(if english { "Process" } else { "运行身份" }).child(if access.busy {
                        "…"
                    } else if access.elevated {
                        if english {
                            "Administrator · restart as a regular user"
                        } else {
                            "已提权 · 请以普通用户重开"
                        }
                    } else if english {
                        "Standard user"
                    } else {
                        "普通用户"
                    }),
                )
                .child(divider(dark))
                .child(
                    row("登录与 UAC 服务")
                        .child(status(
                            dark,
                            v.professional.active && !v.professional.busy,
                            "已开启",
                            if v.professional.busy {
                                "正在检查"
                            } else if !v.professional.available {
                                "状态未知"
                            } else if v.professional.enabled {
                                "已安装，未运行"
                            } else {
                                "已关闭"
                            },
                        ))
                        .child(
                            button("sign-in", "设置").on_click(cx.listener(|app, _, _, cx| {
                                app.navigate(Page::Professional, cx);
                            })),
                        ),
                )
                .child(divider(dark))
                .child(row("本机键鼠通道").child(tr(input_path(v))))
                .when_some(v.controls.service_failure, |el, reason| {
                    el.child(hint(dark, reason).pb(px(10.)))
                })
                .child(divider(dark))
                .child(
                    row(if english { "Firewall" } else { "防火墙" })
                        .child(system_settings("firewall", "windowsdefender://network")),
                );
        }
        #[cfg(target_os = "linux")]
        {
            checks = checks.child(hint(dark, if english {
                "For keyboard and mouse sharing, use an X11 session. Wayland support depends on the desktop and input permissions. File transfers work independently."
            } else {
                "键鼠共享建议使用 X11 会话。Wayland 下取决于桌面环境和输入设备权限。文件传输可独立使用。"
            }).pb(px(12.)));
        }
        body.push(("系统权限", checks));
        #[cfg(windows)]
        body.push((
            "修饰键",
            card(dark).child(modifiers::panel(v, dark, _window, cx)),
        ));
        let ips = v
            .addresses
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" · ");
        let mut network = card(dark)
            .child(
                row("本机地址").child(div().min_w_0().child(if ips.is_empty() {
                    "—".to_owned()
                } else {
                    ips
                })),
            )
            .child(divider(dark))
            .child(row(format!("TCP  {}", v.port)).child(status(
                dark,
                v.port != 0,
                "正在监听",
                "未就绪",
            )))
            .child(divider(dark))
            .child(
                row("附近的设备").child(v.nearby.len().to_string()).child(
                    button("refresh-network", "刷新")
                        .on_click(cx.listener(|app, _, _, cx| app.submit(Command::Refresh, cx))),
                ),
            )
            .child(divider(dark))
            .child(self.toggle("自动重新连接", flag!(auto_reconnect), cx));
        if let Some(error) = &v.discovery_error {
            network = network.child(note(error.clone(), true).mb(px(12.)));
        }
        #[cfg(windows)]
        if let Some(process) = process_metrics(dark, _window, cx) {
            body.push(("桌面进程", process));
        }
        let mut metrics = card(dark);
        if v.peer.is_none() {
            metrics = metrics.child(row("连接后显示"));
        } else if v.stats.sampled_at.is_none() {
            metrics = metrics.child(row("等待采样"));
        } else {
            if !fresh(&v.stats) {
                metrics = metrics.child(hint(dark, Assessment::Stale.guidance().1));
            }
            metrics = metrics.child(row("当前连接").child(i18n::transport(&v.transport)));
            let s = &v.stats;
            let fallback = if english {
                " (fallback)"
            } else {
                "（已回退）"
            };
            let input = if s.input_udp { "tdv2 / UDP" } else { "WSS" };
            for (key, value) in [
                (
                    if english {
                        "Input transport"
                    } else {
                        "键鼠网络传输"
                    },
                    format!("{input}{}", if s.input_fallback { fallback } else { "" }),
                ),
                (
                    if english {
                        "Last file path"
                    } else {
                        "最近文件通道"
                    },
                    format!(
                        "{}{}",
                        s.file_channel.unwrap_or("—"),
                        if s.file_fallback { fallback } else { "" }
                    ),
                ),
                (
                    "近 60 秒往返延迟 P50 / P95",
                    match (s.rtt_p50_ms, s.rtt_p95_ms) {
                        (Some(median), Some(p95)) => {
                            format!("{median} / {p95} ms · n={}", s.rtt_samples)
                        }
                        _ => "—".to_string(),
                    },
                ),
                (
                    "键鼠 UDP 往返 P50 / P95",
                    match (s.udp_p50_ms, s.udp_p95_ms) {
                        (Some(median), Some(p95)) => {
                            format!("{median} / {p95} ms · n={}", s.udp_samples)
                        }
                        _ => "—".to_string(),
                    },
                ),
                ("鼠标发出间隔 P95 / P99 / 最大", motion_gaps(s.motion_out)),
                ("鼠标接收间隔 P95 / P99 / 最大", motion_gaps(s.motion_in)),
                ("本机累计合并的鼠标移动", s.moves_merged.to_string()),
                (
                    "键鼠队列峰值 · 采样时 / 近 60 秒",
                    format!("{}/64 · {}/64", s.input_peak, s.input_peak_60s),
                ),
                ("发送速率", format!("{}/s", transfer_size(s.tx_bps))),
                ("接收速率", format!("{}/s", transfer_size(s.rx_bps))),
                ("累计发送", transfer_size(s.tx_bytes)),
                ("累计接收", transfer_size(s.rx_bytes)),
            ] {
                metrics = metrics.child(divider(dark)).child(row(key).child(value));
            }
            metrics = metrics.child(hint(dark, "连续移动鼠标时对比两端。统计近 60 秒各方向最近 512 次移动间隔，忽略至少 250 毫秒的停顿。少于 20 次仅显示最大值。间隔包含操作节奏，不代表端到端延迟。"));
        }
        body.push(("网络", network));
        body.push(("连接诊断", metrics));
        body
    }
}

#[cfg(windows)]
fn process_metrics(dark: bool, window: &mut Window, cx: &mut Context<Desktop>) -> Option<Div> {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::{
            ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{GetCurrentProcess, GetProcessTimes},
        },
    };
    // Collect only while this page is in the foreground. Cache the readings
    // across redraws and report CPU as a percentage of one logical core.
    struct Sample {
        at: Instant,
        ticks: u64,
        cpu: String,
        memory: usize,
        peak: usize,
    }
    if !window.is_window_active() {
        return None;
    }
    let cache = window.use_keyed_state("process-sample", cx, |_, _| None::<Sample>);
    if cache
        .read(cx)
        .as_ref()
        .is_none_or(|s| s.at.elapsed() >= Duration::from_secs(1))
    {
        let (mut created, mut end, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let mut mem = PROCESS_MEMORY_COUNTERS::default();
        let at = Instant::now();
        // SAFETY: pseudo-handle for this process only, fixed-size output buffers.
        unsafe {
            let handle = GetCurrentProcess();
            if GetProcessTimes(handle, &mut created, &mut end, &mut kernel, &mut user) == 0
                || K32GetProcessMemoryInfo(
                    handle,
                    &mut mem,
                    size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                ) == 0
            {
                return None;
            }
        }
        let ticks = |v: FILETIME| (u64::from(v.dwHighDateTime) << 32) | u64::from(v.dwLowDateTime);
        let ticks = ticks(kernel) + ticks(user);
        let cpu = cache.read(cx).as_ref().map_or_else(
            || "—".to_string(),
            |s| {
                let rate = ticks.saturating_sub(s.ticks) as f64
                    / (at.duration_since(s.at).as_secs_f64() * 100_000.);
                format!("{rate:.1}%")
            },
        );
        cache.update(cx, |s, _| {
            *s = Some(Sample {
                at,
                ticks,
                cpu,
                memory: mem.WorkingSetSize,
                peak: mem.PeakWorkingSetSize,
            })
        });
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1010))
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.page == Page::Diagnostics {
                    cx.notify();
                }
            });
        })
        .detach();
    }
    let s = cache.read(cx).as_ref()?;
    Some(rows(
        dark,
        [
            row("CPU（单核为 100%）").child(s.cpu.clone()),
            row("当前工作集").child(transfer_size(s.memory as u64)),
            row("峰值工作集").child(transfer_size(s.peak as u64)),
        ],
    ))
}

#[cfg(test)]
mod tests {
    use super::{Instant, Mode, View, primary_summary};

    #[test]
    fn copy_rechecks_session_and_control_then_uses_live_values() {
        let mut shown = View::default();
        let mut live = View::default();
        assert!(primary_summary((0, false), &shown, &live).is_some());
        shown.peer = Some("shown".into());
        live.peer = Some("live".into());
        live.stats.sampled_at = Some(Instant::now());
        live.stats.rtt_ms = Some(73);
        let rendered = (shown.session, true);
        assert!(
            primary_summary(rendered, &shown, &live)
                .unwrap()
                .contains("RTT (ms): 73")
        );
        assert!(primary_summary((shown.session, false), &shown, &live).is_none());
        shown.mode = Mode::Driven;
        assert!(primary_summary(rendered, &shown, &live).is_none());
        shown.mode = Mode::Home;
        live.presentation_until = Some(Instant::now());
        assert!(primary_summary(rendered, &shown, &live).is_none());
        live.presentation_until = None;
        live.peer = None;
        assert!(primary_summary(rendered, &shown, &live).is_none());
        live.peer = Some("new".into());
        live.session += 1;
        assert!(primary_summary(rendered, &shown, &live).is_none());
    }
}
