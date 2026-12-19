//! One clipboard for the active desktop session. Prefer native Wayland
//! data control when offered, otherwise use X11 (including XWayland).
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

#[path = "linux/wayland.rs"]
mod wayland;

// Share one format allowlist, size limits and privacy policy across transports.
macro_rules! formats {
    ($($field:ident => $name:literal),+ $(,)?) => {
        x11rb::atom_manager! {
            pub Atoms: AtomsCookie {
                CLIPBOARD, TARGETS, TIMESTAMP, INCR,
                DATA: b"_TWINDESK_SELECTION", CLOCK: b"_TWINDESK_CLOCK",
                $($field: $name.as_bytes(),)*
            }
        }
        mod mime {
            $(pub(super) const $field:&str=$name;)*
            pub(super) fn atom(a:&super::Atoms,name:&str)->super::Atom {
                match name { $($name=>a.$field,)* _=>super::NONE }
            }
            pub(super) fn known(name:&str)->bool {matches!(name, $($name)|*)}
        }
    }
}
formats! {
    UTF8_STRING=>"UTF8_STRING", TEXT=>"TEXT",
    PLAIN=>"text/plain", UTF8=>"text/plain;charset=utf-8",
    PNG=>"image/png", JPEG=>"image/jpeg", JPG=>"image/jpg",
    UTF8_CAPS=>"text/plain;charset=UTF-8", GNOME=>"x-special/gnome-copied-files",
    URIS=>"text/uri-list", KDE=>"application/x-kde-cutselection",
    SECRET=>"x-kde-passwordManagerHint", SENSITIVE=>"application/x-kde-passwordManagerHint",
    PRIVATE=>"application/x-twindesk-private",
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

type Contents = Vec<(&'static str, Arc<[u8]>)>;
struct Publish {
    expected: u64,
    private: bool,
    data: Contents,
    result: flume::Sender<u64>,
}

enum Backend {
    X11(Atoms),
    Wayland(wayland::Selection),
}
struct Desktop {
    backend: Backend,
    seq: AtomicU64,
    queue: flume::Sender<Publish>,
    wake: UnixStream,
    changes: Mutex<Vec<flume::Sender<()>>>,
}

// The runtime's file worker also snapshots the sequence. It must not open
// another X connection or fetch any content. The primary and an authorized
// tablet share the owner until the last clipboard worker exits.
static CURRENT: Mutex<Weak<Service>> = Mutex::new(Weak::new());
fn desktop() -> Option<Arc<Desktop>> {
    let service = CURRENT.lock().ok()?.upgrade()?;
    Some(service.0.clone())
}
pub fn sequence() -> Option<u64> {
    let n = desktop()?.seq.load(Ordering::Acquire);
    (n != 0).then_some(n)
}

impl Desktop {
    fn notify(&self) {
        self.changes
            .lock()
            .unwrap()
            .retain(|tx| !matches!(tx.try_send(()), Err(flume::TrySendError::Disconnected(_))));
    }

    fn changed(&self) -> u64 {
        let seq = self.seq.fetch_add(1, Ordering::AcqRel) + 1;
        self.notify();
        seq
    }
}
pub(super) fn changes() -> flume::Receiver<()> {
    let display = desktop().expect("clipboard worker must have an active service");
    // Each observer needs its own coalescing wake-up. Cloned flume receivers
    // would compete for changes and delay one of the sessions.
    let (tx, rx) = flume::bounded(1);
    let mut changes = display.changes.lock().unwrap();
    changes.retain(|tx| !tx.is_disconnected());
    changes.push(tx);
    rx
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

impl Service {
    pub(super) fn status(&self) -> &'static str {
        match self.0.backend {
            Backend::Wayland(_) => "已连接原生 Wayland 剪贴板",
            Backend::X11(_) => "已连接 X11 剪贴板",
        }
    }
}
type ServiceLoop = Box<dyn FnOnce(Arc<Desktop>) -> Result<()> + Send>;
pub(super) fn start() -> Result<Arc<Service>> {
    let mut current = CURRENT.lock().unwrap();
    if let Some(service) = current.upgrade() {
        return Ok(service);
    }
    let (queue, rx) = flume::bounded(1);
    let (wake, signal) = UnixStream::pair()?;
    let (backend, run): (_, ServiceLoop) = if let Ok(native) = wayland::State::connect() {
        (
            Backend::Wayland(native.selection()),
            Box::new(move |display| native.serve(display, signal, rx)),
        )
    } else {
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
        (
            Backend::X11(atoms),
            Box::new(move |display| owner::serve(c, id, &display, signal, rx)),
        )
    };
    let display = Arc::new(Desktop {
        backend,
        seq: AtomicU64::new(1),
        queue,
        wake,
        changes: Mutex::new(Vec::new()),
    });
    let shared = display.clone();
    let handle = thread::Builder::new()
        .name("clipboard-linux".into())
        .spawn(move || {
            let _ = run(shared.clone());
            shared.seq.store(0, Ordering::Release);
            shared.notify();
            if let Backend::Wayland(selection) = &shared.backend {
                selection.lock().unwrap().take();
            }
        })?;
    let service = Arc::new(Service(display, Some(handle)));
    *current = Arc::downgrade(&service);
    Ok(service)
}

pub(super) fn excluded(settings: &recent::Settings) -> bool {
    let Some(display) = desktop() else {
        return true;
    };
    match &display.backend {
        Backend::X11(a) => reader::excluded(a, settings).unwrap_or(true),
        Backend::Wayland(_) => !settings.skip_apps.is_empty(),
    }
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
    let item = match &display.backend {
        Backend::X11(a) => reader::read(a, pictures, files, settings),
        Backend::Wayland(s) => wayland::read(s, expected, pictures, files, settings),
    }
    .map_err(|_| READ_FAILED)?;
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
    let expected = sequence().ok_or(WRITE_FAILED)?;
    let data = match item {
        Item::Text(text) => {
            let bytes: Arc<[u8]> = text.into_bytes().into();
            vec![
                (mime::UTF8_STRING, bytes.clone()),
                (mime::UTF8, bytes.clone()),
                (mime::TEXT, bytes.clone()),
                (mime::PLAIN, bytes),
            ]
        }
        Item::Image(image) => vec![(mime::PNG, picture::for_system(&image)?.into())],
        Item::Files(paths) => files::formats(&paths)?,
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
    assert!(std::env::var_os("WAYLAND_DISPLAY").is_none());
    selection_round_trip(false);
}

#[test]
#[ignore = "requires an isolated Wayland compositor with data-control"]
fn wayland_selection_round_trip() {
    assert_eq!(std::env::var("TWINDESK_TEST_WAYLAND").as_deref(), Ok("1"));
    assert!(std::env::var_os("DISPLAY").is_none());
    selection_round_trip(true);
}

#[cfg(test)]
fn selection_round_trip(native: bool) {
    let service = start().unwrap();
    let tablet = start().unwrap();
    assert!(Arc::ptr_eq(&service, &tablet));
    let first = changes();
    let second = changes();
    assert_eq!(matches!(service.0.backend, Backend::Wayland(_)), native);
    let settings = recent::Settings::default();
    let fetch = |seq| {
        read(true, true, false, seq, &settings)
            .unwrap()
            .map(|x| x.0)
    };
    let publish = |item, private| write(item, private, || Ok(())).unwrap().unwrap();
    let text = "中文🙂".repeat(16000);
    let seq = publish(Item::Text(text.clone()), false);
    assert!(first.try_recv().is_ok() && second.try_recv().is_ok());
    drop(tablet);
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
