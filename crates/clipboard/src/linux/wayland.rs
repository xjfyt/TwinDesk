//! Native data-control clipboard. No keyboard grab, focus emulation or
//! PRIMARY selection. A compositor without either protocol uses X11.
use super::{Contents, Desktop, Publish, mime, reader, sequence};
use crate::{Item, recent};
use anyhow::{Context, Result, ensure};
use rustix::{
    event::{PollFd, PollFlags, poll},
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    pipe::{PipeFlags, pipe_with},
};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop, event_created_child,
    protocol::{wl_callback, wl_registry, wl_seat::WlSeat},
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self as ext_device, ExtDataControlDeviceV1 as ExtDevice},
    ext_data_control_manager_v1::ExtDataControlManagerV1 as ExtManager,
    ext_data_control_offer_v1::{self as ext_offer, ExtDataControlOfferV1 as ExtOffer},
    ext_data_control_source_v1::{self as ext_source, ExtDataControlSourceV1 as ExtSource},
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self as wlr_device, ZwlrDataControlDeviceV1 as WlrDevice},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1 as WlrManager,
    zwlr_data_control_offer_v1::{self as wlr_offer, ZwlrDataControlOfferV1 as WlrOffer},
    zwlr_data_control_source_v1::{self as wlr_source, ZwlrDataControlSourceV1 as WlrSource},
};

enum Device {
    Ext(ExtManager, ExtDevice),
    Wlr(WlrManager, WlrDevice),
}
enum Offer {
    Ext(ExtOffer),
    Wlr(WlrOffer),
}
enum Source {
    Ext(ExtSource),
    Wlr(WlrSource),
}
type Formats = Mutex<Vec<String>>;
pub(super) type Selection = Arc<Mutex<Option<Selected>>>;
pub(super) struct Selected {
    offer: Offer,
    formats: Vec<String>,
    conn: Connection,
}
impl Drop for Selected {
    fn drop(&mut self) {
        match &self.offer {
            Offer::Ext(o) => o.destroy(),
            Offer::Wlr(o) => o.destroy(),
        }
    }
}

struct Sending {
    pipe: File,
    bytes: Arc<[u8]>,
    offset: usize,
    last: Instant,
}
impl Sending {
    fn advance(&mut self) -> bool {
        if self.last.elapsed() > Duration::from_secs(5) {
            return false;
        }
        let end = (self.offset + 64 * 1024).min(self.bytes.len());
        match self.pipe.write(&self.bytes[self.offset..end]) {
            Ok(0) => false,
            Ok(n) => {
                self.offset += n;
                self.last = Instant::now();
                self.offset < self.bytes.len()
            }
            Err(e) => matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ),
        }
    }
}

struct Owned {
    source: Source,
    data: Contents,
    pending: Option<flume::Sender<u64>>,
    sending: Vec<Sending>,
}
impl Drop for Owned {
    fn drop(&mut self) {
        match &self.source {
            Source::Ext(o) => o.destroy(),
            Source::Wlr(o) => o.destroy(),
        }
    }
}
impl Owned {
    fn send(&mut self, mime_type: &str, fd: OwnedFd) -> Result<()> {
        ensure!(self.sending.len() < 8);
        let (_, data) = self
            .data
            .iter()
            .find(|(t, _)| *t == mime_type)
            .context("unsupported format")?;
        fcntl_setfl(&fd, fcntl_getfl(&fd)? | OFlags::NONBLOCK)?;
        let mut tx = Sending {
            pipe: fd.into(),
            bytes: data.clone(),
            offset: 0,
            last: Instant::now(),
        };
        if tx.advance() {
            self.sending.push(tx)
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct State {
    desktop: Option<Arc<Desktop>>,
    // Reuse the session marker. XWayland can intern MIME names as X atoms
    // which live until the X server exits, even after the selection changes.
    marker: String,
    selection: Selection,
    seat: Option<u32>,
    ext: Option<u32>,
    wlr: Option<u32>,
    device: Option<Device>,
    owned: Option<Owned>,
    done: bool,
    finished: bool,
}
pub(super) struct Native {
    state: State,
    conn: Connection,
    queue: EventQueue<State>,
}
delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ignore ExtManager);
delegate_noop!(State: ignore WlrManager);

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        s: &mut Self,
        _: &wl_registry::WlRegistry,
        e: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            wl_registry::Event::Global {
                name, interface, ..
            } => {
                if interface == WlSeat::interface().name && s.seat.is_none() {
                    s.seat = Some(name)
                }
                if interface == ExtManager::interface().name {
                    s.ext = Some(name)
                }
                if interface == WlrManager::interface().name {
                    s.wlr = Some(name)
                }
            }
            wl_registry::Event::GlobalRemove { name } if s.seat == Some(name) => s.finished = true,
            _ => {}
        }
    }
}
impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        s: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.done = true;
    }
}

