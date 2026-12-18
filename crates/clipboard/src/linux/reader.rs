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

pub(super) fn excluded(settings: &recent::Settings) -> Result<bool> {
    let display = desktop().ok_or_else(|| anyhow::anyhow!(READ_FAILED))?;
    let (c, _) = x11rb::connect(None)?;
    let owner = c
        .get_selection_owner(display.atoms.CLIPBOARD)?
        .reply()?
        .owner;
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
    let has = |t| targets.contains(&t);
    if has(a.PRIVATE) || has(a.SECRET) || has(a.SENSITIVE) {
        return Ok(None);
    }
    let item = if has(a.GNOME) || has(a.URIS) && has(a.KDE) {
        if !files {
            return Ok(None);
        }
        if has(a.GNOME) {
            files::parse(&r.get(a.GNOME, files::LIMIT)?, true)
        } else if r.get(a.KDE, 4)? == b"0" {
            files::parse(&r.get(a.URIS, files::LIMIT)?, false)
        } else {
            None
        }
    } else if has(a.PNG) || has(a.JPEG) {
        if !pictures {
            return Ok(None);
        }
        let image = if has(a.PNG) {
            picture::decode(&r.get(a.PNG, picture::MAX_PNG * 4)?)
        } else {
            let data = r.get(a.JPEG, picture::MAX_PNG * 4)?;
            picture::native(image::codecs::jpeg::JpegDecoder::new(Cursor::new(data))?)
        };
        Some(Item::Image(image.map_err(anyhow::Error::msg)?))
    } else if let Some(t) = [a.UTF8_STRING, a.UTF8, a.PLAIN]
        .into_iter()
        .find(|&t| has(t))
    {
        let text = String::from_utf8(r.get(t, MAX_TEXT.min(settings.max_kb * 1024))?)?;
        // A file manager without a supported copy marker can additionally
        // advertise its selection as text. Do not export those local paths.
        if has(a.URIS)
            && (text.trim_start().starts_with('/')
                || text.lines().any(|l| l.trim_start().starts_with("file:")))
        {
            return Ok(None);
        }
        Some(Item::Text(text))
    } else {
        None
    };
    if r.c.get_selection_owner(a.CLIPBOARD)?.reply()?.owner != owner {
        return Ok(None);
    }
    Ok(item)
}
