//! WSS framing, TLS proof of key possession and bounded inbound handshakes.
mod lists;

use super::binary::Format;
use super::store::{Store, sha256};
use anyhow::{Context, Result, anyhow, bail, ensure};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error as TlsError, ServerConfig,
    SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{self, WebPkiSupportedAlgorithms, aws_lc_rs::default_provider},
    pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::ParsedCertificate,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    net::{Ipv4Addr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::AsyncBufReadExt,
    net::{TcpListener, TcpSocket, TcpStream},
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async_with_config, client_async_with_config,
    tungstenite::{
        Error as WsError, Message,
        error::ProtocolError,
        handshake::server::{ErrorResponse, Request, Response},
        protocol::{CloseFrame, WebSocketConfig, frame::coding::CloseCode},
    },
};

const OPEN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PENDING: usize = 8;
pub(super) const MAX_PAYLOAD: usize = 16 * 1024 * 1024;
const MAX_AUTH: usize = 16 * 1024;
const MAX_FILE_MESSAGE: usize = 128 * 1024;
const MAX_PNG_BASE64: usize = (10_usize * 1024 * 1024).div_ceil(3) * 4;

#[derive(Debug)]
pub(super) struct Interrupted;
impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("网络连接中断")
    }
}
impl std::error::Error for Interrupted {}
#[derive(Debug)]
pub(super) struct Restarting;
impl std::fmt::Display for Restarting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("对方正在重启或更改服务")
    }
}
#[derive(Debug)]
pub(super) struct Asleep;
impl std::fmt::Display for Asleep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("对方设备正在休眠")
    }
}
impl std::error::Error for Asleep {}
pub(super) const SILENCE: Duration = Duration::from_secs(8);

// Only transport failures are eligible for redial. A filesystem error or a
// blocked local consumer can also surface as io::Error or Elapsed.
fn socket_error(err: WsError) -> anyhow::Error {
    match err {
        WsError::Io(_)
        | WsError::Protocol(
            ProtocolError::ResetWithoutClosingHandshake | ProtocolError::HandshakeIncomplete,
        ) => Interrupted.into(),
        WsError::Capacity(_) => anyhow!("对方发送的消息过大"),
        _ => anyhow!("连接协议错误"),
    }
}

pub(super) type Channel = tokio_util::either::Either<TcpStream, Box<dyn super::usb::Stream>>;
pub(super) type Socket = WebSocketStream<TlsStream<Channel>>;

pub(super) fn tcp(socket: &Socket) -> Option<&TcpStream> {
    match socket.get_ref().get_ref().0 {
        Channel::Left(tcp) => Some(tcp),
        Channel::Right(_) => None,
    }
}

