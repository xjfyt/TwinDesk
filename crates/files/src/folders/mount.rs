//! Read-only WebDAV endpoint with a single capability per local mount.
//! No path received from HTTP ever reaches a local file API. The only
//! possible read is a member of this session's validated share inventory.
use super::*;
use anyhow::Context;
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

type Request = (Entry, Sender<File>);
const POLL: Duration = Duration::from_millis(40);
const HEADER: usize = 16 * 1024;

pub(super) struct Bridge {
    host: String,
    token: String,
    requests: Receiver<Request>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Bridge {
    pub fn start(items: Arc<Vec<Entry>>) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let host = listener.local_addr()?.to_string();
        let token = token();
        let (tx, requests) = flume::bounded(1);
        let stop = Arc::new(AtomicBool::new(false));
        let mut server = Server {
            host: host.clone(),
            root: format!("/{token}"),
            items,
            tx,
            stop: stop.clone(),
            cache: None,
        };
        let worker = thread::Builder::new()
            .name("folder-local-dav".into())
            .spawn(move || {
                while !server.stopped() {
                    match listener.accept() {
                        Ok((client, addr)) if addr.ip().is_loopback() => {
                            let _ = server.respond(client);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::park_timeout(POLL);
                        }
                        _ => break,
                    }
                }
            })?;
        Ok(Self {
            host,
            token,
            requests,
            stop,
            worker: Some(worker),
        })
    }

    /// Only the local port and a locally generated UUID go to the system
    /// client. Never interpolate a remote file or device name.
    pub fn show(&self) -> Result<()> {
        #[cfg(windows)]
        let mut open = {
            let mut open = Command::new("explorer.exe");
            let server = self.host.replace(':', "@");
            open.arg(format!(r"\\{server}\DavWWWRoot\{}", self.token));
            open
        };
        #[cfg(target_os = "macos")]
        let mut open = {
            let mut open = Command::new("/usr/bin/osascript");
            open.arg("-e").arg(format!(
                "mount volume \"http://{}/{}/\"",
                self.host, self.token
            ));
            open
        };
        #[cfg(not(any(windows, target_os = "macos")))]
        let mut open = {
            let mut open = Command::new("gio");
            open.arg("open")
                .arg(format!("dav://{}/{}/", self.host, self.token));
            open
        };
        let mut child = open
            .spawn()
            .context("无法启动系统 WebDAV 客户端，请改用下载")?;
        thread::Builder::new()
            .name("folder-open".into())
            .spawn(move || {
                let _ = child.wait();
            })?;
        Ok(())
    }

