//! Exercise real TLS framing, authentication and both HTTPS roles using
//! temporary identities, ephemeral ports and generated payloads only.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{net::Ipv4Addr, thread};

const WAIT: Duration = Duration::from_secs(15);

struct EndPoint {
    cmd: Sender<Command>,
    events: Receiver<Event>,
    port: u16,
    worker: thread::JoinHandle<Result<()>>,
}

impl EndPoint {
    fn start(name: &str) -> Self {
        let name = name.to_owned();
        let (cmd, rx) = flume::bounded(8);
        let (tx, events) = flume::bounded(16);
        let worker = thread::spawn(move || {
            let dir = tempfile::tempdir()?;
            run(
                Config {
                    dir: dir.path().into(),
                    name,
                    port: 0,
                },
                rx,
                tx,
            )
        });
        let Event::Ready { port, .. } = events.recv_timeout(WAIT).unwrap() else {
            panic!("expected listener")
        };
        Self {
            cmd,
            events,
            port,
            worker,
        }
    }

    fn code(&self) -> String {
        loop {
            match self.events.recv_timeout(WAIT).unwrap() {
                Event::Code { code, .. } => return code,
                Event::Disconnected(s) => panic!("{s}"),
                _ => {}
            }
        }
    }

    fn session(&self) -> Session {
        loop {
            match self.events.recv_timeout(WAIT).unwrap() {
                Event::Connected {
                    outgoing,
                    incoming,
                    binary,
                    fast_files,
                    ..
                } => {
                    assert!(binary);
                    assert_eq!(fast_files, Some("fx2"));
                    return Session(outgoing, incoming);
                }
                Event::Disconnected(s) => panic!("{s}"),
                _ => {}
            }
        }
    }

    fn stop(self) {
        drop(self.cmd);
        self.worker.join().unwrap().unwrap();
    }
}

struct Session(Sender<Value>, Receiver<Value>);

impl Session {
    fn send(&self, msg: Value) {
        self.0.send_timeout(msg, WAIT).unwrap();
    }

    fn next(&self, t: &str) -> Value {
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            let msg = self.1.recv_deadline(deadline).unwrap();
            if matches!(kind(&msg), "ping" | "pong") {
                continue;
            }
            assert_eq!(kind(&msg), t);
            return msg;
        }
    }
}

fn transfer(from: &Session, to: &Session, id: &str, n: usize) {
    let bytes: Vec<_> = (0..n).map(|i| (i % 251) as u8).collect();
    let digest = hex::encode(store::sha256(&bytes));
    from.send(json!({"t":"file.offer","id":id,"name":"sample","size":n}));
    assert_eq!(to.next("file.offer")["id"], id);
    to.send(json!({"t":"file.accept","id":id,"hold":1}));
    assert_eq!(from.next("file.accept")["id"], id);
    thread::scope(|scope| {
        scope.spawn(|| {
            for (seq, b) in bytes.chunks(binary::CHUNK).enumerate() {
                from.send(json!({"t":"file.chunk","id":id,"seq":seq,"data":STANDARD.encode(b)}));
            }
            from.send(json!({"t":"file.end","id":id,"sha256":digest}));
        });
        for (seq, b) in bytes.chunks(binary::CHUNK).enumerate() {
            let msg = to.next("file.chunk");
            assert_eq!(msg["seq"], seq);
            assert!(msg["data"] == STANDARD.encode(b));
        }
        let end = to.next("file.end");
        assert_eq!(end["sha256"], digest);
        // A silent fallback to the WSS business stream would lack the range proofs.
        assert_eq!(
            end["fx2"].as_array().unwrap().len(),
            if n > 8 * 1024 * 1024 { 4 } else { 1 }
        );
    });
    to.send(json!({"t":"file.done","id":id,"ok":true}));
    assert_eq!(from.next("file.done")["id"], id);
}

#[test]
fn paired_sessions_preserve_bytes_over_https_in_both_directions() {
    let host = EndPoint::start("host");
    let guest = EndPoint::start("guest");
    guest
        .cmd
        .send(Command::Connect(SocketAddrV4::new(
            Ipv4Addr::LOCALHOST,
            host.port,
        )))
        .unwrap();
    let code = host.code();
    assert_eq!(code, guest.code());
    host.cmd.send(Command::Confirm(code.clone())).unwrap();
    guest.cmd.send(Command::Confirm(code)).unwrap();
    let (a, b) = (host.session(), guest.session());
    transfer(&a, &b, "pull", 9 * 1024 * 1024 + 31);
    transfer(&b, &a, "put", binary::CHUNK + 9);
    host.stop();
    guest.stop();
}
