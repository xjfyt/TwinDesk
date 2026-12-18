//! TD-083. A one-shot, locally selected browser query. Nothing in this module
//! is exposed through wire commands, global shortcuts or session polling.
use super::{system, web_link};
use std::{process::Command, time::Duration};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Browser {
    #[cfg(target_os = "macos")]
    Safari,
    Chrome,
    Edge,
    Brave,
    #[cfg(not(target_os = "macos"))]
    Firefox,
}

pub const BROWSERS: &[Browser] = &[
    #[cfg(target_os = "macos")]
    Browser::Safari,
    Browser::Chrome,
    Browser::Edge,
    Browser::Brave,
    #[cfg(not(target_os = "macos"))]
    Browser::Firefox,
];

impl Browser {
    pub fn name(self) -> &'static str {
        match self {
            #[cfg(target_os = "macos")]
            Self::Safari => "Safari",
            Self::Chrome => "Chrome",
            Self::Edge => "Edge",
            Self::Brave => "Brave",
            #[cfg(not(target_os = "macos"))]
            Self::Firefox => "Firefox",
        }
    }

    /// Blocking, for the desktop background executor after a local click.
    pub fn current_url(self) -> Option<String> {
        let mut cmd = command()?;
        #[cfg(target_os = "macos")]
        cmd.arg(self.name());
        #[cfg(not(target_os = "macos"))]
        cmd.env("TWINDESK_BROWSER", self.name());
        let response = system::query(cmd, Duration::from_secs(10))?;
        address(&response)
    }
}

#[cfg(target_os = "macos")]
fn command() -> Option<Command> {
    let mut cmd = Command::new("/usr/bin/osascript");
    cmd.args(["-l", "JavaScript", "-e", include_str!("browser/tab.js")]);
    Some(cmd)
}

#[cfg(windows)]
fn command() -> Option<Command> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
    }
    let mut buf = [0; 260];
    // SAFETY: this local buffer has the declared capacity in wide characters.
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let root = PathBuf::from(OsString::from_wide(&buf[..len]));
    let mut cmd = Command::new(root.join(r"WindowsPowerShell\v1.0\powershell.exe"));
    cmd.current_dir(root).args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-STA",
        "-Command",
        include_str!("browser/tab.ps1"),
    ]);
    Some(cmd)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn command() -> Option<Command> {
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.args(["-I", "-c", include_str!("browser/tab.py")]);
    Some(cmd)
}

fn address(response: &str) -> Option<String> {
    let raw = serde_json::from_str::<String>(response).ok()?;
    if raw.len() > 2048 || raw.trim() != raw {
        return None;
    }
    if let Some(url) = web_link(&raw) {
        return Some(url);
    }
    // Chromium can omit the scheme in the inactive address bar. Never
    // reinterpret a local path, credentials, arbitrary scheme or search text.
    let host = raw.split(['/', '?', '#']).next()?;
    let (name, tld) = host.rsplit_once('.')?;
    if name.is_empty()
        || tld.len() < 2
        || !tld.bytes().all(|c| c.is_ascii_alphabetic())
        || !name.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
    {
        return None;
    }
    web_link(&format!("https://{raw}"))
}

fn seconds(value: &str) -> Option<u32> {
    let mut total = 0u32;
    let mut parts = value.trim().split(':');
    for i in 0..3 {
        let Some(part) = parts.next() else {
            return Some(total);
        };
        if !part.bytes().all(|b| b.is_ascii_digit()) || i > 0 && part.len() != 2 {
            return None;
        }
        let n = part.parse::<u32>().ok()?;
        if i > 0 && n >= 60 {
            return None;
        }
        total = total.checked_mul(60)?.checked_add(n)?;
    }
    parts.next().is_none().then_some(total)
}

