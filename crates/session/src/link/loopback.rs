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
                    auto_reconnect: true,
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
                    input_outgoing,
                    outgoing,
                    incoming,
                    binary,
                    fast_files,
                    ..
                } => {
                    assert!(binary);
                    assert_eq!(fast_files, Some("fx2"));
                    return Session(outgoing, incoming, input_outgoing);
                }
                Event::Disconnected(s) => panic!("{s}"),
                _ => {}
            }
        }
    }

    fn stats(&self, tx: u64, rx: u64) -> Stats {
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            match self.events.recv_deadline(deadline).unwrap() {
                Event::Stats(s)
                    if s.tx_bytes >= tx
                        && s.rx_bytes >= rx
                        && s.input_udp
                        && s.rtt_ms.is_some() =>
                {
                    return s;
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

struct Session(Sender<Value>, Receiver<Value>, Sender<Value>);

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
    for msg in [
        json!({"t":"folder.page","entries":["x".repeat(150_000)]}),
        json!({"t":"device.hello","desktop":1}),
        json!({"t":"notify.policy","receive":false}),
    ] {
        a.send(msg.clone());
        assert_eq!(b.next(kind(&msg)), msg);
    }
    // Bulk frames must round-trip after authenticated desktop negotiation.
    for t in [
        "clip.image.part",
        "folder.chunk",
        "media.frame",
        "media.audio",
    ] {
        let msg = json!({"t":t,"id":"test","seq":1,"data":STANDARD.encode([0x42;3840])});
        a.send(msg.clone());
        assert_eq!(b.next(t), msg);
    }
    for t in ["kvm.policy", "kvm.release"] {
        let m = json!({"t":t,"route":1});
        a.2.send_timeout(m.clone(), WAIT).unwrap();
        assert_eq!(b.next(t), m);
    }
    transfer(&a, &b, "pull", 9 * 1024 * 1024 + 31);
    transfer(&b, &a, "put", binary::CHUNK + 9);
    let sent = 9 * 1024 * 1024 + 31 + 150_000;
    let received = binary::CHUNK as u64 + 9;
    for stats in [host.stats(sent, received), guest.stats(received, sent)] {
        assert_eq!(stats.file_channel, Some("fx2"));
        assert!(!stats.file_fallback && !stats.input_fallback);
    }
    host.stop();
    guest.stop();
}

#[tokio::test(flavor = "current_thread")]
async fn candidate_must_prove_both_certificate_and_welcome_before_address_changes() {
    let host_dir = tempfile::tempdir().unwrap();
    let host = Store::open(host_dir.path()).unwrap();
    let mut listener = Listener::bind(0, &host).await.unwrap();
    let candidate = SocketAddrV4::new(Ipv4Addr::LOCALHOST, listener.port().unwrap());
    let old = "192.168.1.12:47800".parse().unwrap();
    for (certificate, identity) in [(false, true), (true, false), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        store
            .remember(host.id(), |p| {
                p.pin = Some(store::Pin {
                    fp: if certificate { host.fp } else { [0; 32] },
                    address: Some(old),
                    token: "ab".repeat(32),
                });
            })
            .unwrap();
        let (_cmd, commands) = flume::bounded(4);
        let (events, rx) = flume::bounded(16);
        let mut worker = Worker {
            name: "guest".into(),
            recovery: Recovery::new(&store, true),
            store,
            attempts: Attempts::default(),
            commands,
            events,
            manual: None,
        };
        let server = async {
            let mut incoming = listener.next(None).await;
            assert!(certificate, "a different certificate received a hello");
            assert_eq!(kind(&incoming.first), "hello");
            let id = if identity {
                host.id()
            } else {
                "not-the-paired-id"
            };
            wire::send(
                &mut incoming.socket,
                &json!({"t":"welcome","v":1,"macId":id}),
            )
            .await
            .unwrap();
            wire::finish(&mut incoming.socket, Some(error("released", "done"))).await;
            std::future::pending::<()>().await;
        };
        let (_tx, requests) = flume::bounded(1);
        let start = Start::Guest {
            address: candidate,
            automatic: true,
        };
        tokio::select! {
            result = timeout(WAIT, worker.drive(start, requests)) => assert!(!result.unwrap().unwrap()),
            () = server => unreachable!(),
        }
        let ok = certificate && identity;
        let events = rx.drain().collect::<Vec<_>>();
        assert!(!events.iter().any(|e| matches!(e, Event::Code { .. })));
        assert_eq!(
            events.iter().any(|e| matches!(e, Event::Connected { .. })),
            ok
        );
        assert!(worker.recovery.deadline().is_none());
        let saved = Store::open(dir.path()).unwrap();
        assert_eq!(
            saved.peer().unwrap().pin.as_ref().unwrap().address,
            Some(if ok { candidate } else { old })
        );
    }
}