// v1 uses self-signed certificates. On first contact the authenticated identity
// is established by comparing the SAS (which includes the DER fingerprint).
// Thereafter the pin, not the network address or discovery data, is authoritative.
#[derive(Debug)]
struct Verifier {
    pin: Option<[u8; 32]>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        ParsedCertificate::try_from(leaf)?;
        if self.pin.is_some_and(|pin| sha256(leaf.as_ref()) != pin) {
            return Err(CertificateError::ApplicationVerificationFailure.into());
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        crypto::verify_tls12_signature(message, cert, sig, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        crypto::verify_tls13_signature(message, cert, sig, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

fn options() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(16 * 1024)
        .write_buffer_size(16 * 1024)
        .max_write_buffer_size(MAX_PAYLOAD + 64 * 1024)
        .max_message_size(Some(MAX_PAYLOAD))
        .max_frame_size(Some(MAX_PAYLOAD))
}

// Link-local is an IP route, not proof of the physical cable or of identity.
// Use the system route for multiple direct adapters. Never fall back to a
// non-link-local source if a bridge disappears between discovery and dial.
pub(super) fn direct_source(addr: SocketAddrV4) -> Result<Ipv4Addr> {
    ensure!(addr.ip().is_link_local(), "有线直连仅接受 169.254.x.x 地址");
    let mut sources = std::collections::BTreeSet::new();
    for nic in crate::direct::interfaces()
        .context(Interrupted)
        .context("无法读取直连网卡")?
    {
        if let if_addrs::IfAddr::V4(v4) = nic.addr
            && v4.ip.is_link_local()
        {
            sources.insert(v4.ip);
        }
    }
    choose_source(addr, &sources, || {
        // UDP connect selects a source address without transmitting any data.
        let probe = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        probe.connect(addr)?;
        Ok(probe.local_addr()?.ip())
    })
}

fn choose_source(
    addr: SocketAddrV4,
    sources: &std::collections::BTreeSet<Ipv4Addr>,
    route: impl FnOnce() -> std::io::Result<std::net::IpAddr>,
) -> Result<Ipv4Addr> {
    ensure!(!sources.contains(addr.ip()), "请输入对方的直连地址");
    if sources.len() == 1 {
        return Ok(*sources.first().unwrap());
    }
    if sources.is_empty() {
        return Err(Interrupted).context("未检测到直连地址，请检查线缆和网卡");
    }
    match route().context(Interrupted).context("无法选择直连网卡")? {
        std::net::IpAddr::V4(ip) if sources.contains(&ip) => Ok(ip),
        _ => Err(Interrupted).context("无法选择直连网卡"),
    }
}

#[test]
fn direct_dial_does_not_use_a_default_lan_route_or_the_local_machine() {
    let a = Ipv4Addr::new(169, 254, 8, 9);
    let b = Ipv4Addr::new(169, 254, 8, 10);
    let peer = SocketAddrV4::new(Ipv4Addr::new(169, 254, 8, 11), 47800);
    let other = || Ok(Ipv4Addr::new(192, 168, 1, 1).into());
    assert!(direct_source(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 47800)).is_err());
    assert!(
        choose_source(peer, &Default::default(), other)
            .unwrap_err()
            .is::<Interrupted>()
    );
    assert!(choose_source(SocketAddrV4::new(a, 47800), &[a].into(), other).is_err());
    assert_eq!(choose_source(peer, &[a].into(), other).unwrap(), a);
    assert!(choose_source(peer, &[a, b].into(), other).is_err());
    assert_eq!(
        choose_source(peer, &[a, b].into(), || Ok(b.into())).unwrap(),
        b
    );
}

pub(super) fn direct_local(socket: &Socket) -> Option<Ipv4Addr> {
    let tcp = tcp(socket)?;
    let std::net::SocketAddr::V4(local) = tcp.local_addr().ok()? else {
        return None;
    };
    let std::net::SocketAddr::V4(peer) = tcp.peer_addr().ok()? else {
        return None;
    };
    (local.ip().is_link_local() && peer.ip().is_link_local()).then_some(*local.ip())
}

pub(super) async fn tls(
    addr: SocketAddrV4,
    local: Option<Ipv4Addr>,
    pin: Option<[u8; 32]>,
) -> Result<tokio_rustls::client::TlsStream<Channel>> {
    timeout(OPEN_TIMEOUT, async {
        let tcp = if let Some(ip) = local {
            let socket = TcpSocket::new_v4()?;
            #[cfg(target_os = "macos")]
            crate::direct::pin(&socket, ip)
                .context(Interrupted)
                .context("直连网卡已断开")?;
            socket
                .bind((ip, 0).into())
                .context(Interrupted)
                .context("直连网卡已断开")?;
            socket.connect(addr.into()).await
        } else {
            TcpStream::connect(addr).await
        }
        .map_err(|_| Interrupted)
        .context("无法连接到对方设备")?;
        tcp.set_nodelay(true).context("无法设置连接")?;
        secure(Channel::Left(tcp), *addr.ip(), pin).await
    })
    .await
    .map_err(|_| Interrupted)
    .context("连接超时")?
}

async fn secure(
    channel: Channel,
    ip: Ipv4Addr,
    pin: Option<[u8; 32]>,
) -> Result<tokio_rustls::client::TlsStream<Channel>> {
    let provider = default_provider();
    let verifier = Verifier {
        pin,
        algorithms: provider.signature_verification_algorithms,
    };
    let tls = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .context("无法设置 TLS 协议")?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(tls));
    let name = ServerName::IpAddress(ip.into());
    let tls = connector.connect(name, channel).await.map_err(|e| {
        if matches!(
            e.get_ref().and_then(|e| e.downcast_ref::<TlsError>()),
            Some(TlsError::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure
            ))
        ) {
            anyhow!("对方证书与配对记录不符，请核实设备后忘记配对并重新连接")
        } else if matches!(
            e.kind(),
            std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::TimedOut
                | std::io::ErrorKind::NetworkDown
                | std::io::ErrorKind::NetworkUnreachable
                | std::io::ErrorKind::HostUnreachable
        ) {
            Interrupted.into()
        } else {
            anyhow!("无法建立安全连接，请检查对方证书和协议版本")
        }
    })?;
    Ok(tls)
}