// These two protocols share selection semantics and differ in proxy types.
// Track offers per object. PRIMARY and CLIPBOARD may arrive interleaved.
macro_rules! protocol {
    ($kind:ident,$dev:ty,$device:ident,$offer:ty,$off:ident,$src:ty,$source:ident)=>{
        impl Dispatch<$dev,()> for State {
            event_created_child!(State,$dev, [0=>($offer, Formats::default())]);
            fn event(s:&mut Self,_:&$dev,e:$device::Event,_:&(),conn:&Connection,_:&QueueHandle<Self>) {
                match e {
                    $device::Event::Selection{id}=>{
                        let selected=id.map(|o|{
                            let formats=std::mem::take(&mut *o.data::<Formats>().unwrap().lock().unwrap());
                            Selected{offer:Offer::$kind(o),formats,conn:conn.clone()}
                        });
                        s.select(selected);
                    }
                    $device::Event::PrimarySelection{id:Some(o)}=>o.destroy(),
                    $device::Event::Finished=>s.finished=true,
                    _=>{}
                }
            }
        }
        impl Dispatch<$offer,Formats> for State {
            fn event(s:&mut Self,_:&$offer,e:$off::Event,types:&Formats,_:&Connection,_:&QueueHandle<Self>) {
                if let $off::Event::Offer{mime_type}=e
                    && (mime::known(&mime_type) || s.marker==mime_type){
                    let mut list=types.lock().unwrap();
                    if !list.contains(&mime_type){list.push(mime_type)}
                }
            }
        }
        impl Dispatch<$src,()> for State {
            fn event(s:&mut Self,proxy:&$src,e:$source::Event,_:&(),_:&Connection,_:&QueueHandle<Self>){
                let Some(owner)=&mut s.owned else {return};
                if !matches!(&owner.source,Source::$kind(source) if source==proxy){return}
                match e {
                    $source::Event::Cancelled=>s.owned=None,
                    $source::Event::Send{mime_type,fd}=>{let _=owner.send(&mime_type,fd);}
                    _=>{}
                }
            }
        }
    }
}
protocol!(
    Ext, ExtDevice, ext_device, ExtOffer, ext_offer, ExtSource, ext_source
);
protocol!(
    Wlr, WlrDevice, wlr_device, WlrOffer, wlr_offer, WlrSource, wlr_source
);

impl State {
    fn select(&mut self, selected: Option<Selected>) {
        let mut current = self.selection.lock().unwrap();
        *current = selected;
        // Do not treat the compositor's initial offer as a fresh local copy.
        if let Some(display) = &self.desktop {
            let n = display.changed();
            if let Some(owner) = &mut self.owned
                && let Some(reply) = owner.pending.take()
                && current
                    .as_ref()
                    .is_some_and(|sel| sel.formats.contains(&self.marker))
            {
                let _ = reply.try_send(n);
            }
        }
    }
    fn publish(&mut self, mut p: Publish, qh: &QueueHandle<Self>) {
        if p.result.is_disconnected()
            || self
                .desktop
                .as_ref()
                .is_none_or(|d| d.seq.load(Ordering::Acquire) != p.expected)
        {
            return;
        }
        if p.private {
            p.data.push((mime::PRIVATE, Arc::from([1u8])))
        }
        macro_rules! create {
            ($manager:expr,$device:expr,$kind:ident) => {{
                let src = $manager.create_data_source(qh, ());
                for (ty, _) in &p.data {
                    src.offer((*ty).into());
                }
                src.offer(self.marker.clone());
                $device.set_selection(Some(&src));
                Source::$kind(src)
            }};
        }
        let source = match self.device.as_ref().unwrap() {
            Device::Ext(m, d) => create!(m, d, Ext),
            Device::Wlr(m, d) => create!(m, d, Wlr),
        };
        self.owned = Some(Owned {
            source,
            data: p.data,
            pending: Some(p.result),
            sending: vec![],
        });
    }
    pub(super) fn connect() -> Result<Native> {
        // Do not consume a compositor fd inherited by the main GUI.
        ensure!(
            std::env::var_os("WAYLAND_DISPLAY").is_some()
                && std::env::var_os("WAYLAND_SOCKET").is_none()
        );
        let conn = Connection::connect_to_env()?;
        let queue = conn.new_event_queue();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut native = Native {
            conn,
            queue,
            state: State {
                marker: format!("application/x-twindesk-selection-{}", uuid::Uuid::new_v4()),
                ..State::default()
            },
        };
        let deadline = Instant::now() + Duration::from_millis(850);
        native.sync(deadline)?;
        let s = &mut native.state;
        let seat = registry.bind::<WlSeat, _, _>(s.seat.context("no seat")?, 1, &qh, ());
        s.device = Some(if let Some(name) = s.ext {
            let m = registry.bind::<ExtManager, _, _>(name, 1, &qh, ());
            let d = m.get_data_device(&seat, &qh, ());
            Device::Ext(m, d)
        } else {
            let m =
                registry.bind::<WlrManager, _, _>(s.wlr.context("no data control")?, 1, &qh, ());
            let d = m.get_data_device(&seat, &qh, ());
            Device::Wlr(m, d)
        });
        native.sync(deadline)?;
        Ok(native)
    }
}

