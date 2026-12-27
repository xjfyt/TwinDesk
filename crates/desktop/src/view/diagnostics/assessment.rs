//! Local observations, not a bandwidth test. Never infer packet loss or
//! end-to-end input lag from the authenticated WSS heartbeat.
use twindesk_runtime::View;
use twindesk_session::link::Stats;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Assessment {
    ListenerPending,
    DiscoveryFailed,
    Pairing,
    Offline,
    Fluctuating,
    Congested,
    InputBacklog,
    MixedPressure,
    Recovering,
    Stale,
    InputQueue,
    InputSpikes,
    HighLatency,
    Spikes,
    InputFallback,
    FileFallback,
    Sampling,
    Normal,
}

impl Assessment {
    pub(super) fn signal(s: &Stats) -> Option<Self> {
        if s.sampled_at.is_none() {
            return Some(Self::Sampling);
        }
        if !super::fresh(s) {
            return Some(Self::Stale);
        }
        if s.pressure == 0 {
            return None;
        }
        // The limiter waits for several healthy replies. During recovery its
        // held level can exceed both observations in the latest interval.
        let queue = s.input_pressure();
        let beat = s.heartbeat_pressure;
        Some(if s.pressure > beat.max(queue) {
            Self::Recovering
        } else if queue != 0 && beat != 0 {
            Self::MixedPressure
        } else if queue != 0 {
            Self::InputBacklog
        } else if beat >= 2 {
            Self::Congested
        } else {
            Self::Fluctuating
        })
    }

    pub(super) fn check(view: &View) -> Self {
        if view.peer.is_none() {
            return if view.port == 0 {
                Self::ListenerPending
            } else if view.code.is_some() {
                Self::Pairing
            } else if view.discovery_error.is_some() {
                Self::DiscoveryFailed
            } else {
                Self::Offline
            };
        }

        let s = &view.stats;
        // The transport already decides when to slow down and recover. Older
        // minute-wide peaks should never hide the current scheduling state.
        if let Some(active) = Self::signal(s) {
            return active;
        }
        if s.input_peak_60s >= 48 {
            return Self::InputQueue;
        }
        // At fewer than 20 samples nearest-rank P95 is just the maximum.
        if s.input_udp
            && s.udp_samples >= 20
            && let (Some(median), Some(high)) = (s.udp_p50_ms, s.udp_p95_ms)
            && high >= median.saturating_add(50)
        {
            return Self::InputSpikes;
        }
        if s.rtt_ms.is_some()
            && let Some(typical) = s.rtt_p50_ms
        {
            if s.rtt_samples >= 5 && typical >= 80 {
                return Self::HighLatency;
            }
            if s.rtt_samples >= 20
                && s.rtt_p95_ms
                    .is_some_and(|p| p >= typical.saturating_add(50))
            {
                return Self::Spikes;
            }
        }
        if s.input_fallback {
            Self::InputFallback
        } else if s.file_fallback {
            Self::FileFallback
        } else if s.rtt_ms.is_none() || s.rtt_samples < 5 {
            Self::Sampling
        } else {
            Self::Normal
        }
    }

