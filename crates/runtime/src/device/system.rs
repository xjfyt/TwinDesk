//! Fixed, unprivileged local probes and IPv4 limited-broadcast Wake-on-LAN.
use super::*;
use std::net::{Ipv4Addr, UdpSocket};

/// Offline snapshot; called only from the desktop background executor.
pub fn probe() -> Status {
    let mut status = power();
    if SUPPORTED
        && let Ok(h) = native::Helper::open(false, false)
        && h.audio(false)
    {
        let deadline = Instant::now() + Duration::from_secs(3);
        while let Ok(event) = h.events.recv_deadline(deadline) {
            if let native::Event::Audio { volume, muted, .. } = event {
                status.volume = volume;
                status.muted = muted;
                break;
            }
        }
    }
    status
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn output(path: &str, args: &[&str]) -> Option<String> {
    let mut cmd = std::process::Command::new(path);
    cmd.args(args);
    query(cmd, Duration::from_secs(2))
}

pub(crate) fn query(mut cmd: std::process::Command, timeout: Duration) -> Option<String> {
    use std::{io::Read, process::Stdio};
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    let result = (|| {
        let pipe = child.stdout.take()?;
        let (tx, rx) = flume::bounded(1);
        thread::Builder::new()
            .name("device-query".into())
            .spawn(move || {
                let mut buf = Vec::new();
                if pipe.take(128 * 1024).read_to_end(&mut buf).is_ok() && buf.len() < 128 * 1024 {
                    let _ = tx.send(buf);
                }
            })
            .ok()?;
        let bytes = rx.recv_deadline(deadline).ok()?;
        loop {
            // The child may already have exited while this thread was waiting
            // to run. Check that before declaring a timeout.
            if let Some(status) = child.try_wait().ok()? {
                return status
                    .success()
                    .then(|| String::from_utf8_lossy(&bytes).into_owned());
            }
            let remaining = deadline.checked_duration_since(Instant::now())?;
            thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    })();
    if result.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[cfg(any(target_os = "macos", test))]
fn pmset(text: &str) -> Status {
    let mut s = Status::default();
    let first = text.lines().next().unwrap_or_default();
    s.plugged = if first.contains("'AC Power'") {
        Some(true)
    } else if first.contains("'Battery Power'") {
        Some(false)
    } else {
        None
    };
    if let Some((prefix, suffix)) = text.lines().find_map(|l| l.split_once('%')) {
        s.battery = prefix
            .split_whitespace()
            .last()
            .and_then(|n| n.parse().ok())
            .filter(|&n| n <= 100);
        s.charging = Some(
            suffix
                .split(';')
                .nth(1)
                .is_some_and(|v| v.trim() == "charging"),
        );
    }
    s
}

#[cfg(target_os = "macos")]
pub(super) fn power() -> Status {
    pmset(&output("/usr/bin/pmset", &["-g", "batt"]).unwrap_or_default())
}

#[cfg(windows)]
pub(super) fn power() -> Status {
    #[repr(C)]
    #[derive(Default)]
    struct Power {
        ac: u8,
        flags: u8,
        percent: u8,
        saver: u8,
        remaining: u32,
        full: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemPowerStatus(power: *mut Power) -> i32;
    }
    let mut p = Power::default();
    let mut s = Status {
        windows: true,
        ..Default::default()
    };
    // SAFETY: `p` has the documented SYSTEM_POWER_STATUS layout and is
    // exclusively borrowed for this synchronous call.
    if unsafe { GetSystemPowerStatus(&mut p) } != 0 {
        s.plugged = (p.ac <= 1).then_some(p.ac == 1);
        s.battery = (p.percent <= 100 && p.flags & 128 == 0).then_some(p.percent);
        s.charging = s.battery.map(|_| p.flags & 8 != 0);
    }
    s
}

#[cfg(not(any(target_os = "macos", windows)))]
pub(super) fn power() -> Status {
    Status::default()
}

fn valid(mac: &[u8; 6]) -> bool {
    mac[0] & 1 == 0 && *mac != [0; 6] && *mac != [2, 0, 0, 0, 0, 0]
}

pub(super) fn addresses(v: &Value) -> Vec<[u8; 6]> {
    let Some(macs) = v.as_array().filter(|a| a.len() <= 8) else {
        return vec![];
    };
    let mut result = Vec::new();
    for item in macs {
        let Some(bytes) = item.as_array().filter(|a| a.len() == 6) else {
            return vec![];
        };
        let mut mac = [0; 6];
        for (out, value) in mac.iter_mut().zip(bytes) {
            let Some(n) = value.as_u64().and_then(|n| u8::try_from(n).ok()) else {
                return vec![];
            };
            *out = n;
        }
        if valid(&mac) && !result.contains(&mac) {
            result.push(mac);
        }
    }
    result
}

#[cfg(any(target_os = "macos", windows, test))]
fn parse_mac(text: &str) -> Option<[u8; 6]> {
    let mut mac = [0; 6];
    let mut parts = text.split([':', '-']);
    for byte in &mut mac {
        let part = parts.next()?;
        if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        *byte = u8::from_str_radix(part, 16).ok()?;
    }
    (parts.next().is_none() && valid(&mac)).then_some(mac)
}

#[cfg(target_os = "macos")]
pub(super) fn adapters() -> Vec<[u8; 6]> {
    let text = output("/sbin/ifconfig", &["-a"]).unwrap_or_default();
    let mut en = false;
    let mut mac = None;
    let mut result = BTreeSet::new();
    for line in text.lines() {
        if !line.starts_with(char::is_whitespace) {
            en = line
                .strip_prefix("en")
                .and_then(|s| s.split_once(':'))
                .is_some_and(|(n, _)| n.parse::<u32>().is_ok());
            mac = None;
        } else if en {
            if let Some(v) = line.trim().strip_prefix("ether ") {
                mac = parse_mac(v);
            }
            if line.trim() == "status: active"
                && let Some(addr) = mac
            {
                result.insert(addr);
            }
        }
    }
    result.into_iter().take(8).collect()
}

#[cfg(windows)]
pub(super) fn adapters() -> Vec<[u8; 6]> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemDirectoryW(buffer: *mut u16, len: u32) -> u32;
    }
    let mut buf = [0u16; 1024];
    // SAFETY: the API takes a writable buffer and its capacity in UTF-16 words.
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return vec![];
    }
    let tool = format!("{}\\getmac.exe", String::from_utf16_lossy(&buf[..len]));
    let text = output(&tool, &["/FO", "CSV", "/NH"]).unwrap_or_default();
    text.lines()
        .filter(|line| line.contains("\\Device\\Tcpip_"))
        .filter_map(|line| parse_mac(line.split(',').next()?.trim_matches('"')))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(8)
        .collect()
}

