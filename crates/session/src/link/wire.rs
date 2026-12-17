//! WSS framing, TLS proof of key possession and bounded inbound handshakes.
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
use serde_json::{Value, json};
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async_with_config, client_async_with_config,
    tungstenite::{
        Error as WsError, Message,
        handshake::server::{ErrorResponse, Request, Response},
        protocol::WebSocketConfig,
    },
};

const OPEN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PENDING: usize = 8;
const MAX_PAYLOAD: usize = 16 * 1024 * 1024;
const MAX_AUTH: usize = 16 * 1024;
#[derive(Debug)]
pub(super) struct Interrupted;
impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("网络连接中断")
    }
}
impl std::error::Error for Interrupted {}
pub(super) const SILENCE: Duration = Duration::from_secs(8);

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

pub(super) async fn dial(addr: SocketAddrV4, pin: Option<[u8; 32]>) -> Result<(Socket, [u8; 32])> {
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
            } else {
                anyhow!("无法建立安全连接，请检查对方证书和协议版本")
            }
        })?;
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
        .map_err(|_| anyhow!("对方未接受 WebSocket 连接"))?;
        Ok((socket, fp))
    })
    .await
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
        let tcp = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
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
    pub async fn next(&mut self) -> Incoming {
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
                    self.pending.spawn(async move {
                        timeout(OPEN_TIMEOUT, accept(acceptor, tcp, *addr.ip())).await.ok()?.ok()
                    });
                }
            }
        }
    }

    pub async fn busy(&mut self) {
        loop {
            let mut incoming = self.next().await;
            finish(
                &mut incoming.socket,
                Some(error("busy", "正在与另一台设备连接")),
            )
            .await;
        }
    }
}

async fn accept(acceptor: TlsAcceptor, tcp: TcpStream, ip: Ipv4Addr) -> Result<Incoming> {
    tcp.set_nodelay(true)?;
    let tls = acceptor.accept(tcp).await?;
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
    Ok(Incoming { socket, first, ip })
}

pub(super) fn kind(value: &Value) -> &str {
    value["t"].as_str().unwrap_or_default()
}

pub(super) fn error(code: &str, message: &str) -> Value {
    json!({ "t": "error", "code": code, "message": message })
}

pub(super) async fn recv(
    socket: &mut (impl Stream<Item = Result<Message, WsError>> + Unpin),
    online: bool,
) -> Result<Value> {
    loop {
        let text = match socket.next().await {
            Some(Ok(Message::Text(text))) => text,
            // Tungstenite queues and flushes control-frame pongs on the next read.
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Close(_))) | None => bail!("对方已断开连接"),
            Some(Err(WsError::Capacity(_))) => bail!("对方发送的消息过大"),
            Some(Err(WsError::Io(_))) => return Err(Interrupted.into()),
            Some(Err(_)) => bail!("连接协议错误"),
            _ => bail!("对方发送了非文本消息"),
        };
        ensure!(online || text.len() <= MAX_AUTH, "认证消息过大");
        let value: Value = serde_json::from_slice(text.as_bytes())
            .map_err(|_| anyhow!("对方消息不是有效的 JSON"))?;
        // Limit the total retained bytes, not only the number of frames.
        // A large legacy PNG may fit the WebSocket but never the input queue.
        let limit = match kind(&value) {
            "clip.image" => MAX_PAYLOAD,
            "drag.start" | "fclip.offer" => 2 * 1024 * 1024,
            "clip" | "clip.text" | "clip.image.part" => 2 * 1024 * 1024,
            "file.chunk" | "file.offer" => 128 * 1024,
            t if t.starts_with("k.") || t.starts_with("kvm.") => 16 * 1024,
            _ => MAX_PAYLOAD,
        };
        ensure!(text.len() <= limit, "消息超过该类型的大小限制");
        match kind(&value) {
            "" => bail!("消息缺少类型"),
            "bye" => bail!("对方已断开连接"),
            "pair.cancel" => bail!("对方已取消配对"),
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
                    "asleep" => "对方设备正在休眠",
                    "bad_message" => "对方无法识别消息",
                    _ => "对方拒绝了连接",
                }
            ),
            _ => return Ok(value),
        }
    }
}

pub(super) async fn send(
    socket: &mut (impl Sink<Message, Error = WsError> + Unpin),
    value: &Value,
) -> Result<()> {
    ensure!(!kind(value).is_empty(), "消息缺少类型");
    let text = serde_json::to_string(value).map_err(|_| anyhow!("无法编码消息"))?;
    ensure!(text.len() <= MAX_PAYLOAD, "消息超过 16 MiB");
    timeout(SILENCE, socket.send(Message::Text(text.into())))
        .await
        .context("发送消息超时")?
        .map_err(|_| Interrupted.into())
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
