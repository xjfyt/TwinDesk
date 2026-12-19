//! Explicit local USB scan and one temporary ADB reverse mapping. The ADB
//! transport selects a cable, never a TwinDesk identity. The caller must run
//! a loopback-only listener for an already paired Android peer and keep
//! checking that peer's identity through the regular authenticated session.
use anyhow::{Context, Result, ensure};
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const SCAN: Duration = Duration::from_secs(5);
// Share a single budget between identity lookup, mapping check and removal.
// A busy ADB server can spend more than 500 ms on just one of these calls.
const CLEANUP: Duration = Duration::from_secs(2);
const RECEIVER: &str = "com.twindesk.android/.WiredReceiver";
const FORWARD_ERROR: &str = "无法创建 USB 转发，请检查数据线并更新 adb";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    adb: PathBuf,
    serial: String,
    transport: u64,
    model: String,
}

fn executable() -> Option<PathBuf> {
    let mut dirs = Vec::new();
    for variable in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(root) = env::var_os(variable) {
            dirs.push(PathBuf::from(root).join("platform-tools"));
        }
    }
    #[cfg(windows)]
    if let Some(local) = dirs::data_local_dir() {
        dirs.push(local.join("Android/Sdk/platform-tools"));
    }
    if let Some(home) = dirs::home_dir() {
        #[cfg(target_os = "macos")]
        dirs.push(home.join("Library/Android/sdk/platform-tools"));
        dirs.push(home.join("Android/Sdk/platform-tools"));
    }
    // Finder-launched apps don't normally have Homebrew on PATH.
    #[cfg(target_os = "macos")]
    dirs.extend(
        [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/opt/homebrew/share/android-commandlinetools/platform-tools",
            "/usr/local/share/android-commandlinetools/platform-tools",
        ]
        .map(PathBuf::from),
    );
    if let Some(path) = env::var_os("PATH") {
        dirs.extend(env::split_paths(&path));
    }
    dirs.into_iter()
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(if cfg!(windows) { "adb.exe" } else { "adb" }))
        .find(|path| path.is_file())
}

fn query(adb: &Path, args: &[&str], timeout: Duration) -> Option<String> {
    if timeout.is_zero() {
        return None;
    }
    let mut cmd = Command::new(adb);
    // The reverse destination must be the loopback listener on this machine.
    // Never inherit a redirect to a remote server or an implicit device.
    cmd.env_remove("ADB_SERVER_SOCKET")
        .env_remove("ANDROID_ADB_SERVER_ADDRESS")
        .env_remove("ANDROID_ADB_SERVER_PORT")
        .env_remove("ANDROID_SERIAL")
        .args(args);
    crate::device::system::query(cmd, timeout)
}

fn parse(adb: &Path, list: &str, single_usb: Option<&str>) -> Vec<Device> {
    list.lines()
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            let serial = fields.next()?;
            if fields.next()? != "device"
                || serial.len() > 128
                || serial.contains(':')
                || serial.starts_with("emulator-")
                || serial.contains("_adb-tls-connect")
            {
                return None;
            }
            // The USB path is host metadata immediately after state. Some
            // backends omit it, in which case adb -d must confirm the device.
            let usb = fields
                .clone()
                .next()?
                .strip_prefix("usb:")
                .is_some_and(|p| !p.is_empty());
            if !usb && single_usb != Some(serial) {
                return None;
            }
            let field = |name: &str| fields.clone().find_map(|part| part.strip_prefix(name));
            let transport = field("transport_id:")?
                .parse::<u64>()
                .ok()
                .filter(|n| *n > 0)?;
            let model = field("model:")
                .unwrap_or("Android")
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c))
                .take(48)
                .collect::<String>()
                .replace('_', " ");
            Some(Device {
                adb: adb.to_owned(),
                serial: serial.to_owned(),
                transport,
                model,
            })
        })
        .take(64)
        .collect()
}

fn scan(adb: &Path, timeout: Duration) -> Option<Vec<Device>> {
    let deadline = Instant::now() + timeout;
    let list = query(adb, &["devices", "-l"], timeout)?;
    let need_usb = list.lines().any(|line| {
        let mut fields = line.split_ascii_whitespace().skip(1);
        fields.next() == Some("device") && !fields.next().is_some_and(|s| s.starts_with("usb:"))
    });
    let single = if need_usb {
        query(
            adb,
            &["-d", "get-serialno"],
            deadline.saturating_duration_since(Instant::now()),
        )
    } else {
        None
    };
    Some(parse(adb, &list, single.as_deref().map(str::trim)))
}