impl Native {
    pub(super) fn selection(&self) -> Selection {
        self.state.selection.clone()
    }

    fn sync(&mut self, deadline: Instant) -> Result<()> {
        self.state.done = false;
        self.conn.display().sync(&self.queue.handle(), ());
        loop {
            self.queue.dispatch_pending(&mut self.state)?;
            ensure!(!self.state.finished && Instant::now() < deadline);
            if self.state.done {
                return Ok(());
            }
            self.conn.flush()?;
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            wait(&self.conn, deadline)?;
            guard.read()?;
        }
    }

    pub(super) fn serve(
        mut self,
        display: Arc<Desktop>,
        mut signal: UnixStream,
        rx: flume::Receiver<Publish>,
    ) -> Result<()> {
        self.state.desktop = Some(display.clone());
        let mut pending = None;
        while display.seq.load(Ordering::Acquire) != 0 {
            self.queue.dispatch_pending(&mut self.state)?;
            if self.state.finished {
                break;
            }
            if let Some(p) = pending.take() {
                self.state.publish(p, &self.queue.handle())
            }
            self.conn.flush()?;
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let mut fds = Vec::with_capacity(10);
            fds.push(PollFd::new(&self.conn, PollFlags::IN));
            fds.push(PollFd::new(&signal, PollFlags::IN));
            if let Some(owner) = &self.state.owned {
                for tx in &owner.sending {
                    fds.push(PollFd::new(&tx.pipe, PollFlags::OUT))
                }
            }
            // No timer while idle. An unresponsive reader gets at most five seconds.
            let timeout = (fds.len() > 2).then(|| Duration::from_secs(1).try_into().unwrap());
            if let Err(e) = poll(&mut fds, timeout.as_ref()) {
                if e == rustix::io::Errno::INTR {
                    continue;
                }
                return Err(e.into());
            }
            let ready = !fds[0].revents().is_empty();
            let command = !fds[1].revents().is_empty();
            drop(fds);
            if ready {
                guard.read()?;
            } else {
                drop(guard)
            }
            if command {
                if signal.read(&mut [0u8])? == 0 {
                    break;
                }
                pending = rx.try_recv().ok();
            }
            if let Some(owner) = &mut self.state.owned {
                owner.sending.retain_mut(Sending::advance);
            }
        }
        Ok(())
    }
}

fn wait(fd: &impl AsFd, deadline: Instant) -> Result<()> {
    let mut pollfd = [PollFd::new(fd, PollFlags::IN)];
    let timeout = deadline
        .checked_duration_since(Instant::now())
        .context("clipboard timed out")?
        .try_into()?;
    ensure!(poll(&mut pollfd, Some(&timeout))? > 0);
    Ok(())
}

fn receive(
    selection: &Selection,
    expected: u64,
    ty: &str,
    limit: usize,
    deadline: Instant,
) -> Result<Vec<u8>> {
    let (read, write) = pipe_with(PipeFlags::CLOEXEC)?;
    {
        let guard = selection.lock().unwrap();
        let selected = guard.as_ref().context("clipboard changed")?;
        ensure!(sequence() == Some(expected));
        match &selected.offer {
            Offer::Ext(o) => o.receive(ty.to_owned(), write.as_fd()),
            Offer::Wlr(o) => o.receive(ty.to_owned(), write.as_fd()),
        }
        selected.conn.flush()?;
    }
    drop(write);
    let mut file = File::from(read);
    let mut bytes = Vec::new();
    let mut block = [0u8; 32 * 1024];
    loop {
        wait(&file, deadline)?;
        let n = file.read(&mut block)?;
        ensure!(sequence() == Some(expected) && n <= limit - bytes.len());
        if n == 0 {
            return Ok(bytes);
        }
        bytes.extend_from_slice(&block[..n]);
    }
}

pub(super) fn read(
    selection: &Selection,
    expected: u64,
    pictures: bool,
    files: bool,
    settings: &recent::Settings,
) -> Result<Option<Item>> {
    // Neither data-control protocol authenticates the source application.
    if !settings.skip_apps.is_empty() {
        return Ok(None);
    }
    let Some(formats) = selection
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.formats.clone())
    else {
        return Ok(None);
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    reader::decode(
        pictures,
        files,
        settings,
        |ty| formats.iter().any(|t| t == ty),
        |ty, limit| receive(selection, expected, ty, limit, deadline),
    )
}
