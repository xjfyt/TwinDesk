use super::*;
use std::io::Cursor;

fn skip(c: &RustConnection, owner: Window, settings: &recent::Settings) -> Result<bool> {
    if settings.skip_apps.is_empty() {
        return Ok(false);
    }
    let class = c
        .get_property(false, owner, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)?
        .reply()?;
    let names = std::str::from_utf8(&class.value)?.trim_matches('\0');
    Ok(class.bytes_after != 0
        || names.is_empty()
        || names.split('\0').any(|name| settings.excludes(name)))
}

pub(super) fn excluded(a: &Atoms, settings: &recent::Settings) -> Result<bool> {
    let (c, _) = x11rb::connect(None)?;
    let owner = c.get_selection_owner(a.CLIPBOARD)?.reply()?.owner;
    skip(&c, owner, settings)
}

// A disposable request window isolates slow suppliers, late INCR chunks,
// and property replies from the next conversion. Idle sessions only watch XFixes.
struct Request<'a> {
    c: RustConnection,
    id: Window,
    a: &'a Atoms,
    deadline: Instant,
}
impl Request<'_> {
    fn event(&self) -> Result<Event> {
        loop {
            ensure!(Instant::now() < self.deadline);
            if let Some(event) = self.c.poll_for_event()? {
                return Ok(event);
            }
            let timeout = self
                .deadline
                .saturating_duration_since(Instant::now())
                .try_into()?;
            let mut fd = [PollFd::new(self.c.stream(), PollFlags::IN)];
            ensure!(poll(&mut fd, Some(&timeout))? > 0);
        }
    }
    fn get(&self, target: Atom, limit: usize) -> Result<Vec<u8>> {
        let a = self.a;
        self.c
            .convert_selection(self.id, a.CLIPBOARD, target, a.DATA, CURRENT_TIME)?;
        self.c.flush()?;
        loop {
            if let Event::SelectionNotify(e) = self.event()?
                && e.requestor == self.id
                && e.selection == a.CLIPBOARD
                && e.target == target
            {
                ensure!(e.property == a.DATA);
                break;
            }
        }
        let mut bytes = Vec::new();
        let mut incremental = false;
        loop {
            let remaining = limit - bytes.len();
            let data = self
                .c
                .get_property(
                    true,
                    self.id,
                    a.DATA,
                    AtomEnum::ANY,
                    0,
                    remaining.div_ceil(4).max(1) as u32,
                )?
                .reply()?;
            ensure!(data.bytes_after == 0);
            if !incremental && data.type_ == a.INCR {
                ensure!(
                    data.format == 32
                        && data
                            .value32()
                            .and_then(|mut it| it.next())
                            .is_some_and(|n| n as usize <= limit)
                );
                incremental = true;
            } else {
                if target == a.TARGETS {
                    ensure!(data.format == 32 && data.type_ == Atom::from(AtomEnum::ATOM));
                } else {
                    ensure!(data.format == 8 && data.type_ != NONE);
                }
                ensure!(data.value.len() <= remaining);
                if !incremental {
                    return Ok(data.value);
                }
                if data.value.is_empty() {
                    return Ok(bytes);
                }
                bytes.extend_from_slice(&data.value);
            }
            loop {
                if let Event::PropertyNotify(e) = self.event()?
                    && e.window == self.id
                    && e.atom == a.DATA
                    && e.state == Property::NEW_VALUE
                {
                    break;
                }
            }
        }
    }
}