    pub fn request(&self) -> Option<Request> {
        self.requests
            .try_recv()
            .ok()
            .filter(|(_, tx)| !tx.is_disconnected())
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

struct Server {
    host: String,
    root: String,
    items: Arc<Vec<Entry>>,
    tx: Sender<Request>,
    stop: Arc<AtomicBool>,
    // Supports multiple range reads without repeating network transfer.
    cache: Option<(String, File)>,
}

fn headers(out: &mut TcpStream, status: &str, len: u64, extra: &str) -> Result<()> {
    write!(
        out,
        "HTTP/1.1 {status}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nDAV: 1\r\nMS-Author-Via: DAV\r\nAllow: OPTIONS, PROPFIND, HEAD, GET\r\nContent-Length: {len}\r\n{extra}\r\n"
    )?;
    Ok(())
}

fn range(spec: &str, size: u64) -> Option<(u64, u64)> {
    let (from, through) = spec.strip_prefix("bytes=")?.split_once('-')?;
    let (start, end) = if from.is_empty() {
        (size.saturating_sub(through.parse().ok()?), size)
    } else {
        let end = if through.is_empty() {
            size
        } else {
            through.parse::<u64>().ok()?.saturating_add(1).min(size)
        };
        (from.parse().ok()?, end)
    };
    (start < end).then_some((start, end))
}

// Encode one component at a time. The separating slashes remain literal.
fn prop(xml: &mut String, base: &str, path: &str, dir: bool, len: u64) {
    use std::fmt::Write;
    const ESCAPE: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
        .remove(b'.')
        .remove(b'-')
        .remove(b'_')
        .remove(b'~')
        .remove(b'/');
    let href = utf8_percent_encode(path, ESCAPE);
    let slash = if dir && !path.is_empty() { "/" } else { "" };
    let name = if path.is_empty() {
        "TwinDesk"
    } else {
        path.rsplit('/').next().unwrap()
    };
    let display = name
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let kind = if dir { "<D:collection/>" } else { "" };
    let _ = write!(
        xml,
        "<D:response><D:href>{base}/{href}{slash}</D:href><D:propstat><D:prop><D:displayname>{display}</D:displayname><D:resourcetype>{kind}</D:resourcetype><D:getcontentlength>{len}</D:getcontentlength><D:iscollection>{}</D:iscollection></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
        u8::from(dir)
    );
}

impl Server {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn respond(&mut self, mut stream: TcpStream) -> Result<()> {
        // One bounded request per connection. No persistent HTTP state,
        // request pipelining, XML parsing or request-supplied destinations.
        // Windows can inherit the listener's nonblocking mode. A partial
        // HTTP request must wait for the next fragment, bounded by timeouts.
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_millis(500)))?;
        stream.set_write_timeout(Some(Duration::from_millis(500)))?;
        let mut buf = [0; HEADER];
        let mut used = 0;
        let start = Instant::now();
        loop {
            ensure!(!self.stopped() && start.elapsed() < Duration::from_secs(3));
            let n = stream.read(&mut buf[used..])?;
            ensure!(n > 0);
            let start_at = used.saturating_sub(3);
            used += n;
            if buf[start_at..used].windows(4).any(|b| b == b"\r\n\r\n") {
                break;
            }
        }
        let mut fields = [httparse::EMPTY_HEADER; 48];
        let mut req = httparse::Request::new(&mut fields);
        let httparse::Status::Complete(consumed) = req.parse(&buf[..used])? else {
            return headers(&mut stream, "400 Bad Request", 0, "");
        };
        let header = |name: &str| {
            req.headers
                .iter()
                .find(|h| h.name.eq_ignore_ascii_case(name))
                .and_then(|h| std::str::from_utf8(h.value).ok())
        };
        if header("Host") != Some(&self.host)
            || header("Origin").is_some()
            || header("Sec-Fetch-Mode").is_some()
            || header("Transfer-Encoding").is_some()
        {
            return headers(&mut stream, "403 Forbidden", 0, "");
        }
        let len: usize = header("Content-Length").unwrap_or("0").parse()?;
        ensure!(len <= HEADER);
        if len > used - consumed
            && header("Expect").is_some_and(|s| s.eq_ignore_ascii_case("100-continue"))
        {
            stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        }
        let mut body = len.saturating_sub(used - consumed);
        let mut discard = [0; 2048];
        while body != 0 {
            ensure!(!self.stopped() && start.elapsed() < Duration::from_secs(3));
            let n = stream.read(&mut discard[..body.min(2048)])?;
            ensure!(n > 0);
            body -= n;
        }
        let method = req.method.unwrap_or("");
        if method == "OPTIONS" {
            return headers(&mut stream, "200 OK", 0, "");
        }
        let url = req.path.unwrap_or("");
        let Some(suffix) = url
            .strip_prefix(&self.root)
            .filter(|s| s.is_empty() || s.starts_with('/'))
        else {
            return headers(&mut stream, "404 Not Found", 0, "");
        };
        let path = percent_decode_str(suffix.trim_matches('/')).decode_utf8()?;
        let item = self.items.iter().find(|e| e.path == path);
        if !path.is_empty() && item.is_none() {
            return headers(&mut stream, "404 Not Found", 0, "");
        }
        let dir = item.is_none_or(|e| e.dir);
        let size = item.map_or(0, |e| e.size);
        match method {
            "PROPFIND" => {
                let depth = header("Depth").unwrap_or("1");
                if !matches!(depth, "0" | "1") {
                    return headers(&mut stream, "403 Forbidden", 0, "");
                }
                let mut xml = String::from(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><D:multistatus xmlns:D=\"DAV:\">",
                );
                prop(&mut xml, &self.root, &path, dir, size);
                if dir && depth == "1" {
                    for e in self.items.iter() {
                        if e.path.rsplit_once('/').map_or("", |(parent, _)| parent) == path {
                            prop(&mut xml, &self.root, &e.path, e.dir, e.size);
                        }
                    }
                }
                xml.push_str("</D:multistatus>");
                headers(
                    &mut stream,
                    "207 Multi-Status",
                    xml.len() as u64,
                    "Content-Type: application/xml; charset=utf-8\r\n",
                )?;
                for part in xml.as_bytes().chunks(64 * 1024) {
                    ensure!(!self.stopped());
                    stream.write_all(part)?;
                }
                Ok(())
            }
            "HEAD" => headers(
                &mut stream,
                "200 OK",
                size,
                "Accept-Ranges: bytes\r\nContent-Type: application/octet-stream\r\n",
            ),
            "GET" if !dir => self.get(stream, item.unwrap().clone(), header("Range")),
            _ => headers(&mut stream, "405 Method Not Allowed", 0, ""),
        }
    }

