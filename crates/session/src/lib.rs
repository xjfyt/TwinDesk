//! Direct TwinDesk v1 network protocol, independent of the Local API.
mod direct;
pub mod discovery;
pub mod link;

const OS: &str = if cfg!(target_os = "macos") {
    "mac"
} else if cfg!(windows) {
    "win"
} else {
    "linux"
};

/// Use the same bounded, single-line name in the UI, discovery and handshake.
pub fn display_name(raw: &str, fallback: &str) -> String {
    let name: String = raw
        .trim()
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(64)
        .collect();
    if name.trim().is_empty() {
        fallback.to_owned()
    } else {
        name
    }
}

fn valid_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}