/// Blocking. Call only from an explicit USB scan, off the UI thread.
pub fn devices() -> Result<Vec<Device>> {
    let adb = executable().context("未找到 adb，请安装 Android SDK Platform-Tools")?;
    scan(&adb, SCAN).context("无法读取 USB 设备，请检查 adb 和 USB 调试授权")
}

impl Device {
    pub fn label(&self) -> String {
        format!("{} · USB #{}", self.model, self.transport)
    }

    fn present(&self, timeout: Duration) -> bool {
        scan(&self.adb, timeout).is_some_and(|devices| devices.contains(self))
    }

    fn run(&self, args: &[&str], timeout: Duration) -> Option<String> {
        // A transport ID changes when the cable is unplugged. Do not silently
        // retarget another device with the same model or serial number.
        let id = self.transport.to_string();
        let mut selected = vec!["-t", id.as_str()];
        selected.extend_from_slice(args);
        query(&self.adb, &selected, timeout)
    }

    pub(crate) fn connect(&self, host_id: &str, local_port: u16) -> Result<Tunnel> {
        // adb shell joins its arguments on Android. Only the exact local UUID
        // format and a numeric port may enter this fixed broadcast command.
        ensure!(local_port != 0 && valid_id(host_id), "平板连接参数无效");
        ensure!(self.present(SCAN), "USB 设备已断开或已更换，请重新扫描");
        // Use the loopback listener's ephemeral port explicitly on both ends.
        // Some ADB servers lose track of repeated tcp:0 mappings after cleanup.
        // Never replace a port already owned by another Android service.
        let endpoint = format!("tcp:{local_port}");
        self.run(&["reverse", "--no-rebind", &endpoint, &endpoint], SCAN)
            .context(FORWARD_ERROR)?;
        let tunnel = Tunnel {
            device: self.clone(),
            local_port,
        };
        tunnel.check()?;
        // No pairing nonce, app launch, permission changes or extra services.
        let result = self.run(
            &[
                "shell",
                "am",
                "broadcast",
                "--user",
                "current",
                "-f",
                "32",
                "-n",
                RECEIVER,
                "--es",
                "host",
                host_id,
                "--ei",
                "port",
                &local_port.to_string(),
            ],
            Duration::from_secs(8),
        );
        ensure!(
            result.is_some_and(|s| s
                .lines()
                .any(|l| l.trim().starts_with("Broadcast completed:"))),
            "请先在平板打开 TwinDesk 后重试"
        );
        Ok(tunnel)
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

pub(crate) struct Tunnel {
    device: Device,
    local_port: u16,
}

fn has_mapping(list: &str, port: u16, local_port: u16) -> bool {
    let remote = format!("tcp:{port}");
    let local = format!("tcp:{local_port}");
    list.lines().any(|line| {
        let mut columns = line.split_ascii_whitespace().rev();
        columns.next() == Some(&local) && columns.next() == Some(&remote)
    })
}

impl Tunnel {
    fn mapped(&self, deadline: Instant) -> bool {
        self.device
            .present(deadline.saturating_duration_since(Instant::now()))
            && self
                .device
                .run(
                    &["reverse", "--list"],
                    deadline.saturating_duration_since(Instant::now()),
                )
                .is_some_and(|list| has_mapping(&list, self.local_port, self.local_port))
    }

    pub(super) fn check(&self) -> Result<()> {
        ensure!(
            self.mapped(Instant::now() + Duration::from_secs(2)),
            "无法确认 USB 转发，请检查数据线并重新查找 USB 平板"
        );
        Ok(())
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        // A different tool might have rebound this port after setup. Never
        // remove another mapping or issue a device-wide reset on shutdown.
        let deadline = Instant::now() + CLEANUP;
        if self.mapped(deadline) {
            let _ = self.device.run(
                &["reverse", "--remove", &format!("tcp:{}", self.local_port)],
                deadline.saturating_duration_since(Instant::now()),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "12345678-1234-1234-1234-123456789abc";

    #[test]
    fn only_authorized_physical_transports_are_selectable() {
        let list = "List of devices attached
USB1 device usb:2-1 product:foo model:My_Tablet device:foo transport_id:15
USB2 unauthorized usb:2-2 transport_id:3
USB3 offline usb:2-3 transport_id:4
USB4 device product:foo model:Other transport_id:5
192.168.1.10:5555 device product:foo model:Other transport_id:6
adb-USB1-x._adb-tls-connect._tcp device product:foo model:Other transport_id:7
emulator-5554 device product:foo model:Other transport_id:8
invalid device usb:2-4 transport_id:0
invalid device usb:2-5 transport_id:abc";
        let adb = Path::new("adb");
        let wired = parse(adb, list, None);
        assert_eq!(wired.len(), 1);
        assert_eq!(wired[0].label(), "My Tablet · USB #15");
        let fallback = parse(adb, list, Some("USB4"));
        assert_eq!(fallback.len(), 2);
        assert_eq!(fallback[1].transport, 5);
        assert_eq!(parse(adb, list, Some("192.168.1.10:5555")), wired);
        assert_eq!(parse(adb, list, Some("emulator-5554")), wired);
    }

    #[test]
    fn broadcast_only_accepts_a_local_uuid() {
        assert!(valid_id(HOST));
        for bad in [
            "",
            "host",
            "12345678-1234-1234-1234-123456789ab;",
            "12345678-1234-1234-1234-123456789ab\n",
            "12345678-1234-1234-1234-123456789a$b",
            " --es nonce 1",
        ] {
            assert!(!valid_id(bad));
        }
    }

    #[test]
    fn cleanup_requires_exact_mapping_in_the_right_direction() {
        let list = "UsbFfs tcp:1111 tcp:1112\r\nUsbFfs tcp:11110 tcp:1111\r\n";
        assert!(has_mapping(list, 1111, 1112));
        assert!(!has_mapping(list, 1111, 1111));
        assert!(!has_mapping(list, 1112, 1111));
        assert!(!has_mapping(list, 1111, 111));
    }

    #[cfg(unix)]
    #[test]
    fn fake_adb_exercises_broadcast_failure_rebind_and_disconnect() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let adb = dir.path().join("adb");
        let log = dir.path().join("calls");
        fs::write(&adb, r#"#!/bin/sh
set -eu
cd "${0%/*}"
printf '%s\n' "$*" >> calls
case "$*" in
  "devices -l")
    if [ ! -e unplugged ]; then echo 'S1 device usb:2-1 model:Tablet transport_id:15'; fi ;;
  "-t 15 reverse --no-rebind tcp:43001 tcp:43001")
    if [ -e busy ]; then exit 1; fi
    echo 43001 ;;
  "-t 15 shell am broadcast --user current -f 32 -n com.twindesk.android/.WiredReceiver --es host 12345678-1234-1234-1234-123456789abc --ei port 43001")
    if [ -e fail ]; then exit 1; fi
    echo 'Broadcast completed: result=0' ;;
  "-t 15 reverse --list")
    if [ -e rebound ]; then echo 'UsbFfs tcp:43001 tcp:43002'; else echo 'UsbFfs tcp:43001 tcp:43001'; fi ;;
  "-t 15 reverse --remove tcp:43001") exit 0 ;;
  *) exit 1 ;;
esac
"#).unwrap();
        fs::set_permissions(&adb, fs::Permissions::from_mode(0o700)).unwrap();
        let device = scan(&adb, SCAN).unwrap().pop().unwrap();
        let removals = || {
            fs::read_to_string(&log)
                .unwrap()
                .lines()
                .filter(|s| *s == "-t 15 reverse --remove tcp:43001")
                .count()
        };
        assert!(device.connect("x; exit", 43001).is_err());
        assert!(device.connect(HOST, 0).is_err());
        assert_eq!(fs::read_to_string(&log).unwrap(), "devices -l\n");
        fs::write(dir.path().join("busy"), []).unwrap();
        assert!(device.connect(HOST, 43001).is_err());
        assert!(!fs::read_to_string(&log).unwrap().contains("am broadcast"));
        assert_eq!(removals(), 0);
        fs::remove_file(dir.path().join("busy")).unwrap();
        let tunnel = device.connect(HOST, 43001).unwrap();
        tunnel.check().unwrap();
        let before = fs::read(&log).unwrap();
        assert!(!tunnel.mapped(Instant::now()));
        assert_eq!(fs::read(&log).unwrap(), before);
        assert_eq!(removals(), 0);
        drop(tunnel);
        assert_eq!(removals(), 1);
        fs::write(dir.path().join("fail"), []).unwrap();
        assert!(device.connect(HOST, 43001).is_err());
        assert_eq!(removals(), 2);
        fs::remove_file(dir.path().join("fail")).unwrap();
        let tunnel = device.connect(HOST, 43001).unwrap();
        fs::write(dir.path().join("rebound"), []).unwrap();
        assert!(tunnel.check().is_err());
        drop(tunnel);
        assert_eq!(removals(), 2);
        fs::write(dir.path().join("unplugged"), []).unwrap();
        assert!(device.connect(HOST, 43001).is_err());
        assert_eq!(removals(), 2);
    }
}