    fn get(&mut self, mut out: TcpStream, entry: Entry, spec: Option<&str>) -> Result<()> {
        let mut extra =
            String::from("Accept-Ranges: bytes\r\nContent-Type: application/octet-stream\r\n");
        let size = entry.size;
        let (status, from, until) = if let Some(spec) = spec {
            let Some((start, end)) = range(spec, size) else {
                return headers(
                    &mut out,
                    "416 Range Not Satisfiable",
                    0,
                    &format!("Content-Range: bytes */{size}\r\n"),
                );
            };
            extra.push_str(&format!(
                "Content-Range: bytes {start}-{}/{size}\r\n",
                end - 1
            ));
            ("206 Partial Content", start, end)
        } else {
            ("200 OK", 0, size)
        };
        if self
            .cache
            .as_ref()
            .is_none_or(|(name, _)| *name != entry.path)
        {
            self.cache = None;
            let (tx, rx) = flume::bounded(1);
            let name = entry.path.clone();
            self.tx
                .try_send((entry, tx))
                .map_err(|_| anyhow!("目录繁忙"))?;
            let start = Instant::now();
            loop {
                ensure!(!self.stopped());
                match rx.recv_timeout(POLL) {
                    Ok(file) => {
                        self.cache = Some((name, file));
                        break;
                    }
                    Err(flume::RecvTimeoutError::Timeout) if start.elapsed() < TIMEOUT => {}
                    _ => return headers(&mut out, "503 Service Unavailable", 0, ""),
                }
            }
        }
        let (_, file) = self.cache.as_mut().unwrap();
        file.seek(SeekFrom::Start(from))?;
        let mut left = until - from;
        headers(&mut out, status, left, &extra)?;
        let mut buf = vec![0; 64 * 1024];
        while left > 0 {
            ensure!(!self.stop.load(Ordering::Acquire));
            let n = left.min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..n])?;
            out.write_all(&buf[..n])?;
            left -= n as u64;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_handles_fragmented_headers_and_request_body() {
        let bridge = Bridge::start(Arc::new(vec![])).unwrap();
        let mut socket = TcpStream::connect(&bridge.host).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        write!(
            socket,
            "PROPFIND /{}/ HTTP/1.1\r\nHost: {}\r\nContent-Length: 4\r\n\r",
            bridge.token, bridge.host
        )
        .unwrap();
        // Give the nonblocking listener time to accept before the next fragment.
        thread::sleep(POLL * 3);
        socket.write_all(b"\n<").unwrap();
        thread::sleep(POLL);
        socket.write_all(b"x/>").unwrap();
        let mut reply = String::new();
        socket.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 207"));
    }

    #[test]
    fn loopback_requires_capability_and_serves_only_listed_verified_reads() {
        let bridge = Bridge::start(Arc::new(vec![Entry {
            path: "a & b".into(),
            size: 4,
            dir: false,
            hash: String::new(),
            changed: false,
            removed: false,
        }]))
        .unwrap();
        let host = bridge.host.clone();
        let root = format!("/{}/", bridge.token);
        let fetch = move |method: &str, path: &str, extra: &str| {
            let mut socket = TcpStream::connect(&host).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            write!(
                socket,
                "{method} {path} HTTP/1.1\r\nHost: {host}\r\n{extra}\r\n"
            )
            .unwrap();
            let mut reply = String::new();
            socket.read_to_string(&mut reply).unwrap();
            reply
        };
        assert!(fetch("PROPFIND", "/", "").contains("404"));
        assert!(fetch("PROPFIND", &root, "Origin: null\r\n").contains("403"));
        assert!(fetch("PROPFIND", &root, "").contains("a &amp; b"));
        let url = format!("{root}a%20%26%20b");
        assert!(fetch("DELETE", &url, "").contains("405"));
        assert!(fetch("GET", &format!("{root}../secret"), "").contains("404"));
        let reader = thread::spawn(move || {
            let reply = fetch("GET", &url, "Range: bytes=1-2\r\n");
            assert!(reply.contains("206 Partial Content") && reply.ends_with("bc"));
            assert!(fetch("GET", &url, "").ends_with("abcd"));
        });
        let (entry, reply) = bridge
            .requests
            .recv_timeout(Duration::from_secs(4))
            .unwrap();
        assert_eq!(entry.path, "a & b");
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"abcd").unwrap();
        reply.send(file).unwrap();
        reader.join().unwrap();
        let host = bridge.host.clone();
        drop(bridge);
        assert!(TcpStream::connect(host).is_err());
    }
}
