//! A locally selected USB null-modem / CDC bridge. Neither a peer nor a
//! saved profile can supply a device path. Scanning never opens a port.
use anyhow::{Context, Result, ensure};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_serial::{SerialPortBuilderExt, UsbPortInfo};

pub(super) trait Stream: AsyncRead + AsyncWrite + Send + Sync + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Sync + Unpin> Stream for T {}

// Unix mio-serial flush calls tcdrain, which can block the only reactor
// thread until a USB driver drains its entire hardware queue. Writes on
// this unbuffered handle already submit bytes to the kernel.
struct Cable(tokio_serial::SerialStream);

impl AsyncRead for Cable {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Cable {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        #[cfg(unix)]
        {
            let _ = cx;
            std::task::Poll::Ready(Ok(()))
        }
        #[cfg(windows)]
        std::pin::Pin::new(&mut self.get_mut().0).poll_flush(cx)
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        self.poll_flush(cx)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Port {
    path: String,
    // The local gadget endpoint has no external USB device descriptor.
    info: Option<UsbPortInfo>,
    #[cfg(target_os = "linux")]
    node: (u64, u64),
}

impl Port {
    pub fn label(&self) -> String {
        let Some(info) = &self.info else {
            return format!("{} · USB Gadget", self.path);
        };
        let product = crate::display_name(info.product.as_deref().unwrap_or_default(), "USB");
        format!("{} · {}", self.path, product)
    }
}

pub fn ports() -> Result<Vec<Port>> {
    #[cfg(target_os = "linux")]
    let mut ports = linux::scan().context("无法读取 USB 串口列表")?;
    #[cfg(not(target_os = "linux"))]
    let mut ports = Vec::new();
    #[cfg(not(target_os = "linux"))]
    for device in tokio_serial::available_ports().context("无法读取 USB 串口列表")? {
        // macOS lists both dial-in and call-out names for the same device.
        if let tokio_serial::SerialPortType::UsbPort(info) = device.port_type
            && (!cfg!(target_os = "macos") || device.port_name.starts_with("/dev/cu."))
        {
            ports.push(Port {
                path: device.port_name,
                info: Some(info),
            });
        }
    }
    ports.sort_by(|a, b| a.path.cmp(&b.path));
    ports.dedup_by(|a, b| a.path == b.path);
    ports.truncate(32);
    Ok(ports)
}

#[cfg(any(target_os = "linux", test))]
fn gadget_name(name: &str) -> bool {
    name.strip_prefix("ttyGS")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

// Without libudev the serialport crate requires a "device" link at a
// particular depth. ttyGS has none, and extra adapter layers can hide the
// USB interface. Use the kernel's tty class and actual USB ancestry instead.
#[cfg(target_os = "linux")]
mod linux {
    use super::{Port, UsbPortInfo, gadget_name};
    use std::{
        fs,
        os::{
            fd::AsRawFd,
            unix::fs::{FileTypeExt, MetadataExt},
        },
        path::Path,
    };

    fn node(meta: fs::Metadata) -> Option<(u64, u64)> {
        meta.file_type()
            .is_char_device()
            .then(|| (meta.rdev(), meta.ino()))
    }

    pub(super) fn matches_open(stream: &tokio_serial::SerialStream, expected: (u64, u64)) -> bool {
        fs::metadata(format!("/proc/self/fd/{}", stream.as_raw_fd()))
            .ok()
            .and_then(node)
            == Some(expected)
    }

    fn descriptor(tty: &Path, sys: &Path) -> Option<UsbPortInfo> {
        let devices = sys.join("devices");
        let interface = tty
            .ancestors()
            .take_while(|dir| dir.starts_with(&devices))
            .find(|dir| {
                dir.join("bInterfaceNumber").is_file()
                    && dir
                        .join("subsystem")
                        .canonicalize()
                        .is_ok_and(|bus| bus == sys.join("bus/usb"))
            })?;
        let device = interface.parent()?;
        let attr = |key| {
            fs::read_to_string(device.join(key))
                .ok()
                .map(|s| s.trim().to_owned())
        };
        Some(UsbPortInfo {
            vid: u16::from_str_radix(&attr("idVendor")?, 16).ok()?,
            pid: u16::from_str_radix(&attr("idProduct")?, 16).ok()?,
            serial_number: attr("serial"),
            manufacturer: attr("manufacturer"),
            product: attr("product"),
        })
    }

    fn port(entry: fs::DirEntry) -> Option<Port> {
        let name = entry.file_name();
        let name = name.to_str()?;
        let tty = entry.path().canonicalize().ok()?;
        if !tty.starts_with("/sys/devices") || tty.file_name()?.to_str()? != name {
            return None;
        }
        let path = format!("/dev/{name}");
        // Do not follow user-created aliases. ttyGS uses a dynamic major,
        // so verify the actual character device against the kernel's pair.
        let node = node(fs::symlink_metadata(&path).ok()?)?;
        let dev = fs::read_to_string(tty.join("dev")).ok()?;
        if dev.trim() != format!("{}:{}", libc::major(node.0), libc::minor(node.0)) {
            return None;
        }
        let info = if gadget_name(name) {
            None
        } else {
            Some(descriptor(&tty, Path::new("/sys"))?)
        };
        Some(Port { path, info, node })
    }

    pub(super) fn scan() -> std::io::Result<Vec<Port>> {
        Ok(fs::read_dir("/sys/class/tty")?
            .flatten()
            .filter_map(port)
            .collect())
    }

    #[test]
    fn recognizes_nested_adapters_only_under_usb_interfaces() {
        let temp = tempfile::tempdir().unwrap();
        let sys = temp.path().canonicalize().unwrap();
        let device = sys.join("devices/usb1/1-2");
        let interface = device.join("1-2:1.0");
        let tty = interface.join("adapter/ttyUSB0/tty/ttyUSB0");
        fs::create_dir_all(&tty).unwrap();
        fs::create_dir_all(sys.join("bus/usb")).unwrap();
        fs::write(device.join("idVendor"), b"1234\n").unwrap();
        fs::write(device.join("idProduct"), b"00ab\n").unwrap();
        fs::write(interface.join("bInterfaceNumber"), b"00\n").unwrap();
        assert!(descriptor(&tty, &sys).is_none());
        std::os::unix::fs::symlink(sys.join("bus/usb"), interface.join("subsystem")).unwrap();
        let info = descriptor(&tty, &sys).unwrap();
        assert_eq!((info.vid, info.pid), (0x1234, 0xab));
    }

    #[test]
    fn plain_files_and_device_aliases_are_not_serial_endpoints() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("ttyGS0");
        fs::write(&path, b"").unwrap();
        assert!(node(fs::symlink_metadata(path).unwrap()).is_none());
        let alias = temp.path().join("ttyGS1");
        std::os::unix::fs::symlink("/dev/null", &alias).unwrap();
        assert!(node(fs::symlink_metadata(alias).unwrap()).is_none());
    }
}

/// Explicit choice for native USB endpoints without an intervening UART.
/// This is a local scheduling mode, never the B0 hang-up line setting.
pub const CDC_NATIVE: u32 = 0;
pub const RATES: [u32; 4] = [921_600, 115_200, 3_000_000, CDC_NATIVE];

fn line_rate(rate: u32) -> u32 {
    if rate == CDC_NATIVE { 115_200 } else { rate }
}

pub(super) fn slice_size(rate: u32) -> usize {
    if rate == CDC_NATIVE {
        1500
    } else {
        // 8N1: about five milliseconds per slice, plus framing.
        (rate as usize / 2000).clamp(96, 1500)
    }
}

pub struct Request {
    port: Port,
    pub(super) guest: bool,
    pub(super) rate: u32,
    #[cfg(test)]
    simulated: Option<Box<dyn Stream>>,
}

impl Request {
    pub fn new(port: Port, guest: bool, rate: u32) -> Self {
        Self {
            port,
            guest,
            rate,
            #[cfg(test)]
            simulated: None,
        }
    }

