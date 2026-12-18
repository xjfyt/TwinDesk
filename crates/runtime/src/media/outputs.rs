//! TD-017. Only local device enumeration can populate output targets.
//! Third-party applications never see a feed from an ordinary preview invitation.
use super::*;

impl View {
    pub fn can_offer_to_app(&self, kind: Kind) -> bool {
        match kind {
            Kind::Mic => self.peer_audio_output,
            Kind::Camera => self.peer_camera_output,
            _ => false,
        }
    }

    pub(super) fn supports_output(&self, kind: Kind) -> bool {
        #[cfg(target_os = "linux")]
        {
            use std::path::Path;
            match kind {
                Kind::Camera => {
                    Path::new("/usr/bin/ffmpeg").is_file()
                        && Path::new("/sys/module/v4l2loopback").is_dir()
                }
                Kind::Mic => {
                    Path::new("/usr/bin/pactl").is_file() && Path::new("/usr/bin/pacat").is_file()
                }
                _ => false,
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.local_helper && (kind == Kind::Mic || (kind == Kind::Camera && cfg!(windows)))
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn loopbacks() -> Vec<Source> {
    use std::{fs, os::unix::fs::FileTypeExt};
    const ROOT: &str = "/sys/devices/virtual/video4linux";
    let mut devices = Vec::new();
    if !std::path::Path::new("/sys/module/v4l2loopback").is_dir() {
        return devices;
    }
    let Ok(entries) = fs::read_dir(ROOT) else {
        return devices;
    };
    for entry in entries.flatten().take(64) {
        let Ok(node) = entry.file_name().into_string() else {
            continue;
        };
        if node
            .strip_prefix("video")
            .and_then(|n| n.parse::<u32>().ok())
            .is_none()
            || !entry.path().join("format").is_file()
        {
            continue;
        }
        let key = format!("/dev/{node}");
        if !fs::symlink_metadata(&key).is_ok_and(|m| m.file_type().is_char_device()) {
            continue;
        }
        let label = fs::read_to_string(entry.path().join("name")).unwrap_or_default();
        devices.push(Source {
            kind: Kind::Camera,
            name: format!("{} · {node}", label.trim()),
            key,
        });
    }
    devices
}

#[cfg(target_os = "linux")]
pub(super) fn pulse_targets(list: &[u8]) -> Vec<Source> {
    String::from_utf8_lossy(list)
        .lines()
        .filter_map(|line| {
            let key = line.split_ascii_whitespace().nth(1)?;
            if key.is_empty()
                || key.len() > 240
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            {
                return None;
            }
            Some(Source {
                kind: Kind::Mic,
                key: key.to_owned(),
                name: key.to_owned(),
            })
        })
        .take(48)
        .collect()
}

// Convert decoded BGRA to a fixed-size NV12 frame off the session worker.
// Limited-range BT.601, with centered even padding for subsampled chroma.
pub(super) fn nv12(frame: &Frame) -> Vec<u8> {
    const W: usize = 1280;
    const H: usize = 720;
    let mut data = vec![128; W * H * 3 / 2];
    let (luma, chroma) = data.split_at_mut(W * H);
    luma.fill(16);
    let image = frame.buffer();
    let (sw, sh) = (image.width() as usize, image.height() as usize);
    if sw == 0 || sh == 0 {
        return data;
    }
    let (w, h) = if sw * H <= sh * W {
        ((sw * H / sh).max(2) & !1, H)
    } else {
        (W, (sh * W / sw).max(2) & !1)
    };
    let left = ((W - w) / 2) & !1;
    let top = ((H - h) / 2) & !1;
    let xs: Vec<_> = (0..w).map(|x| (x * sw / w) * 4).collect();
    for y in (0..h).step_by(2) {
        let rows = [y * sh / h, (y + 1) * sh / h];
        for x in (0..w).step_by(2) {
            let (mut sr, mut sg, mut sb) = (0, 0, 0);
            for (dy, row) in rows.iter().enumerate() {
                for dx in 0..2 {
                    let index = row * sw * 4 + xs[x + dx];
                    let px = &image.as_raw()[index..index + 3];
                    let (r, g, b) = (px[2] as i32, px[1] as i32, px[0] as i32);
                    luma[(top + y + dy) * W + left + x + dx] =
                        (16 + ((66 * r + 129 * g + 25 * b + 128) >> 8)) as u8;
                    sr += r;
                    sg += g;
                    sb += b;
                }
            }
            let ci = ((top + y) / 2) * W + left + x;
            chroma[ci] = (128 + ((-38 * sr - 74 * sg + 112 * sb + 512) >> 10)) as u8;
            chroma[ci + 1] = (128 + ((112 * sr - 94 * sg - 18 * sb + 512) >> 10)) as u8;
        }
    }
    data
}
