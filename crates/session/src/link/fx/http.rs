//! Single-request HTTPS streams. No redirects, proxies, cookies, plain HTTP,
//! connection reuse across sessions or paths supplied by the peer.
use super::{Endpoint, Range, valid_id};
use crate::link::wire;
use anyhow::{Context, Result, bail, ensure};
use std::net::{Ipv4Addr, SocketAddrV4};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio_rustls::TlsStream;

pub(super) type Stream = BufReader<TlsStream<wire::Channel>>;
const HEADER: &str = "x-twindesk-fx";

pub(crate) struct Request {
    pub(super) id: String,
    pub(super) put: bool,
    pub(super) v2: bool,
    pub(super) stream: Stream,
    ip: Ipv4Addr,
    token: Vec<u8>,
    path: String,
    len: Option<u64>,
}

async fn header(s: &mut Stream) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    loop {
        let n = (&mut *s)
            .take(8193 - buf.len() as u64)
            .read_until(b'\n', &mut buf)
            .await?;
        ensure!(n != 0 && buf.len() <= 8192, "HTTPS 消息头无效");
        if buf.ends_with(b"\r\n\r\n") {
            return Ok(buf);
        }
    }
}

fn field<'a>(headers: &'a [httparse::Header<'a>], key: &str) -> Result<Option<&'a [u8]>> {
    let mut matches = headers.iter().filter(|h| h.name.eq_ignore_ascii_case(key));
    let value = matches.next().map(|h| h.value);
    ensure!(matches.next().is_none(), "重复的 HTTPS 字段");
    Ok(value)
}

fn length(headers: &[httparse::Header<'_>]) -> Result<Option<u64>> {
    ensure!(
        field(headers, "transfer-encoding")?.is_none(),
        "不支持分块编码"
    );
    field(headers, "content-length")?
        .map(|v| Ok(std::str::from_utf8(v)?.parse()?))
        .transpose()
}

impl Request {
    pub(crate) async fn read(
        tls: tokio_rustls::server::TlsStream<wire::Channel>,
        ip: Ipv4Addr,
    ) -> Result<Self> {
        let mut stream = BufReader::new(TlsStream::Server(tls));
        let buf = header(&mut stream).await?;
        let mut headers = [httparse::EMPTY_HEADER; 48];
        let mut req = httparse::Request::new(&mut headers);
        ensure!(
            req.parse(&buf)?.is_complete() && field(req.headers, "origin")?.is_none(),
            "文件请求无效"
        );
        let token = field(req.headers, HEADER)?
            .context("缺少文件凭据")?
            .to_vec();
        let len = length(req.headers)?;
        let put = match req.method {
            Some("GET") => false,
            Some("PUT") => true,
            _ => bail!("文件方法无效"),
        };
        let path = req.path.context("缺少文件端点")?;
        let (v2, id) = if let Some(tail) = path.strip_prefix("/twindesk/fx2/") {
            (true, tail.split_once('?').context("缺少分段")?.0)
        } else {
            (
                false,
                path.strip_prefix("/twindesk/fx/").context("文件端点无效")?,
            )
        };
        ensure!(valid_id(id), "文件标识无效");
        Ok(Self {
            id: id.into(),
            put,
            v2,
            stream,
            ip,
            token,
            path: path.into(),
            len,
        })
    }

    pub(super) fn authorized(&self, ip: Ipv4Addr, token: &str) -> bool {
        ip == self.ip && bool::from(self.token.ct_eq(token.as_bytes()))
    }

    pub(super) fn matches(&self, r: &Range) -> bool {
        self.path == r.path
            && if self.put {
                self.len == Some(r.len)
            } else {
                self.len.unwrap_or(0) == 0
            }
    }

    pub(super) async fn reject(mut self) {
        let _ = self
            .stream
            .write_all(b"HTTP/1.1 409 Conflict\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
            .await;
        let _ = self.stream.shutdown().await;
    }
}

pub(super) async fn ok(s: &mut Stream, len: u64) -> Result<()> {
    s.write_all(format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/octet-stream\r\nContent-Length: {len}\r\n\r\n").as_bytes()).await?;
    s.flush().await?;
    Ok(())
}

pub(super) async fn response(s: &mut Stream, expected: Option<u64>) -> Result<()> {
    let buf = header(s).await?;
    let mut headers = [httparse::EMPTY_HEADER; 48];
    let mut res = httparse::Response::new(&mut headers);
    ensure!(
        res.parse(&buf)?.is_complete() && res.code == Some(200),
        "对方拒绝文件请求"
    );
    if let Some(n) = expected {
        ensure!(length(res.headers)? == Some(n), "文件长度不符");
    }
    Ok(())
}

pub(super) async fn connect(endpoint: &Endpoint, r: &Range, put: bool) -> Result<Stream> {
    let Endpoint::Guest {
        local,
        addr,
        fp,
        token,
        fx2,
    } = endpoint
    else {
        bail!("文件传输方向无效")
    };
    let port = if r.v2 {
        fx2.context("未协商 fx2")?
    } else {
        addr.port()
    };
    let addr = SocketAddrV4::new(*addr.ip(), port);
    let mut s = BufReader::new(TlsStream::Client(wire::tls(addr, *local, Some(*fp)).await?));
    let method = if put { "PUT" } else { "GET" };
    let len = if put { r.len } else { 0 };
    let path = &r.path;
    s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{HEADER}: {token}\r\nContent-Type: application/octet-stream\r\nContent-Length: {len}\r\n\r\n").as_bytes()).await?;
    s.flush().await?;
    if !put {
        response(&mut s, Some(r.len)).await?;
    }
    Ok(s)
}