pub(super) async fn dial(
    addr: SocketAddrV4,
    local: Option<Ipv4Addr>,
    pin: Option<[u8; 32]>,
) -> Result<(Socket, [u8; 32])> {
    timeout(OPEN_TIMEOUT, async {
        let tls = tls(addr, local, pin).await?;
        websocket(tls, &format!("wss://{addr}/")).await
    })
    .await
    .map_err(|_| Interrupted)
    .context("连接超时")?
}

// The URI and TLS name below are protocol metadata. The supplied port is
// the only stream; no loopback listener, DNS lookup or TCP dial is involved.
pub(super) async fn usb_guest(
    stream: Box<dyn super::usb::Stream>,
    pin: Option<[u8; 32]>,
) -> Result<(Socket, [u8; 32])> {
    timeout(Duration::from_secs(10), async {
        let tls = secure(Channel::Right(stream), Ipv4Addr::LOCALHOST, pin).await?;
        websocket(tls, "wss://localhost/").await
    })
    .await
    .context("USB 握手超时，请先在另一端点击等待")?
}

async fn websocket(
    tls: tokio_rustls::client::TlsStream<Channel>,
    uri: &str,
) -> Result<(Socket, [u8; 32])> {
    let leaf = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|certs| certs.first())
        .context("对方未提供证书")?;
    let fp = sha256(leaf.as_ref());
    let (socket, _) = client_async_with_config(uri, TlsStream::Client(tls), Some(options()))
        .await
        .map_err(socket_error)
        .context("对方未接受 WebSocket 连接")?;
    Ok((socket, fp))
}

pub(super) struct Incoming {
    pub socket: Socket,
    pub first: Value,
    pub ip: Ipv4Addr,
}

pub(super) struct Listener {
    tcp: TcpListener,
    acceptor: TlsAcceptor,
    pending: JoinSet<Option<Incoming>>,
    direct_only: bool,
}

fn server(store: &Store) -> Result<TlsAcceptor> {
    let (cert, key) = store.identity();
    let tls = ServerConfig::builder_with_provider(Arc::new(default_provider()))
        .with_safe_default_protocol_versions()
        .context("无法设置 TLS 协议")?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert.to_vec())],
            PrivatePkcs8KeyDer::from(key.to_vec()).into(),
        )
        .context("本机证书或私钥无效")?;
    Ok(TlsAcceptor::from(Arc::new(tls)))
}

pub(super) async fn usb_host(
    stream: Box<dyn super::usb::Stream>,
    store: &Store,
) -> Result<(Socket, Value)> {
    let acceptor = server(store)?;
    timeout(Duration::from_secs(60), async {
        let tls = acceptor
            .accept(Channel::Right(stream))
            .await
            .context("USB 握手失败，请核对两端速率和角色")?;
        accept_websocket(tls).await
    })
    .await
    .context("等待 USB 连接超时")?
}