    pub(super) async fn open(self) -> Result<Box<dyn Stream>> {
        ensure!(RATES.contains(&self.rate), "不支持此 USB 串口速率");
        #[cfg(test)]
        if let Some(stream) = self.simulated {
            return Ok(stream);
        }
        tokio::task::spawn_blocking(move || {
            ensure!(ports()?.contains(&self.port), "USB 串口已变化，请重新扫描");
            let stream = tokio_serial::new(&self.port.path, line_rate(self.rate))
                .flow_control(tokio_serial::FlowControl::None)
                .open_native_async()
                .context("无法打开 USB 串口，请检查驱动、权限和端口占用")?;
            #[cfg(target_os = "linux")]
            ensure!(
                linux::matches_open(&stream, self.port.node),
                "USB 串口已变化，请重新扫描"
            );
            Ok(Box::new(Cable(stream)) as Box<dyn Stream>)
        })
        .await
        .context("USB 串口任务已停止")?
    }
}

// USB has one ordered TLS stream and no independent input lane. Split only
// bulk frames so heartbeat and input can pass between slices. "TU" cannot
// collide with the normal "RB" binary header. No extra framing on TCP.
use tokio_tungstenite::tungstenite::Message;
const HEADER: &[u8] = b"TU";
const BINARY: u8 = 1;
const LAST: u8 = 2;

pub(super) struct Parts {
    frame: Message,
    offset: usize,
    size: usize,
    rate: u32,
    pub next: tokio::time::Instant,
}

impl Parts {
    pub fn new(frame: Message, rate: u32) -> Self {
        Self {
            frame,
            offset: 0,
            size: slice_size(rate),
            rate,
            next: tokio::time::Instant::now(),
        }
    }

