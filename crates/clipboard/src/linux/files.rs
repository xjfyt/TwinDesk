use super::*;
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, percent_encode};
use std::{
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

pub(super) const LIMIT: usize = 2 * 1024 * 1024;
const PATH: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'.')
    .remove(b'_')
    .remove(b'-')
    .remove(b'~');

pub(super) fn formats(paths: &[PathBuf]) -> ClipResult<Contents> {
    use std::fmt::Write;
    if !(1..=10_000).contains(&paths.len()) {
        return Err(TOO_LARGE);
    }
    let mut list = String::from("copy");
    let mut uris = String::new();
    for path in paths {
        if !path.is_absolute() {
            return Err(WRITE_FAILED);
        }
        let start = list.len() + 1;
        write!(
            list,
            "\nfile://{}",
            percent_encode(path.as_os_str().as_bytes(), PATH)
        )
        .map_err(|_| WRITE_FAILED)?;
        uris.push_str(&list[start..]);
        uris.push_str("\r\n");
        if uris.len() > LIMIT || list.len() > LIMIT {
            return Err(TOO_LARGE);
        }
    }
    Ok(vec![
        (mime::GNOME, list.into_bytes().into()),
        (mime::URIS, uris.into_bytes().into()),
        (mime::KDE, Arc::from(*b"0")),
    ])
}

// Only invoked on a local file manager's explicit copy. An arbitrary
// text/uri-list (e.g. copying a link in a browser) is never a file offer.
pub(super) fn parse(bytes: &[u8], gnome: bool) -> Option<Item> {
    let mut lines = std::str::from_utf8(bytes).ok()?.lines();
    if gnome && lines.next() != Some("copy") {
        return None;
    }
    let mut paths = Vec::new();
    for line in lines {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let url = line.strip_prefix("file://")?;
        let raw = url.strip_prefix("localhost").unwrap_or(url);
        if !raw.starts_with('/') || raw.contains(['?', '#']) || paths.len() >= 10_000 {
            return None;
        }
        if raw
            .as_bytes()
            .split(|&b| b == b'%')
            .skip(1)
            .any(|part| part.len() < 2 || !part[..2].iter().all(u8::is_ascii_hexdigit))
        {
            return None;
        }
        let decoded = percent_decode_str(raw).collect::<Vec<_>>();
        if decoded.contains(&0) || decoded.starts_with(b"//") {
            return None;
        }
        let path = Path::new(OsStr::from_bytes(&decoded));
        if path.file_name().is_none() || path.components().any(|c| c == Component::ParentDir) {
            return None;
        }
        paths.push(path.to_owned());
    }
    (!paths.is_empty()).then_some(Item::Files(paths))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_copy_only() {
        let Some(Item::Files(paths)) = parse(
            "copy\nfile:///tmp/a%20b\nfile://localhost/tmp/%23%E5%9B%BE".as_bytes(),
            true,
        ) else {
            panic!()
        };
        assert_eq!(paths, [Path::new("/tmp/a b"), Path::new("/tmp/#图")]);
        for bad in [
            "cut\nfile:///tmp/a",
            "copy\nfile://host/tmp/a",
            "copy\nfile:///tmp/%2e%2e/secret",
            "copy\nfile:////server/foo",
            "copy\nfile:///",
            "copy\nfile:///tmp/a%00",
            "copy\nfile:///tmp/%xy",
            "copy\nhttps://example.org",
        ] {
            assert!(parse(bad.as_bytes(), true).is_none());
        }
    }
}
