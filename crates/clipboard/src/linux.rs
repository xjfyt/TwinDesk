//! X11 CLIPBOARD only. The paste service owns its X connection. The
//! session worker converts a selection on demand, never on a timer.
use crate::{ClipResult, Item, MAX_TEXT, READ_FAILED, TOO_LARGE, WRITE_FAILED, picture, recent};
use anyhow::{Result, ensure};
use rustix::event::{PollFd, PollFlags, poll};
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use x11rb::{
    CURRENT_TIME, NONE,
    connection::Connection,
    protocol::{
        Event,
        xfixes::{ConnectionExt as _, SelectionEventMask},
        xproto::*,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

#[path = "linux/files.rs"]
mod files;
#[path = "linux/owner.rs"]
mod owner;
#[path = "linux/reader.rs"]
mod reader;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        CLIPBOARD, TARGETS, TIMESTAMP, INCR, UTF8_STRING, TEXT,
        PLAIN: b"text/plain", UTF8: b"text/plain;charset=utf-8",
        PNG: b"image/png", JPEG: b"image/jpeg",
        GNOME: b"x-special/gnome-copied-files", URIS: b"text/uri-list",
        KDE: b"application/x-kde-cutselection",
        SECRET: b"x-kde-passwordManagerHint",
        SENSITIVE: b"application/x-kde-passwordManagerHint",
        PRIVATE: b"application/x-twindesk-private",
        DATA: b"_TWINDESK_SELECTION", CLOCK: b"_TWINDESK_CLOCK",
    }
}

fn window(c: &RustConnection, screen: usize) -> Result<Window> {
    let id = c.generate_id()?;
    c.create_window(
        0,
        id,
        c.setup().roots[screen].root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?
    .check()?;
    Ok(id)
}

type Contents = Vec<(Atom, Arc<[u8]>)>;
struct Publish {
    expected: u64,
    private: bool,
    data: Contents,
    result: flume::Sender<u64>,
}

struct Desktop {
    atoms: Atoms,
    seq: AtomicU64,
    queue: flume::Sender<Publish>,
    wake: UnixStream,
}

// The runtime's file worker also snapshots the sequence. It must not open
// another X connection or fetch any content. Only the primary session owns it.
static CURRENT: Mutex<Weak<Desktop>> = Mutex::new(Weak::new());
fn desktop() -> Option<Arc<Desktop>> {
    CURRENT.lock().ok()?.upgrade()
}
pub fn sequence() -> Option<u64> {
    let n = desktop()?.seq.load(Ordering::Acquire);
    (n != 0).then_some(n)
}

pub(super) struct Service(Arc<Desktop>, Option<thread::JoinHandle<()>>);
impl Drop for Service {
    fn drop(&mut self) {
        self.0.seq.store(0, Ordering::Release);
        let _ = self.0.wake.shutdown(std::net::Shutdown::Both);
        if let Some(thread) = self.1.take() {
            let _ = thread.join();
        }
    }
}

pub(super) fn start() -> Result<Service> {
    let mut current = CURRENT.lock().unwrap();
    ensure!(current.upgrade().is_none());
    let (c, screen) = x11rb::connect(None)?;
    let id = window(&c, screen)?;
    let atoms = Atoms::new(&c)?.reply()?;
    ensure!(c.xfixes_query_version(5, 0)?.reply()?.major_version >= 2);
    c.xfixes_select_selection_input(
        id,
        atoms.CLIPBOARD,
        SelectionEventMask::SET_SELECTION_OWNER
            | SelectionEventMask::SELECTION_CLIENT_CLOSE
            | SelectionEventMask::SELECTION_WINDOW_DESTROY,
    )?
    .check()?;
    let (queue, rx) = flume::bounded(1);
    let (wake, signal) = UnixStream::pair()?;
    let display = Arc::new(Desktop {
        atoms,
        seq: AtomicU64::new(1),
        queue,
        wake,
    });
    let shared = display.clone();
    let handle = thread::Builder::new()
        .name("clipboard-x11".into())
        .spawn(move || {
            let _ = owner::serve(c, id, &shared, signal, rx);
            shared.seq.store(0, Ordering::Release);
        })?;
    *current = Arc::downgrade(&display);
    Ok(Service(display, Some(handle)))
}

pub(super) fn excluded(settings: &recent::Settings) -> bool {
    reader::excluded(settings).unwrap_or(true)
}

pub(super) fn read(
    pictures: bool,
    files: bool,
    _: bool,
    expected: u64,
    settings: &recent::Settings,
) -> ClipResult<Option<(Item, u64)>> {
    let display = desktop().ok_or(READ_FAILED)?;
    if sequence() != Some(expected) {
        return Ok(None);
    }
    let item = reader::read(&display.atoms, pictures, files, settings).map_err(|_| READ_FAILED)?;
    Ok(item
        .filter(|_| sequence() == Some(expected))
        .map(|i| (i, expected)))
}

pub(super) fn write(
    item: Item,
    private: bool,
    allowed: impl FnOnce() -> ClipResult<()>,
) -> ClipResult<Option<u64>> {
    let display = desktop().ok_or(WRITE_FAILED)?;
    let a = &display.atoms;
    let expected = sequence().ok_or(WRITE_FAILED)?;
    let data = match item {
        Item::Text(text) => {
            let bytes: Arc<[u8]> = text.into_bytes().into();
            vec![
                (a.UTF8_STRING, bytes.clone()),
                (a.UTF8, bytes.clone()),
                (a.TEXT, bytes.clone()),
                (a.PLAIN, bytes),
            ]
        }
        Item::Image(image) => vec![(a.PNG, picture::for_system(&image)?.into())],
        Item::Files(paths) => files::formats(a, &paths)?,
    };
    allowed()?;
    let (result, reply) = flume::bounded(1);
    display
        .queue
        .try_send(Publish {
            expected,
            private,
            data,
            result,
        })
        .map_err(|_| WRITE_FAILED)?;
    (&display.wake).write_all(&[1]).map_err(|_| WRITE_FAILED)?;
    let n = reply
        .recv_timeout(Duration::from_secs(1))
        .map_err(|_| WRITE_FAILED)?;
    if sequence() != Some(n) {
        return Err(WRITE_FAILED);
    }
    Ok(Some(n))
}

#[test]
#[ignore = "requires an isolated Xvfb display"]
fn x11_selection_round_trip() {
    assert_eq!(std::env::var("TWINDESK_TEST_XVFB").as_deref(), Ok("1"));
    let service = start().unwrap();
    let settings = recent::Settings::default();
    let fetch = |seq| {
        read(true, true, false, seq, &settings)
            .unwrap()
            .map(|x| x.0)
    };
    let publish = |item, private| write(item, private, || Ok(())).unwrap().unwrap();
    let text = "中文🙂".repeat(16000);
    let seq = publish(Item::Text(text.clone()), false);
    assert!(matches!(fetch(seq),Some(Item::Text(s)) if s==text));
    let image = image::RgbaImage::from_pixel(72, 50, image::Rgba([23, 85, 32, 112]));
    let next = publish(Item::Image(image.clone()), false);
    assert!(fetch(seq).is_none());
    assert!(matches!(fetch(next),Some(Item::Image(i)) if i==image));
    let paths = vec![std::path::PathBuf::from("/tmp/TwinDesk #测试.png")];
    let n = publish(Item::Files(paths.clone()), false);
    assert!(matches!(fetch(n),Some(Item::Files(actual)) if actual==paths));
    let private = publish(Item::Text("private".into()), true);
    assert!(fetch(private).is_none());
    drop(service);
    assert!(sequence().is_none());
}