pub(super) fn read(
    a: &Atoms,
    pictures: bool,
    files: bool,
    settings: &recent::Settings,
) -> Result<Option<Item>> {
    let (c, screen) = x11rb::connect(None)?;
    let owner = c.get_selection_owner(a.CLIPBOARD)?.reply()?.owner;
    if owner == NONE || skip(&c, owner, settings)? {
        return Ok(None);
    }
    let id = window(&c, screen)?;
    let r = Request {
        c,
        id,
        a,
        deadline: Instant::now() + Duration::from_secs(2),
    };
    let raw = r.get(a.TARGETS, 16 * 1024)?;
    let targets: Vec<_> = raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|v| u32::from_ne_bytes(*v))
        .collect();
    let item = decode(
        pictures,
        files,
        settings,
        |t| targets.contains(&mime::atom(a, t)),
        |t, n| r.get(mime::atom(a, t), n),
    )?;
    if r.c.get_selection_owner(a.CLIPBOARD)?.reply()?.owner != owner {
        return Ok(None);
    }
    Ok(item)
}

pub(super) fn decode(
    pictures: bool,
    files: bool,
    settings: &recent::Settings,
    has: impl Fn(&str) -> bool,
    mut get: impl FnMut(&str, usize) -> Result<Vec<u8>>,
) -> Result<Option<Item>> {
    if has(mime::PRIVATE) || has(mime::SECRET) || has(mime::SENSITIVE) {
        return Ok(None);
    }
    let item = if has(mime::GNOME) || has(mime::URIS) && has(mime::KDE) {
        if !files {
            return Ok(None);
        }
        if has(mime::GNOME) {
            files::parse(&get(mime::GNOME, files::LIMIT)?, true)
        } else if get(mime::KDE, 4)? == b"0" {
            files::parse(&get(mime::URIS, files::LIMIT)?, false)
        } else {
            None
        }
    } else if has(mime::PNG) || has(mime::JPEG) || has(mime::JPG) {
        if !pictures {
            return Ok(None);
        }
        let image = if has(mime::PNG) {
            picture::decode(&get(mime::PNG, picture::MAX_PNG * 4)?)
        } else {
            let data = get(
                if has(mime::JPEG) {
                    mime::JPEG
                } else {
                    mime::JPG
                },
                picture::MAX_PNG * 4,
            )?;
            picture::native(image::codecs::jpeg::JpegDecoder::new(Cursor::new(data))?)
        };
        Some(Item::Image(image.map_err(anyhow::Error::msg)?))
    } else if let Some(t) = [mime::UTF8_STRING, mime::UTF8, mime::UTF8_CAPS, mime::PLAIN]
        .into_iter()
        .find(|&t| has(t))
    {
        let text = String::from_utf8(get(t, MAX_TEXT.min(settings.max_kb * 1024))?)?;
        // A file manager without a supported copy marker can additionally
        // advertise its selection as text. Do not export those local paths.
        if has(mime::URIS)
            && (text.trim_start().starts_with('/')
                || text.lines().any(|l| l.trim_start().starts_with("file:")))
        {
            return Ok(None);
        }
        Some(Item::Text(text))
    } else {
        None
    };
    Ok(item)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_and_disabled_formats_never_fetch_payload() {
        for target in [
            mime::SECRET,
            mime::SENSITIVE,
            mime::PRIVATE,
            mime::GNOME,
            mime::PNG,
        ] {
            let value = decode(
                false,
                false,
                &recent::Settings::default(),
                |ty| ty == target || ty == mime::PLAIN,
                |_, _| panic!("unexpected read of {target}"),
            )
            .unwrap();
            assert!(value.is_none());
        }
    }

    #[test]
    fn kde_cut_does_not_read_paths_and_uppercase_utf8_is_accepted() {
        let settings = recent::Settings::default();
        let value = decode(
            true,
            true,
            &settings,
            |ty| matches!(ty, mime::KDE | mime::URIS),
            |ty, _| {
                assert_eq!(ty, mime::KDE);
                Ok(vec![b'1'])
            },
        )
        .unwrap();
        assert!(value.is_none());
        let text = decode(
            true,
            true,
            &settings,
            |ty| ty == mime::UTF8_CAPS,
            |_, _| Ok(b"message".to_vec()),
        )
        .unwrap();
        assert!(matches!(text,Some(Item::Text(s)) if s=="message"));
    }
}