    pub(super) fn guidance(self) -> (&'static str, &'static str) {
        match self {
            Self::ListenerPending => (
                "本机监听尚未就绪",
                "若持续未就绪，请检查是否已有 TwinDesk 正在运行。",
            ),
            Self::DiscoveryFailed => (
                "附近设备发现失败",
                "可在「连接」中手动输入对方地址。检查两台设备是否在同一局域网。",
            ),
            Self::Pairing => ("等待配对确认", "请在「连接」中核对两端的六位数字。"),
            Self::Offline => ("主设备未连接", "连接后会自动采集延迟、键鼠队列和传输速率。"),
            Self::Fluctuating => (
                "心跳响应波动 · 优先保障键鼠",
                "文件和文件夹传输会适当降速，连接稳定后自动逐步提速。",
            ),
            Self::Congested => (
                "心跳响应较慢 · 优先保障键鼠",
                "文件和文件夹传输已降速。若心跳持续延迟，可暂停大文件发送再观察。",
            ),
            Self::InputBacklog => (
                "本机键鼠队列积压 · 传输降速",
                "请观察键鼠队列峰值。队列积压时会优先处理键鼠输入。",
            ),
            Self::MixedPressure => (
                "心跳延迟且本机键鼠排队 · 传输降速",
                "可暂停大文件发送，对比心跳延迟和键鼠队列峰值。",
            ),
            Self::Recovering => ("传输仍在限速", "等待更多心跳回复，确认负载缓解后逐步提速。"),
            Self::Stale => ("等待新采样", "网络采样暂未更新，显示的是上次读数。"),
            Self::InputQueue => (
                "键鼠队列曾接近满载",
                "近一分钟内本机队列曾达到 75%。可暂停大文件发送，观察一分钟后峰值是否下降。",
            ),
            Self::InputSpikes => (
                "键鼠 UDP 延迟波动较大",
                "指针可能时停时跳。试用有线网络，拖动窗口时对比两端的键鼠 UDP 延迟。",
            ),
            Self::HighLatency => (
                "心跳延迟偏高",
                "往返延迟中位数达到 80 毫秒。试用有线网络，或暂停大流量任务后对比。",
            ),
            Self::Spikes => (
                "心跳延迟波动较大",
                "P95 比中位数高至少 50 毫秒。请对比空闲和传输期间的延迟。",
            ),
            Self::InputFallback => (
                "键鼠已回退到 WSS",
                "键鼠仍可通过加密连接发送。如有卡顿，请检查局域网是否允许 UDP 通信。",
            ),
            Self::FileFallback => (
                "最近一次文件传输使用了备用通道",
                "传输仍可继续。若速度较慢，请确认两端版本及本地网络访问权限。",
            ),
            Self::Sampling => (
                "等待有效的心跳样本",
                "收集到至少 5 次近期心跳回复后评估延迟。",
            ),
            Self::Normal => (
                "暂未检测到明显拥堵",
                "心跳延迟反映连接的往返时间。键鼠响应还受系统负载和显示延迟影响。",
            ),
        }
    }
}