    pub fn take(&mut self) -> (Message, bool) {
        let raw: &[u8] = match &self.frame {
            Message::Binary(b) => b,
            Message::Text(t) => t.as_bytes(),
            _ => unreachable!(),
        };
        let end = (self.offset + self.size).min(raw.len());
        let last = end == raw.len();
        let mut part = Vec::with_capacity(end - self.offset + 3);
        part.extend_from_slice(HEADER);
        part.push(u8::from(self.frame.is_binary()) | if last { LAST } else { 0 });
        part.extend_from_slice(&raw[self.offset..end]);
        self.offset = end;
        // Some drivers buffer many writes. Pace large frames even when the
        // host-side write completes immediately, without delaying input.
        self.next = tokio::time::Instant::now();
        if self.rate != CDC_NATIVE {
            self.next += std::time::Duration::from_secs_f64(
                (part.len() + 32) as f64 * 10. / f64::from(self.rate),
            );
        }
        (Message::Binary(part.into()), last)
    }
}

#[derive(Default)]
pub(super) struct Assembly {
    binary: Option<bool>,
    bytes: Vec<u8>,
}

impl Assembly {
    pub fn push(&mut self, frame: Message) -> Result<Option<Message>> {
        let Message::Binary(data) = &frame else {
            return Ok(Some(frame));
        };
        if !data.starts_with(HEADER) {
            return Ok(Some(frame));
        }
        ensure!(
            (4..=1503).contains(&data.len()) && data[2] <= 3,
            "USB 分片无效"
        );
        let binary = data[2] & BINARY != 0;
        ensure!(
            *self.binary.get_or_insert(binary) == binary,
            "USB 分片类型不一致"
        );
        ensure!(
            self.bytes.len() + data.len() - 3 <= super::wire::MAX_PAYLOAD,
            "USB 消息过大"
        );
        self.bytes.extend_from_slice(&data[3..]);
        if data[2] & LAST == 0 {
            return Ok(None);
        }
        self.binary = None;
        let bytes = std::mem::take(&mut self.bytes);
        Ok(Some(if binary {
            Message::Binary(bytes.into())
        } else {
            Message::Text(String::from_utf8(bytes).context("无效的 USB 文本")?.into())
        }))
    }
}

#[cfg(test)]
impl Request {
    pub(super) fn simulated(guest: bool, stream: impl Stream + 'static) -> Self {
        Self {
            port: Port {
                path: String::new(),
                info: None,
                #[cfg(target_os = "linux")]
                node: (0, 0),
            },
            guest,
            rate: RATES[0],
            simulated: Some(Box::new(stream)),
        }
    }
}

#[test]
fn gadget_ttys_have_a_numeric_kernel_index() {
    assert!(gadget_name("ttyGS0") && gadget_name("ttyGS12"));
    for name in [
        "ttyGS",
        "ttyGS/1",
        "ttyGS0-extra",
        "ttyS0",
        "ttyUSB0",
        "ttyACM0",
    ] {
        assert!(!gadget_name(name));
    }
}

#[test]
fn native_cdc_preserves_tu_framing_without_uart_pacing() {
    assert_eq!(RATES[0], 921_600);
    assert_eq!(line_rate(CDC_NATIVE), 115_200);
    assert_eq!(slice_size(921_600), 460);
    let frame = Message::Binary(vec![42; 3001].into());
    let mut parts = Parts::new(frame.clone(), CDC_NATIVE);
    let mut assembly = Assembly::default();
    for len in [1503, 1503, 4] {
        let (piece, last) = parts.take();
        assert_eq!(piece.len(), len);
        assert!(parts.next <= tokio::time::Instant::now());
        assert_eq!(assembly.push(piece).unwrap(), last.then(|| frame.clone()));
    }
}

#[test]
fn serial_fragments_preserve_interleaved_input_and_reject_changed_types() {
    let mut assembly = Assembly::default();
    let text = Message::Text("文件 abc".repeat(600).into());
    let mut parts = Parts::new(text.clone(), 115_200);
    let key = Message::Binary(b"RB".to_vec().into());
    loop {
        let (part, last) = parts.take();
        let result = assembly.push(part).unwrap();
        if last {
            assert_eq!(result, Some(text));
            break;
        }
        assert!(result.is_none());
        assert_eq!(assembly.push(key.clone()).unwrap(), Some(key.clone()));
    }
    assert!(
        assembly
            .push(Message::Binary(b"TU\x00a".to_vec().into()))
            .unwrap()
            .is_none()
    );
    assert!(
        assembly
            .push(Message::Binary(b"TU\x03b".to_vec().into()))
            .is_err()
    );
}

#[cfg(all(test, unix))]
#[tokio::test(flavor = "current_thread")]
async fn tls_and_websocket_over_a_serial_pty_pair() {
    use super::{store::Store, wire};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let (left, right) = tokio_serial::SerialStream::pair().unwrap();
    let hello = serde_json::json!({"t":"pair.start","v":1});
    let send = async {
        let (mut socket, fp) = wire::usb_guest(Box::new(Cable(right)), Some(store.fp))
            .await
            .unwrap();
        assert_eq!(fp, store.fp);
        wire::send(&mut socket, &hello).await.unwrap();
        assert_eq!(
            wire::recv(&mut socket, false).await.unwrap()["t"],
            "pair.nonce"
        );
    };
    let listen = async {
        let (mut socket, first) = wire::usb_host(Box::new(Cable(left)), &store).await.unwrap();
        assert_eq!(first, hello);
        assert!(wire::tcp(&socket).is_none());
        wire::send(&mut socket, &serde_json::json!({"t":"pair.nonce"}))
            .await
            .unwrap();
        let _ = wire::recv(&mut socket, false).await;
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(listen, send);
    })
    .await
    .unwrap();
}