impl Listener {
    #[cfg(test)]
    pub async fn bind(port: u16, store: &Store) -> Result<Self> {
        Self::bind_at(port, store, true).await
    }

    pub async fn bind_at(port: u16, store: &Store, loopback: bool) -> Result<Self> {
        let bind = if loopback || cfg!(test) {
            Ipv4Addr::LOCALHOST
        } else {
            Ipv4Addr::UNSPECIFIED
        };
        let tcp = TcpListener::bind((bind, port))
            .await
            .with_context(|| format!("无法监听会话端口 {port}"))?;
        Ok(Self {
            tcp,
            acceptor: server(store)?,
            pending: JoinSet::new(),
            direct_only: false,
        })
    }

    pub fn set_direct_only(&mut self, enabled: bool) {
        if self.direct_only != enabled {
            // Discard even completed handshakes queued under the old policy.
            self.pending = JoinSet::new();
            self.direct_only = enabled;
        }
    }

    pub fn port(&self) -> Result<u16> {
        Ok(self.tcp.local_addr().context("无法获取会话端口")?.port())
    }

    // A stalled TLS handshake or empty socket must not reserve the only session.
    pub async fn next(&mut self, files: Option<&flume::Sender<super::fx::Request>>) -> Incoming {
        loop {
            tokio::select! {
                result = self.pending.join_next(), if !self.pending.is_empty() => {
                    if let Some(Ok(Some(incoming))) = result {
                        return incoming;
                    }
                }
                accepted = self.tcp.accept(), if self.pending.len() < MAX_PENDING => {
                    let Ok((tcp, addr)) = accepted else {
                        sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    let std::net::SocketAddr::V4(addr) = addr else { continue };
                    if self.direct_only && (!addr.ip().is_link_local()
                        || !matches!(tcp.local_addr(), Ok(std::net::SocketAddr::V4(local)) if local.ip().is_link_local())) {
                        continue;
                    }
                    let acceptor = self.acceptor.clone();
                    let files = files.cloned();
                    self.pending.spawn(async move {
                        timeout(OPEN_TIMEOUT, accept(acceptor, tcp, *addr.ip(), files)).await.ok()?.ok()?
                    });
                }
            }
        }
    }

    pub async fn busy(&mut self, files: flume::Sender<super::fx::Request>) {
        loop {
            let mut incoming = self.next(Some(&files)).await;
            finish(
                &mut incoming.socket,
                Some(error("busy", "正在与另一台设备连接")),
            )
            .await;
        }
    }
}

async fn accept(
    acceptor: TlsAcceptor,
    tcp: TcpStream,
    ip: Ipv4Addr,
    files: Option<flume::Sender<super::fx::Request>>,
) -> Result<Option<Incoming>> {
    tcp.set_nodelay(true)?;
    let mut tls = acceptor.accept(Channel::Left(tcp)).await?;
    // Both HTTPS endpoints can share the WSS port and certificate. A guest
    // never supplies an address; the paired TCP endpoint is authoritative.
    if let Some(files) = files {
        let head = tls.fill_buf().await?;
        if head.starts_with(b"PUT ") || head.starts_with(b"GET /t") {
            let request = super::fx::Request::read(tls, ip).await?;
            let _ = files.try_send(request);
            return Ok(None);
        }
    }
    let (socket, first) = accept_websocket(tls).await?;
    Ok(Some(Incoming { socket, first, ip }))
}

async fn accept_websocket(
    tls: tokio_rustls::server::TlsStream<Channel>,
) -> Result<(Socket, Value)> {
    let mut socket = accept_hdr_async_with_config(
        TlsStream::Server(tls),
        |request: &Request, response: Response| {
            // Desktop clients use the root path and do not send browser origins.
            if request.uri().path() != "/" || request.headers().contains_key("origin") {
                let mut denied = ErrorResponse::new(None);
                *denied.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::FORBIDDEN;
                return Err(denied);
            }
            Ok(response)
        },
        Some(options()),
    )
    .await?;
    let first = recv(&mut socket, false).await?;
    if !matches!(kind(&first), "hello" | "pair.start") {
        finish(&mut socket, Some(error("bad_message", "需要先配对或登录"))).await;
        bail!("无效的首条消息");
    }
    Ok((socket, first))
}

pub(super) fn kind(value: &Value) -> &str {
    value["t"].as_str().unwrap_or_default()
}

pub(super) fn error(code: &str, message: &str) -> Value {
    json!({ "t": "error", "code": code, "message": message })
}

// Wire sizes include JSON syntax, escaping (up to 6x for clipboard text)
// and base64 (64 KiB file chunks, 256 KiB image parts in shared/protocol.js).
fn message_limit(t: &str) -> Option<usize> {
    Some(match t {
        "clip.image" => MAX_PNG_BASE64 + MAX_AUTH,
        "phone.info" => 1024 * 1024,
        // Android JSONObject may escape each slash in base64. The tablet
        // router caps the unescaped payload at 256 KiB (192 KiB JPEG).
        "td.preview.frame" => 2 * super::MAX_PREVIEW_BASE64 + 1024,
        "td.preview.state" | "td.chat.ready" | "td.chat.hello" | "td.chat.ack" | "deck.run"
        | "deck.hello" => MAX_AUTH,
        "td.chat.text" => 6 * 8192 + 1024,
        "remote.hello" | "remote.release" | "remote.mm" | "remote.md" | "remote.mu"
        | "remote.wh" | "remote.kd" | "remote.ku" | "pair.sync" => MAX_AUTH,
        "media.hello" | "media.offer" | "media.accept" | "media.stop" | "media.ack" => MAX_AUTH,
        "media.frame" | "media.audio" | "clip.image.part" => 512 * 1024,
        "clip" | "clip.text" | "drag.start" | "fclip.offer" => 2 * 1024 * 1024,
        "clip.queue" => 6 * 1024 * 1024 + MAX_AUTH,
        "folder.page" | "fs.list" => 2 * 1024 * 1024,
        t if t.starts_with("file.")
            || t.starts_with("files.")
            || t.starts_with("folder.")
            || t == "phone.input"
            || t.starts_with("device.")
            || t.starts_with("notify.") =>
        {
            MAX_FILE_MESSAGE
        }
        t if t.starts_with("k.")
            || t.starts_with("kvm.")
            || t.starts_with("clip.")
            || t.starts_with("drag.")
            || t.starts_with("fclip.")
            || t.starts_with("unlock.")
            || !super::business(t) =>
        {
            MAX_AUTH
        }
        _ => return None,
    })
}

// Skip fields without building a Value tree until we know which queue would
// receive a large message. Ordinary file chunks are parsed only once.
fn route_large(text: &str) -> Result<bool> {
    #[derive(Deserialize)]
    struct Header<'a> {
        #[serde(borrow)]
        t: Cow<'a, str>,
    }
    let header: Header = serde_json::from_str(text).context("对方消息不是有效的 JSON")?;
    let Some(limit) = message_limit(&header.t) else {
        // A newer desktop can send e.g. a large app list that we don't use.
        // Don't flood the business queue or disconnect a working session.
        return Ok(false);
    };
    // Optional list extensions may exceed the receiving platform's limits.
    // Discard the list without ending the authenticated desktop session.
    if header.t == "phone.info" {
        return Ok(text.len() <= limit);
    }
    if matches!(header.t.as_ref(), "clip.queue" | "fs.list") {
        return Ok(text.len() <= limit && lists::valid(&header.t, text));
    }
    ensure!(text.len() <= limit, "消息超过该类型的大小限制");
    if header.t == "clip.image" {
        // Only a legacy, inline PNG can need this much space. Multipart
        // headers never contain pixel data.
        #[derive(Deserialize)]
        struct Image<'a> {
            #[serde(borrow)]
            png: Cow<'a, str>,
        }
        let image: Image = serde_json::from_str(text).context("剪贴板图片消息无效")?;
        ensure!(
            image.png.len() <= MAX_PNG_BASE64 && text.len() - image.png.len() <= MAX_AUTH,
            "剪贴板图片消息过大"
        );
    }
    Ok(true)
}