/// Apply a user-entered playback position to known web video links. Do
/// not query playback state, evaluate page scripts or change other URLs.
pub fn video_at(raw: &str, time: &str) -> Option<String> {
    let sec = seconds(time).filter(|s| *s <= 7 * 24 * 3600)?;
    let mut url = url::Url::parse(&web_link(raw)?).ok()?;
    let host = url.host_str()?;
    let host = host
        .strip_prefix("www.")
        .or_else(|| host.strip_prefix("m."))
        .unwrap_or(host);
    let path = url.path();
    let (key, value) = match host {
        "youtube.com"
            if path == "/watch" || path.starts_with("/shorts/") || path.starts_with("/live/") =>
        {
            ("t", format!("{sec}s"))
        }
        "youtu.be" if path.len() > 1 => ("t", format!("{sec}s")),
        "twitch.tv" if path.starts_with("/videos/") => (
            "t",
            format!("{}h{}m{}s", sec / 3600, sec / 60 % 60, sec % 60),
        ),
        "dailymotion.com" if path.starts_with("/video/") => ("start", sec.to_string()),
        "bilibili.com" if path.starts_with("/video/") => ("t", sec.to_string()),
        "vimeo.com" if path.as_bytes().get(1).is_some_and(u8::is_ascii_digit) => {
            url.set_fragment(Some(&format!("t={sec}s")));
            return web_link(url.as_str());
        }
        _ if path.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "mp4" | "m4v" | "webm" | "mov" | "ogv" | "mkv"
            )
        }) =>
        {
            url.set_fragment(Some(&format!("t={sec}")));
            return web_link(url.as_str());
        }
        _ => return None,
    };
    // Leave unrelated query bytes intact, including signed parameters.
    let mut query = url
        .query()
        .unwrap_or_default()
        .split('&')
        .filter(|part| {
            !part.is_empty() && !url::form_urlencoded::parse(part.as_bytes()).any(|(k, _)| k == key)
        })
        .collect::<Vec<_>>()
        .join("&");
    if !query.is_empty() {
        query.push('&');
    }
    query.push_str(&format!("{key}={value}"));
    url.set_query(Some(&query));
    web_link(url.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_output_is_a_single_web_url() {
        assert_eq!(
            address(r#""https://example.org/doc?q=1""#).as_deref(),
            Some("https://example.org/doc?q=1")
        );
        assert_eq!(
            address(r#""example.org/a""#).as_deref(),
            Some("https://example.org/a")
        );
        for invalid in [
            "",
            "null",
            "{}",
            r#""example.org" "other.org""#,
            r#""C:/docs/a.pdf""#,
            r#""file:///private""#,
            r#""chrome://newtab""#,
            r#""data:text/plain,x""#,
            r#""javascript:void(0)""#,
            r#""https://user:secret@example.org""#,
            r#""https://example.org\nprivate""#,
        ] {
            assert!(address(invalid).is_none());
        }
    }

    #[test]
    fn timestamp_validation_preserves_unrelated_parameters() {
        assert_eq!(
            video_at("https://youtu.be/abc?si=a%20b&t=12s&t=13s#note", "1:02:03").as_deref(),
            Some("https://youtu.be/abc?si=a%20b&t=3723s#note")
        );
        assert_eq!(
            video_at("https://www.bilibili.com/video/BV1?p=3", "02:05").as_deref(),
            Some("https://www.bilibili.com/video/BV1?p=3&t=125")
        );
        assert_eq!(
            video_at("https://vimeo.com/123", "42").as_deref(),
            Some("https://vimeo.com/123#t=42s")
        );
        assert_eq!(
            video_at("https://example.org/file.mp4?auth=a%2Fb", "0").as_deref(),
            Some("https://example.org/file.mp4?auth=a%2Fb#t=0")
        );
        for time in [
            "",
            "-1",
            "1:60",
            "1:2",
            "1:02:03:04",
            "900000",
            "4294967295:00",
        ] {
            assert!(video_at("https://youtu.be/abc", time).is_none());
        }
        assert!(video_at("https://youtube.com.evil.org/watch?v=1", "20").is_none());
        assert!(video_at("file:///private/movie.mp4", "20").is_none());
    }
}