// Build only on click. Whitelist each value, including static channel names.
// Never append transport strings, logs or status/error messages to this report.
pub(super) fn summary(v: &View) -> String {
    let s = &v.stats;
    let mut text = format!(
        concat!(
            "TwinDesk {} · {} {}\n",
            "Primary: {:?} · TCP ready: {} · discovery error: {} · local address count: {}\n",
            "Helper installed: {} · helper ready: {} · connected: {} · service running: {} · service attached: {}"
        ),
        option_env!("TWINDESK_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
        std::env::consts::OS,
        std::env::consts::ARCH,
        Assessment::check(v),
        v.port != 0,
        v.discovery_error.is_some(),
        v.addresses.len(),
        v.helper_installed,
        v.controls.helper_ready,
        v.peer.is_some(),
        v.professional.active,
        v.via_service,
    );
    if v.peer.is_none() {
        return text;
    }
    text.push_str(&super::sample_summary(s, true));
    if s.sampled_at.is_none() {
        return text;
    }
    let channel = s
        .file_channel
        .filter(|name| matches!(*name, "fx" | "fx2" | "wss"))
        .unwrap_or("-");
    let latency = |ms: Option<u64>| ms.map_or_else(|| "-".to_owned(), |ms| ms.to_string());
    text.push_str(&format!(
        concat!(
            "\nRTT P50/P95 (60s): {}/{} (n={}) · input peak (60s, capacity 64): {}\n",
            "Input UDP RTT P50/P95 (ms): {}/{} (n={}) · moves merged locally: {}\n",
            "Mouse gaps P95/P99/max, out: {} · in: {}\n",
            "UDP: {} · input fallback: {} · file: {} · file fallback: {}"
        ),
        latency(s.rtt_p50_ms),
        latency(s.rtt_p95_ms),
        s.rtt_samples,
        s.input_peak_60s,
        latency(s.udp_p50_ms),
        latency(s.udp_p95_ms),
        s.udp_samples,
        s.moves_merged,
        super::motion_gaps(s.motion_out),
        super::motion_gaps(s.motion_in),
        s.input_udp,
        s.input_fallback,
        channel,
        s.file_fallback
    ));
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn input_spikes_require_an_active_lane_and_enough_samples() {
        let mut v = View {
            peer: Some("peer".into()),
            stats: Stats {
                sampled_at: Some(Instant::now()),
                input_udp: true,
                udp_p50_ms: Some(7),
                udp_p95_ms: Some(90),
                udp_samples: 19,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(Assessment::check(&v), Assessment::Sampling);
        v.stats.udp_samples = 20;
        assert_eq!(Assessment::check(&v), Assessment::InputSpikes);
        assert!(summary(&v).contains("7/90 (n=20)"));
        v.stats.input_udp = false;
        v.stats.input_fallback = true;
        assert_eq!(Assessment::check(&v), Assessment::InputFallback);
    }

    #[test]
    fn requires_fresh_samples_before_classifying_latency() {
        let mut v = View {
            peer: Some("peer".into()),
            stats: Stats {
                sampled_at: Some(Instant::now()),
                rtt_ms: Some(100),
                rtt_p50_ms: Some(80),
                rtt_p95_ms: Some(130),
                rtt_samples: 4,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(Assessment::check(&v), Assessment::Sampling);
        v.stats.rtt_samples = 5;
        assert_eq!(Assessment::check(&v), Assessment::HighLatency);
        v.stats.rtt_p50_ms = Some(7);
        assert_eq!(Assessment::check(&v), Assessment::Normal);
        v.stats.rtt_samples = 20;
        assert_eq!(Assessment::check(&v), Assessment::Spikes);
        v.stats.rtt_ms = None;
        assert_eq!(Assessment::check(&v), Assessment::Sampling);
        v.stats.input_peak_60s = 48;
        assert_eq!(Assessment::check(&v), Assessment::InputQueue);
    }

    #[test]
    fn live_limit_precedes_old_peaks_but_never_overrides_disconnect() {
        let mut view = View {
            port: 1,
            peer: Some("peer".into()),
            stats: Stats {
                sampled_at: Some(Instant::now()),
                input_peak_60s: 63,
                heartbeat_pressure: 2,
                pressure: 2,
                jitter_ms: Some(14),
                pending_ms: Some(1200),
                pressure_secs: 39,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(Assessment::check(&view), Assessment::Congested);
        let report = summary(&view);
        assert!(report.contains(
            "Pressure: 2 · jitter (ms): 14 · oldest pending (ms): 1200 · limited (s): 39"
        ));
        view.stats.pressure = 1;
        view.stats.heartbeat_pressure = 1;
        assert_eq!(Assessment::check(&view), Assessment::Fluctuating);
        view.stats.pressure = 0;
        assert_eq!(Assessment::check(&view), Assessment::InputQueue);
        view.peer = None;
        view.stats.pressure = 2;
        assert_eq!(Assessment::check(&view), Assessment::Offline);
    }

    #[test]
    fn current_evidence_differs_from_held_limits_and_stale_samples() {
        let mut v = View {
            peer: Some("peer".into()),
            stats: Stats {
                sampled_at: Some(Instant::now()),
                input_peak: 32,
                input_peak_60s: 60,
                pressure: 2,
                rtt_ms: Some(4),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(Assessment::check(&v), Assessment::InputBacklog);
        assert!(summary(&v).contains("heartbeat/queue: 0/2"));
        v.stats.heartbeat_pressure = 1;
        assert_eq!(Assessment::check(&v), Assessment::MixedPressure);
        v.stats.input_peak = 0;
        assert_eq!(Assessment::check(&v), Assessment::Recovering);
        v.stats.heartbeat_pressure = 0;
        assert_eq!(Assessment::check(&v), Assessment::Recovering);
        v.stats.sampled_at = Some(Instant::now() - Duration::from_secs(5));
        assert_eq!(Assessment::check(&v), Assessment::Stale);
        assert!(summary(&v).contains("stale"));
        v.stats.sampled_at = None;
        assert_eq!(Assessment::check(&v), Assessment::Sampling);
        assert!(!summary(&v).contains("Pressure:"));
    }

    #[test]
    fn summary_excludes_peer_and_local_data() {
        let v = View {
            name: "private-local".into(),
            identity: "private-key".into(),
            transport: "private-transport".into(),
            peer: Some("private-peer".into()),
            clipboard: "private-content".into(),
            file_clipboard: "private-paste".into(),
            discovery_error: Some("private-error".into()),
            addresses: vec![[192, 0, 2, 1].into()],
            stats: Stats {
                sampled_at: Some(Instant::now()),
                file_channel: Some("private-channel"),
                file_fallback: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let report = summary(&v);
        assert!(report.contains("FileFallback"));
        assert!(report.contains("Mouse gaps P95/P99/max, out: — · in: —"));
        assert!(!report.contains("private-") && !report.contains("192.0.2.1"));
    }
}