pub(super) async fn recv(
    socket: &mut (impl Stream<Item = Result<Message, WsError>> + Unpin),
    online: bool,
) -> Result<Value> {
    Ok(receive(socket, online, Format::Text).await?.0)
}

pub(super) async fn receive(
    socket: &mut (impl Stream<Item = Result<Message, WsError>> + Unpin),
    online: bool,
    binary: Format,
) -> Result<(Value, usize)> {
    receive_frame(socket, online, binary, None).await
}

pub(super) async fn receive_frame(
    socket: &mut (impl Stream<Item = Result<Message, WsError>> + Unpin),
    online: bool,
    binary: Format,
    mut assembly: Option<&mut super::usb::Assembly>,
) -> Result<(Value, usize)> {
    loop {
        let packet = match (socket.next().await, assembly.as_deref_mut()) {
            (Some(Ok(frame)), Some(parts)) => match parts.push(frame)? {
                Some(frame) => Some(Ok(frame)),
                None => continue,
            },
            (packet, _) => packet,
        };
        let text = match packet {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Binary(bytes))) if online && binary != Format::Text => {
                return Ok((super::binary::decode(&bytes, binary)?, bytes.len()));
            }
            // Tungstenite queues and flushes control-frame pongs on the next read.
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Close(Some(frame)))) if online && frame.code == CloseCode::Restart => {
                return Err(anyhow::Error::new(Interrupted).context(Restarting));
            }
            Some(Ok(Message::Close(Some(frame))))
                if matches!(frame.code, CloseCode::Restart | CloseCode::Again) =>
            {
                return Err(Interrupted.into());
            }
            Some(Ok(Message::Close(_))) | None => bail!("对方已断开连接"),
            Some(Err(err)) => return Err(socket_error(err)),
            _ => bail!("对方发送了非文本消息"),
        };
        ensure!(online || text.len() <= MAX_AUTH, "认证消息过大");
        if text.len() > MAX_FILE_MESSAGE && !route_large(&text)? {
            continue;
        }
        let value: Value = serde_json::from_slice(text.as_bytes())
            .map_err(|_| anyhow!("对方消息不是有效的 JSON"))?;
        if text.len() > MAX_AUTH && text.len() <= MAX_FILE_MESSAGE {
            ensure!(
                message_limit(kind(&value)).is_none_or(|limit| text.len() <= limit),
                "消息超过该类型的大小限制"
            );
        }
        // Android may include a base64 wallpaper. The input session only
        // consumes display metrics. Never retain the wallpaper in a queue.
        if online && kind(&value) == "phone.info" {
            let mut display = json!({});
            for key in ["w", "h", "rot", "dpi"] {
                if let Some(n) = value["display"][key].as_u64() {
                    display[key] = n.into();
                }
            }
            return Ok((json!({"t":"phone.info","display":display}), text.len()));
        }
        match kind(&value) {
            "" => bail!("消息缺少类型"),
            "bye" => bail!("对方已断开连接"),
            "pair.cancel" => bail!("对方已取消配对"),
            "error" if value["code"] == "asleep" => return Err(Asleep.into()),
            "error" => bail!(
                "{}",
                match value["code"].as_str().unwrap_or_default() {
                    "version_mismatch" => "双方协议版本不兼容",
                    "bad_token" => "配对凭据已失效，请忘记配对并重新连接",
                    "pair_refused" => "对方拒绝了配对",
                    "pair_timeout" => "配对超时",
                    "busy" => "对方正在与其他设备连接",
                    "replaced" => "其他设备已接管连接",
                    "released" => "对方已断开连接",
                    "bad_message" => "对方无法识别消息",
                    _ => "对方拒绝了连接",
                }
            ),
            _ => return Ok((value, text.len())),
        }
    }
}

