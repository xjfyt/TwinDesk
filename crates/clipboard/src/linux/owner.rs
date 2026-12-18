use super::*;

// INCR holds only an offset into the current selection. Never retain an
// old clipboard for lagging readers, or create a thread for every paste.
struct Transfer {
    window: Window,
    prop: Atom,
    target: Atom,
    offset: usize,
    last: Instant,
}
#[derive(Default)]
struct Owner {
    data: Vec<(Atom, Arc<[u8]>)>,
    transfers: Vec<Transfer>,
    since: Timestamp,
}
const BLOCK: usize = 48 * 1024;

impl Owner {
    fn expire(&mut self, c: &RustConnection, all: bool) {
        self.transfers.retain(|t| {
            if !all && t.last.elapsed() < Duration::from_secs(5) {
                return true;
            }
            let _ = c.change_window_attributes(
                t.window,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
            );
            false
        });
    }
    fn request(&mut self, c: &RustConnection, a: &Atoms, req: SelectionRequestEvent) -> Result<()> {
        let prop = if req.property == NONE {
            req.target
        } else {
            req.property
        };
        let mut reply = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: req.time,
            requestor: req.requestor,
            target: req.target,
            selection: req.selection,
            property: NONE,
        };
        if !self.data.is_empty() && req.selection == a.CLIPBOARD {
            let mode = PropMode::REPLACE;
            let w = req.requestor;
            if req.target == a.TARGETS {
                let targets: Vec<_> = [a.TARGETS, a.TIMESTAMP]
                    .into_iter()
                    .chain(self.data.iter().map(|x| x.0))
                    .collect();
                c.change_property32(mode, w, prop, AtomEnum::ATOM, &targets)?;
                reply.property = prop;
            } else if req.target == a.TIMESTAMP {
                c.change_property32(mode, w, prop, AtomEnum::INTEGER, &[self.since])?;
                reply.property = prop;
            } else if let Some((_, bytes)) = self.data.iter().find(|x| x.0 == req.target) {
                if bytes.len() <= BLOCK {
                    c.change_property8(mode, w, prop, req.target, bytes)?;
                    reply.property = prop;
                } else if self.transfers.len() < 8 && !self.transfers.iter().any(|t| t.window == w)
                {
                    c.change_window_attributes(
                        w,
                        &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
                    )?;
                    c.change_property32(mode, w, prop, a.INCR, &[bytes.len() as u32])?;
                    self.transfers.push(Transfer {
                        window: w,
                        prop,
                        target: req.target,
                        offset: 0,
                        last: Instant::now(),
                    });
                    reply.property = prop;
                }
            }
        }
        c.send_event(false, req.requestor, EventMask::NO_EVENT, reply)?;
        Ok(())
    }
    fn advance(&mut self, c: &RustConnection, e: PropertyNotifyEvent) -> Result<()> {
        let Some(i) = self
            .transfers
            .iter()
            .position(|t| t.window == e.window && t.prop == e.atom)
        else {
            return Ok(());
        };
        let t = &mut self.transfers[i];
        let Some((_, bytes)) = self.data.iter().find(|x| x.0 == t.target) else {
            return Ok(());
        };
        let end = (t.offset + BLOCK).min(bytes.len());
        c.change_property8(
            PropMode::REPLACE,
            t.window,
            t.prop,
            t.target,
            &bytes[t.offset..end],
        )?;
        if end == t.offset {
            c.change_window_attributes(
                t.window,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
            )?;
            self.transfers.swap_remove(i);
        } else {
            t.offset = end;
            t.last = Instant::now();
        }
        Ok(())
    }
}

pub(super) fn serve(
    c: RustConnection,
    id: Window,
    display: &Desktop,
    mut signal: UnixStream,
    rx: flume::Receiver<Publish>,
) -> Result<()> {
    let Backend::X11(a) = &display.backend else {
        unreachable!()
    };
    let mut owner = Owner::default();
    let mut pending: Option<Publish> = None;
    while display.seq.load(Ordering::Acquire) != 0 {
        owner.expire(&c, false);
        // Drain in bounded batches so repeated requests cannot starve stop.
        let mut again = false;
        for i in 0..64 {
            let Some(event) = c.poll_for_event()? else {
                break;
            };
            again = i == 63;
            match event {
                Event::XfixesSelectionNotify(e) if e.selection == a.CLIPBOARD && e.owner != id => {
                    owner.expire(&c, true);
                    owner.data.clear();
                    display.changed();
                }
                Event::SelectionRequest(e) if e.owner == id && e.requestor != id => {
                    owner.request(&c, a, e)?
                }
                Event::PropertyNotify(e) if e.state == Property::DELETE => owner.advance(&c, e)?,
                Event::PropertyNotify(e) if e.window == id && e.atom == a.CLOCK => {
                    let Some(mut next) = pending.take() else {
                        continue;
                    };
                    // A real X server timestamp fences intervening copies, even
                    // if the new owner reused the previous owner's window.
                    if next.expected != display.seq.load(Ordering::Acquire)
                        || next.result.is_disconnected()
                    {
                        continue;
                    }
                    c.set_selection_owner(id, a.CLIPBOARD, e.time)?;
                    if c.get_selection_owner(a.CLIPBOARD)?.reply()?.owner != id {
                        continue;
                    }
                    if next.private {
                        next.data.push((mime::PRIVATE, Arc::from([1u8])))
                    }
                    owner.expire(&c, true);
                    owner.data = next
                        .data
                        .into_iter()
                        .map(|(ty, data)| (mime::atom(a, ty), data))
                        .collect();
                    owner.since = e.time;
                    let _ = next.result.try_send(display.changed());
                }
                _ => {}
            }
        }
        c.flush()?;
        let mut fds = [
            PollFd::new(c.stream(), PollFlags::IN),
            PollFd::new(&signal, PollFlags::IN),
        ];
        let timeout = if again {
            Some(Duration::ZERO)
        } else if owner.transfers.is_empty() {
            None
        } else {
            Some(Duration::from_secs(1))
        };
        let timeout = timeout.map(|d| d.try_into().unwrap());
        if let Err(e) = poll(&mut fds, timeout.as_ref()) {
            if e == rustix::io::Errno::INTR {
                continue;
            }
            return Err(e.into());
        }
        if !fds[1].revents().is_empty() {
            if signal.read(&mut [0u8])? == 0 {
                break;
            }
            pending = rx.try_recv().ok();
            c.change_property8(PropMode::REPLACE, id, a.CLOCK, AtomEnum::INTEGER, &[0])?;
            c.flush()?;
        }
    }
    Ok(())
}