#[cfg(not(any(target_os = "macos", windows)))]
pub(super) fn adapters() -> Vec<[u8; 6]> {
    vec![]
}

fn magic(mac: [u8; 6]) -> [u8; 102] {
    let mut packet = [0xff; 102];
    for chunk in packet[6..].as_chunks_mut::<6>().0 {
        *chunk = mac;
    }
    packet
}

/// Only a local click may broadcast. No address, port or hostname from the
/// network is ever used as a destination. Success means sent, not awakened.
pub fn wake(macs: &[[u8; 6]]) -> Result<()> {
    anyhow::ensure!(
        SUPPORTED && (1..=8).contains(&macs.len()) && macs.iter().all(valid),
        "唤醒地址无效"
    );
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_broadcast(true)?;
    socket.set_nonblocking(true)?;
    let mut sent = false;
    for &address in macs {
        for port in [9, 7] {
            sent |= matches!(
                socket.send_to(&magic(address), (Ipv4Addr::BROADCAST, port)),
                Ok(102)
            );
        }
    }
    anyhow::ensure!(sent, "无法发送唤醒广播");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_is_optional_and_discharging_is_not_charging() {
        assert_eq!(pmset("Now drawing from 'AC Power'\n").battery, None);
        let s = pmset(
            "Now drawing from 'Battery Power'\n -InternalBattery-0 83%; discharging; 3:15 remaining",
        );
        assert_eq!(
            (s.battery, s.plugged, s.charging),
            (Some(83), Some(false), Some(false))
        );
    }

    #[test]
    fn only_unicast_mac_bytes_make_a_magic_packet() {
        assert!(parse_mac("FF-FF-FF-FF-FF-FF").is_none());
        assert!(parse_mac("01:00:5e:00:00:01").is_none());
        assert!(addresses(&json!([[0, 0, 0, 0, 0, 256]])).is_empty());
        assert!(addresses(&json!([["example.org", 0, 0, 0, 0, 1]])).is_empty());
        assert!(addresses(&json!(vec![[2, 0, 0, 0, 0, 1]; 9])).is_empty());
        let mac = parse_mac("02-01-02-03-04-05").unwrap();
        let bytes = magic(mac);
        assert_eq!(&bytes[..6], &[255; 6]);
        assert_eq!(&bytes[6..], mac.repeat(16));
    }
}