pub(super) async fn send(
    socket: &mut (impl Sink<Message, Error = WsError> + Unpin),
    value: &Value,
) -> Result<()> {
    transmit(socket, value, Format::Text).await.map(|_| ())
}

pub(super) async fn transmit(
    socket: &mut (impl Sink<Message, Error = WsError> + Unpin),
    value: &Value,
    binary: Format,
) -> Result<usize> {
    send_frame(socket, frame(value, binary)?).await
}

pub(super) fn frame(value: &Value, binary: Format) -> Result<Message> {
    ensure!(!kind(value).is_empty(), "消息缺少类型");
    let frame = if let Some(bytes) = super::binary::encode(value, binary) {
        Message::Binary(bytes.into())
    } else {
        let text = serde_json::to_string(value).map_err(|_| anyhow!("无法编码消息"))?;
        ensure!(
            text.len() <= message_limit(kind(value)).unwrap_or(MAX_PAYLOAD),
            "消息超过该类型的大小限制"
        );
        Message::Text(text.into())
    };
    ensure!(frame.len() <= MAX_PAYLOAD, "消息过大");
    Ok(frame)
}

pub(super) async fn send_frame(
    socket: &mut (impl Sink<Message, Error = WsError> + Unpin),
    frame: Message,
) -> Result<usize> {
    let len = frame.len();
    timeout(SILENCE, socket.send(frame))
        .await
        .map_err(|_| Interrupted)
        .context("发送消息超时")?
        .map_err(socket_error)?;
    Ok(len)
}

