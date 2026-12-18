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
    net::{TcpListener, TcpStream},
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
const MAX_PAYLOAD: usize = 16 * 1024 * 1024;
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

pub(super) type Socket = WebSocketStream<TlsStream<TcpStream>>;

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

pub(super) async fn tls(
    addr: SocketAddrV4,
    pin: Option<[u8; 32]>,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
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
    timeout(OPEN_TIMEOUT, async {
        let tcp = TcpStream::connect(addr)
            .await
            .map_err(|_| Interrupted)
            .context("无法连接到对方设备")?;
        tcp.set_nodelay(true).context("无法设置连接")?;
        let name = ServerName::IpAddress((*addr.ip()).into());
        let tls = connector.connect(name, tcp).await.map_err(|e| {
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
    })
    .await
    .map_err(|_| Interrupted)
    .context("连接超时")?
}

pub(super) async fn dial(addr: SocketAddrV4, pin: Option<[u8; 32]>) -> Result<(Socket, [u8; 32])> {
    timeout(OPEN_TIMEOUT, async {
        let tls = tls(addr, pin).await?;
        let leaf = tls
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|certs| certs.first())
            .context("对方未提供证书")?;
        let fp = sha256(leaf.as_ref());
        let (socket, _) = client_async_with_config(
            format!("wss://{addr}/"),
            TlsStream::Client(tls),
            Some(options()),
        )
        .await
        .map_err(socket_error)
        .context("对方未接受 WebSocket 连接")?;
        Ok((socket, fp))
    })
    .await
    .map_err(|_| Interrupted)
    .context("连接超时")?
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
}

impl Listener {
    pub async fn bind(port: u16, store: &Store) -> Result<Self> {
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
        let bind = if cfg!(test) {
            Ipv4Addr::LOCALHOST
        } else {
            Ipv4Addr::UNSPECIFIED
        };
        let tcp = TcpListener::bind((bind, port))
            .await
            .with_context(|| format!("无法监听会话端口 {port}"))?;
        Ok(Self {
            tcp,
            acceptor: TlsAcceptor::from(Arc::new(tls)),
            pending: JoinSet::new(),
        })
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
    let mut tls = acceptor.accept(tcp).await?;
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
    Ok(Some(Incoming { socket, first, ip }))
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
        "media.hello" | "media.offer" | "media.accept" | "media.stop" | "media.ack" => MAX_AUTH,
        "media.frame" | "media.audio" | "clip.image.part" => 512 * 1024,
        "clip" | "clip.text" | "drag.start" | "fclip.offer" => 2 * 1024 * 1024,
        "clip.queue" => 6 * 1024 * 1024 + MAX_AUTH,
        "folder.page" | "fs.list" => 2 * 1024 * 1024,
        t if t.starts_with("file.")
            || t.starts_with("files.")
            || t.starts_with("folder.")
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
    loop {
        let text = match socket.next().await {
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
