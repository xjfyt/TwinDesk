//! Installer health check. Do not load user settings, start network workers,
//! register global shortcuts or launch helpers from this entry point.
use gpui_kit::{AppContext, Context, IntoElement, Render, Window, WindowOptions, div};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    time::Duration,
};

const COMPONENTS: [&str; 7] = [
    "helpers/macshare-winhelper.exe",
    "helpers/TwinDesk-media.exe",
    "helpers/TwinDesk-display.exe",
    "helpers/twindesk-pad.exe",
    "windows-helper/bin/macshare-winhelper-agent.exe",
    "windows/fullkvm/bin/twindesk-fullkvm.exe",
    "windows/fullkvm/bin/TwinDeskUnlock.dll",
];

fn check_pe(path: &Path) -> std::io::Result<bool> {
    let mut f = File::open(path)?;
    let mut header = [0u8; 64];
    f.read_exact(&mut header)?;
    if &header[..2] != b"MZ" {
        return Ok(false);
    }
    let offset = u32::from_le_bytes(header[60..64].try_into().unwrap());
    if !(64..=1024 * 1024).contains(&offset) {
        return Ok(false);
    }
    f.seek(SeekFrom::Start(u64::from(offset)))?;
    let mut pe = [0u8; 24];
    f.read_exact(&mut pe)?;
    Ok(&pe[..4] == b"PE\0\0" && u16::from_le_bytes([pe[6], pe[7]]) > 0)
}

struct Probe;
impl Render for Probe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub(crate) fn run() -> ! {
    let mut args = std::env::args().skip(2);
    if args.next().as_deref() != Some(super::CURRENT) {
        std::process::exit(2);
    }
    let valid = std::env::current_exe().ok().is_some_and(|exe| {
        exe.parent().is_some_and(|dir| {
            COMPONENTS
                .iter()
                .all(|name| check_pe(&dir.join(name)).unwrap_or(false))
        })
    });
    if !valid {
        std::process::exit(3);
    }
    // An unattended install can run in a session without a display.
    if args.next().as_deref() == Some("--headless") {
        std::process::exit(0);
    }
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(20));
        std::process::exit(4);
    });
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            let hidden = WindowOptions {
                show: false,
                focus: false,
                ..Default::default()
            };
            let opening = cx.open_window(hidden, |_, cx| cx.new(|_| Probe));
            cx.spawn(async move |cx| {
                if opening.await.is_err() {
                    std::process::exit(5);
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    std::process::exit(0)
}

#[cfg(test)]
#[test]
fn probe_rejects_truncated_and_non_pe_helpers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("helper.exe");
    std::fs::write(&path, b"MZ").unwrap();
    assert!(check_pe(&path).is_err());
    std::fs::write(&path, [0; 100]).unwrap();
    assert!(!check_pe(&path).unwrap());
    assert!(check_pe(&std::env::current_exe().unwrap()).unwrap());
}