fn restart_frame() -> CloseFrame {
    CloseFrame {
        code: CloseCode::Restart,
        reason: "Restart".into(),
    }
}

pub(super) async fn restart(socket: &mut Socket) {
    let _ = timeout(
        Duration::from_millis(300),
        socket.close(Some(restart_frame())),
    )
    .await;
}

pub(super) async fn finish(socket: &mut Socket, last: Option<Value>) {
    let _ = timeout(Duration::from_millis(300), async {
        if let Some(value) = last {
            let _ = send(socket, &value).await;
        }
        let _ = socket.close(None).await;
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream::iter;

    #[tokio::test(flavor = "current_thread")]
    async fn restart_retries_during_login_or_online_but_clean_close_stops() {
        for online in [false, true] {
            for restart in [false, true] {
                let frame = Message::Close(restart.then(restart_frame));
                let err = recv(&mut iter([Ok(frame)]), online).await.unwrap_err();
                assert_eq!(err.is::<Interrupted>(), restart);
                assert_eq!(err.is::<Restarting>(), online && restart);
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn only_sleep_waits_for_an_invite_and_no_refusal_is_a_transport_failure() {
        for code in [
            "asleep",
            "busy",
            "bad_token",
            "released",
            "pair_refused",
            "replaced",
            "version_mismatch",
        ] {
            let frame = Message::Text(error(code, "test").to_string().into());
            let err = recv(&mut iter([Ok(frame)]), true).await.unwrap_err();
            assert_eq!(err.is::<Asleep>(), code == "asleep");
            assert!(!err.is::<Interrupted>());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn binary_requires_both_login_and_opt_in() {
        let msg = json!({"t":"k.kd","code":"KeyA","route":4});
        let frame = Message::Binary(
            super::super::binary::encode(&msg, Format::Basic)
                .unwrap()
                .into(),
        );
        for (online, enabled) in [
            (false, Format::Text),
            (false, Format::Basic),
            (true, Format::Text),
        ] {
            let mut input = iter([Ok(frame.clone())]);
            assert!(receive(&mut input, online, enabled).await.is_err());
        }
        let mut input = iter([Ok(frame), Ok(Message::Text(msg.to_string().into()))]);
        for expected in [
            super::super::binary::encode(&msg, Format::Basic)
                .unwrap()
                .len(),
            msg.to_string().len(),
        ] {
            let (value, n) = receive(&mut input, true, Format::Basic).await.unwrap();
            assert_eq!(value, msg);
            assert_eq!(n, expected);
        }
    }
}
