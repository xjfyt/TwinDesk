//! Exercise real TLS framing, authentication and both HTTPS roles using
//! temporary identities, ephemeral ports and generated payloads only.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{net::Ipv4Addr, thread};

const WAIT: Duration = Duration::from_secs(15);

#[test]
fn tablet_rejects_desktop_routes_and_unrelated_permissions() {
    for t in [
        "kvm.take",
        "kvm.release",
        "k.mm",
        "k.kd",
        "kvm.policy",
        "remote.state",
        "local.tablet.input",
        "td.chat.ready",
        "td.chat.text",
        "td.chat.ack",
    ] {
        assert!(!tablet_message(
            &serde_json::json!({"t":t,"route":1,"on":true})
        ));
    }
    assert!(!tablet_message(
        &serde_json::json!({"t":"pair.sync","feature":"cursor","dir":"out","on":true})
    ));
    assert!(!tablet_message(
        &serde_json::json!({"t":"kvm.link","on":"false"})
    ));
    assert!(tablet_message(&serde_json::json!({"t":"remote.hello"})));
}

struct EndPoint {
    cmd: Sender<Command>,
    events: Receiver<Event>,
    port: u16,
    worker: thread::JoinHandle<Result<()>>,
}

impl EndPoint {
    fn start(name: &str) -> Self {
        Self::listen(name, None)
    }

    fn listen(name: &str, phone: Option<PhoneTarget>) -> Self {
        Self::invited(name, phone, false)
    }

    fn invited(name: &str, phone: Option<PhoneTarget>, tablet: bool) -> Self {
        let name = name.to_owned();
        let (cmd, rx) = flume::bounded(8);
        let (tx, events) = flume::bounded(16);
        let worker = thread::spawn(move || {
            let dir = tempfile::tempdir()?;
            let config = Config {
                dir: dir.path().into(),
                name,
                port: 0,
                auto_reconnect: true,
                direct_only: false,
            };
            match phone {
                Some(target) if tablet => run_tablet(config, rx, tx, target),
                Some(target) => run_phone(config, rx, tx, target),
                None => run(config, rx, tx),
            }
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
        let msg = self.message();
        assert_eq!(kind(&msg), t);
        msg
    }

    fn message(&self) -> Value {
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            let msg = self.1.recv_deadline(deadline).unwrap();
            if matches!(kind(&msg), "ping" | "pong") {
                continue;
            }
            return msg;
        }
    }
}

fn transfer(from: &Session, to: &Session, id: &str, n: usize) {
    let bytes: Vec<_> = (0..n).map(|i| (i % 251) as u8).collect();
    transfer_bytes(from, to, id, &bytes);
}

// Reproduce the file worker's priority handoff on a real windowed link.
// Chunks already in the network can still arrive around the hold barrier.
fn priority_send(from: &Session, id: &str) {
    from.send(json!({"t":"file.hold","id":id,"on":true}));
    from.send(json!({"t":"file.offer","id":"paste","name":"tiny","size":4}));
    assert_eq!(from.next("file.accept")["id"], "paste");
    from.send(json!({"t":"file.chunk","id":"paste","seq":0,"data":STANDARD.encode(b"tiny")}));
    from.send(json!({"t":"file.end","id":"paste","sha256":hex::encode(store::sha256(b"tiny"))}));
    assert_eq!(from.next("file.done")["id"], "paste");
    from.send(json!({"t":"file.hold","id":id,"on":false}));
}

fn transfer_bytes(from: &Session, to: &Session, id: &str, bytes: &[u8]) {
    let n = bytes.len();
    let windowed = n > 32 * 1024 * 1024;
    let digest = hex::encode(store::sha256(bytes));
    from.send(json!({"t":"file.offer","id":id,"name":"sample","size":n}));
    assert_eq!(to.next("file.offer")["id"], id);
    to.send(json!({"t":"file.accept","id":id,"hold":1}));
    assert_eq!(from.next("file.accept")["id"], id);
    // Simulate a slow source. Once a full business chunk is available
    // the peer must be able to consume it without waiting for a whole span.
    let (first, delivered) = flume::bounded(1);
    thread::scope(|scope| {
        scope.spawn(|| {
            // Offset the producer chunks so a chunk crosses each fx2 range boundary.
            for (seq, b) in bytes.chunks(binary::CHUNK - 1).enumerate() {
                if seq == 2 {
                    delivered
                        .recv_timeout(WAIT)
                        .expect("first chunk stalled until span completion");
                }
                if windowed && seq == 86 {
                    priority_send(from, id);
                }
                from.send(json!({"t":"file.chunk","id":id,"seq":seq,"data":STANDARD.encode(b)}));
            }
            from.send(json!({"t":"file.end","id":id,"sha256":digest}));
        });
        let mut handoff = 0;
        for (seq, b) in bytes.chunks(binary::CHUNK).enumerate() {
            let msg = loop {
                let m = to.message();
                match (kind(&m), m["id"].as_str(), handoff) {
                    ("file.chunk", Some(key), _) if key == id => break m,
                    ("file.hold", Some(key), 0) if key == id => assert_eq!(m["on"], true),
                    ("file.offer", Some("paste"), 1) => {
                        to.send(json!({"t":"file.accept","id":"paste","hold":1}));
                    }
                    ("file.chunk", Some("paste"), 2) => {
                        assert_eq!(m["data"], STANDARD.encode(b"tiny"))
                    }
                    ("file.end", Some("paste"), 3) => {
                        assert_eq!(m["sha256"], hex::encode(store::sha256(b"tiny")));
                        to.send(json!({"t":"file.done","id":"paste","ok":true}));
                    }
                    ("file.hold", Some(key), 4) if key == id => assert_eq!(m["on"], false),
                    (t, key, stage) => panic!("unexpected {t} {key:?} at stage {stage}"),
                }
                handoff += 1;
            };
            assert_eq!(msg["seq"], seq);
            assert!(msg["data"] == STANDARD.encode(b));
            if seq == 0 {
                first.send(()).unwrap();
            }
        }
        assert_eq!(handoff, if windowed { 5 } else { 0 });
        let end = to.next("file.end");
        assert_eq!(end["sha256"], digest);
        if n > 32 * 1024 * 1024 {
            use aws_lc_rs::digest::{Context, SHA256};
            for lane in 0..4 {
                let mut hash = Context::new(&SHA256);
                for part in bytes.chunks(1024 * 1024).skip(lane).step_by(4) {
                    hash.update(part);
                }
                assert_eq!(end["fx2"][lane], hex::encode(hash.finish()));
            }
            assert!(end.get("fx2Whole").is_none());
        }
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
fn direct_mode_rejects_ordinary_inbound_and_outbound_then_allows_pairing_after_switch() {
    let host = EndPoint::start("host");
    let guest = EndPoint::start("guest");
    let ordinary = SocketAddrV4::new(Ipv4Addr::LOCALHOST, host.port);
    let status = |ep: &EndPoint| loop {
        match ep.events.recv_timeout(WAIT).unwrap() {
            Event::Status(s) => break s,
            Event::Paired(_) => continue,
            _ => panic!("unexpected connection or pairing"),
        }
    };
    host.cmd.send(Command::DirectOnly(true)).unwrap();
    assert_eq!(status(&host), "等待连接");
    host.cmd.send(Command::Connect(ordinary)).unwrap();
    assert!(status(&host).contains("169.254"));
    guest.cmd.send(Command::Connect(ordinary)).unwrap();
    loop {
        match guest.events.recv_timeout(WAIT).unwrap() {
            Event::Disconnected(_) => break,
            Event::Code { .. } | Event::Connected { .. } => panic!("ordinary route accepted"),
            _ => {}
        }
    }
    host.cmd.send(Command::DirectOnly(false)).unwrap();
    assert_eq!(status(&host), "等待连接");
    guest.cmd.send(Command::Connect(ordinary)).unwrap();
    assert_eq!(host.code(), guest.code());
    host.stop();
    guest.stop();
}

fn paired_endpoints() -> (EndPoint, EndPoint) {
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
    (host, guest)
}

#[test]
fn service_maintenance_recovers_either_role_and_shutdown_asks_for_retry() {
    let (host, guest) = paired_endpoints();
    let disconnected = |endpoint: &EndPoint| {
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            match endpoint.events.recv_deadline(deadline).unwrap() {
                Event::Disconnected(reason) => break reason,
                Event::Code { .. } | Event::Connected { .. } => panic!("unexpected login"),
                _ => {}
            }
        }
    };
    for local in [&host, &guest] {
        let sessions = (host.session(), guest.session());
        let (guard, until) = flume::bounded(0);
        local.cmd.send(Command::Maintenance(until)).unwrap();
        disconnected(&host);
        let reason = disconnected(&guest);
        if std::ptr::eq(local, &host) {
            assert!(reason.contains("重连"), "{reason}");
        }
        assert!(matches!(
            local.events.recv_timeout(WAIT),
            Ok(Event::MaintenanceReady(_))
        ));
        drop(sessions);
        drop(guard);
    }
    let (_host, _guest) = (host.session(), guest.session());
    host.cmd.send(Command::Shutdown).unwrap();
    assert!(disconnected(&guest).contains("重连"));
    host.stop();
    guest.stop();
}

#[test]
fn input_and_fresh_clipboard_survive_a_full_folder_stream() {
    let (host, guest) = paired_endpoints();
    let (a, b) = (host.session(), guest.session());
    let data = STANDARD.encode([0x51; 4096]);
    thread::scope(|scope| {
        scope.spawn(|| {
            for seq in 0..96 {
                a.send(json!({"t":"folder.chunk","id":"sync","seq":seq,"data":data}));
                if seq == 12 {
                    a.send(json!({"t":"clip","text":"one"}));
                    a.2.send_timeout(json!({"t":"kvm.policy","route":1}), WAIT)
                        .unwrap();
                } else if seq == 50 {
                    a.send(json!({"t":"clip","text":"two"}));
                    a.2.send_timeout(json!({"t":"kvm.release","route":1}), WAIT)
                        .unwrap();
                }
            }
            a.send(json!({"t":"folder.end","id":"sync"}));
        });
        let deadline = std::time::Instant::now() + WAIT;
        let mut chunks = 0;
        let mut texts = vec![];
        let mut input = vec![];
        let mut ended = false;
        while !ended || input.len() < 2 {
            let msg = b.1.recv_deadline(deadline).unwrap();
            match kind(&msg) {
                "ping" | "pong" => {}
                "folder.chunk" => {
                    assert_eq!(msg["seq"], chunks);
                    assert_eq!(msg["data"], data);
                    chunks += 1;
                }
                "clip" => texts.push(msg["text"].as_str().unwrap().to_owned()),
                "kvm.policy" | "kvm.release" => input.push(kind(&msg).to_owned()),
                "folder.end" => {
                    assert_eq!(chunks, 96);
                    assert_eq!(texts, ["one", "two"]);
                    ended = true;
                }
                t => panic!("unexpected frame: {t}"),
            }
        }
        assert_eq!(input, ["kvm.policy", "kvm.release"]);
    });
    host.stop();
    guest.stop();
}

#[test]
fn fx2_windowed_paired_sessions_reassemble_unaligned_upload_and_pull() {
    // Start each direction on a fresh link. A busy machine can legitimately
    // select single-stream fx after the first transfer's heartbeat samples.
    let bytes: Vec<_> = (0..35 * 1024 * 1024 + 31)
        .map(|i| (i % 251) as u8)
        .collect();
    for pull in [true, false] {
        let (host, guest) = paired_endpoints();
        let (a, b) = (host.session(), guest.session());
        if pull {
            transfer_bytes(&a, &b, "window_pull", &bytes[..32 * 1024 * 1024 + 1]);
        } else {
            transfer_bytes(&b, &a, "window_put", &bytes);
        }
        host.stop();
        guest.stop();
    }
}

// Use the same regular business lane as the primary chat router. No
// clipboard command, file offer or auxiliary socket is involved.
fn direct_text(a: &Session, b: &Session) {
    let (left, right) = ("12".repeat(16), "34".repeat(16));
    for (from, to, token) in [(a, b, &left), (b, a, &right)] {
        from.send(json!({"t":"td.chat.ready","id":token}));
        assert_eq!(to.next("td.chat.ready")["id"], *token);
    }
    let text = "插入文本".repeat(681);
    let message = json!({"t":"td.chat.text","from":left,"to":right,"seq":1,"text":text});
    a.send(message.clone());
    assert_eq!(b.next("td.chat.text"), message);
    let ack = json!({"t":"td.chat.ack","from":right,"to":left,"seq":1});
    b.send(ack.clone());
    assert_eq!(a.next("td.chat.ack"), ack);
}

#[test]
fn paired_sessions_preserve_bytes_over_https_in_both_directions() {
    let (host, guest) = paired_endpoints();
    let (a, b) = (host.session(), guest.session());
    for msg in [
        json!({"t":"folder.page","entries":["x".repeat(150_000)]}),
        json!({"t":"device.hello","desktop":1}),
        json!({"t":"notify.policy","receive":false}),
    ] {
        a.send(msg.clone());
        assert_eq!(b.next(kind(&msg)), msg);
    }
    direct_text(&a, &b);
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

// Reproduce Android Link.kt / iOS Link.swift directly, without letting the
// Rust dialer add its own binary and input capabilities to the handshake.
#[tokio::test(flavor = "current_thread")]
async fn mobile_v1_pairing_needs_both_confirmations_and_keeps_json() {
    for (os, dedicated, tablet) in [
        ("android", false, false),
        ("ios", false, false),
        ("android", true, false),
        ("ios", true, false),
        ("android", true, true),
    ] {
        let id = "a2".repeat(16);
        let host = EndPoint::invited(
            "Desktop",
            dedicated.then(|| PhoneTarget {
                id: id.clone(),
                ip: Ipv4Addr::LOCALHOST,
            }),
            tablet,
        );
        let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, host.port);
        let (mut socket, fp) = wire::dial(address, None, None).await.unwrap();
        let nw = [7u8; 16];
        wire::send(
            &mut socket,
            &json!({
                "t":"pair.start","v":1,"id":id,"name":"Phone","os":os,
                "commit":hex::encode(store::sha256(&nw))
            }),
        )
        .await
        .unwrap();
        let reply = wire::recv(&mut socket, false).await.unwrap();
        assert_eq!(reply["t"], "pair.nonce");
        let nm = hex::decode(reply["nonce"].as_str().unwrap()).unwrap();
        wire::send(
            &mut socket,
            &json!({"t":"pair.reveal","nonce":hex::encode(nw)}),
        )
        .await
        .unwrap();
        let proof = [b"macshare-sas-v1".as_slice(), &fp, &nw, &nm].concat();
        let n = u32::from_be_bytes(store::sha256(&proof)[..4].try_into().unwrap());
        let code = host.code();
        assert_eq!(code, format!("{:06}", n % 1_000_000));
        wire::send(&mut socket, &json!({"t":"pair.confirm"}))
            .await
            .unwrap();
        assert!(
            timeout(Duration::from_millis(30), wire::recv(&mut socket, false))
                .await
                .is_err()
        );
        host.cmd.send(Command::Confirm(code)).unwrap();
        let ok = wire::recv(&mut socket, false).await.unwrap();
        assert_eq!(ok["t"], "pair.ok");
        let mut hello = json!({
            "t":"hello","v":1,"id":id,"name":"Phone","os":os,
            "token":ok["token"],"fx":1,"fx2":1
        });
        if os == "android" {
            hello["fxPlain"] = 1.into();
        }
        if dedicated {
            hello["il"] = json!({"v":1,"port":12345});
            hello["rustBin"] = 1.into();
            hello["rustBulk"] = 1.into();
        }
        wire::send(&mut socket, &hello).await.unwrap();
        let welcome = wire::recv(&mut socket, false).await.unwrap();
        assert_eq!(welcome["t"], "welcome");
        assert_eq!(welcome["macId"], ok["macId"]);
        assert_eq!(welcome.get("tdTablet"), tablet.then_some(&json!(1)));
        assert!(welcome.get("fxPlain").is_none() && welcome.get("rustBin").is_none());
        assert!(welcome.get("il").is_none());
        let session = loop {
            match host.events.recv_timeout(WAIT).unwrap() {
                Event::Connected {
                    binary,
                    input_lane,
                    fast_files,
                    outgoing,
                    incoming,
                    input_outgoing,
                    ..
                } => {
                    assert!(!binary && !input_lane);
                    assert_eq!(fast_files, Some("fx2"));
                    break Session(outgoing, incoming, input_outgoing);
                }
                Event::Disconnected(reason) => panic!("{reason}"),
                _ => {}
            }
        };
        if tablet {
            for kind in ["k.kd", "kvm.take", "phone.in", "hub.state", "media.albums"] {
                wire::send(&mut socket, &json!({"t":kind})).await.unwrap();
            }
            let ticket = "ab".repeat(16);
            for frame in [
                json!({"t":"td.chat.hello","version":1}),
                json!({"t":"td.chat.text","from":ticket,"to":"cd".repeat(16),"seq":1,"text":"中文".repeat(1362)}),
                json!({"t":"deck.hello"}),
                json!({"t":"deck.run","id":ticket}),
                json!({"t":"td.preview.state","id":ticket,"state":"started"}),
                json!({"t":"td.preview.frame","id":ticket,"seq":1,"data":"A".repeat(256*1024)}),
            ] {
                wire::send(&mut socket, &frame).await.unwrap();
                assert_eq!(session.next(kind(&frame)), frame);
            }
            let metrics = json!({"w":1920,"h":1080,"dpi":240,"rot":0});
            wire::send(
                &mut socket,
                &json!({"t":"phone.info","display":metrics,
                "wallpaper":"w".repeat(150_000)}),
            )
            .await
            .unwrap();
            assert_eq!(
                session.next("phone.info"),
                json!({"t":"phone.info","display":metrics})
            );
            for kind in [
                "phone.input",
                "remote.hello",
                "remote.mm",
                "remote.release",
                "kvm.link",
            ] {
                let packet = json!({"t":kind,"on":true});
                wire::send(&mut socket, &packet).await.unwrap();
                assert_eq!(session.next(kind), packet);
            }
        }
        for message in [
            json!({"t":"clip.policy","accept":true,"images":false}),
            json!({"t":"clip","text":"手机文本"}),
            json!({"t":"file.offer","id":"abc","name":"item","size":3,"drop":"send","batch":"batch","rel":"item","index":0,"count":1,"bytes":3}),
        ] {
            wire::send(&mut socket, &message).await.unwrap();
            if tablet || !dedicated || kind(&message) == "file.offer" {
                assert_eq!(session.next(kind(&message)), message);
            }
        }
        let sent = if tablet {
            json!({"t":"phone.in","a":"m","x":23,"y":45})
        } else if dedicated {
            json!({"t":"file.refuse","id":"abc","why":"not_allowed"})
        } else {
            json!({"t":"clip","text":"桌面文本"})
        };
        if tablet {
            session.2.send(sent.clone()).unwrap();
        } else {
            session.send(sent.clone());
        }
        loop {
            let response = wire::recv(&mut socket, true).await.unwrap();
            if response["t"] != "ping" {
                assert_eq!(response, sent);
                break;
            }
        }
        if tablet {
            drop(socket);
            while !matches!(
                host.events.recv_timeout(WAIT).unwrap(),
                Event::Disconnected(_)
            ) {}
            assert!(matches!(
                host.events.recv_timeout(WAIT),
                Err(flume::RecvTimeoutError::Disconnected)
            ));
        }
        host.stop();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn phone_listener_rejects_wrong_route_or_platform_before_pairing() {
    let id = "a2".repeat(16);
    for (ip, claimed, os) in [
        (Ipv4Addr::LOCALHOST, "b3".repeat(16), "android"),
        (Ipv4Addr::LOCALHOST, id.clone(), "mac"),
        (Ipv4Addr::LOCALHOST, id.clone(), "ios"),
        (Ipv4Addr::new(192, 168, 1, 12), id.clone(), "ios"),
    ] {
        let host = EndPoint::invited(
            "Desktop",
            Some(PhoneTarget { id: id.clone(), ip }),
            os == "ios" && ip == Ipv4Addr::LOCALHOST,
        );
        let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, host.port);
        let (mut socket, _) = wire::dial(address, None, None).await.unwrap();
        wire::send(
            &mut socket,
            &json!({"t":"pair.start","v":1,"id":claimed,"os":os,"commit":"ac".repeat(32)}),
        )
        .await
        .unwrap();
        let error = wire::recv(&mut socket, false).await.unwrap_err();
        assert_eq!(error.to_string(), "对方拒绝了配对");
        host.stop();
    }
}

#[test]
fn saved_phone_is_reported_until_explicitly_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let id = "a2".repeat(16);
    let mut store = Store::open(dir.path()).unwrap();
    store
        .remember(&id, |p| p.token_hash = Some([7; 32]))
        .unwrap();
    let local = store.id().to_owned();
    drop(store);
    assert_eq!(phone_pair(dir.path(), false).unwrap().unwrap().id, id);
    assert!(phone_pair(dir.path(), true).unwrap().is_none());
    let store = Store::open(dir.path()).unwrap();
    assert!(store.peer().is_none());
    assert_eq!(store.id(), local);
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
            phone: None,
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

#[test]
fn usb_pair_input_clipboard_and_file_without_network_side_channels() {
    let (a, b) = tokio::io::duplex(4096);
    let host = EndPoint::start("usb-host");
    let guest = EndPoint::start("usb-guest");
    host.cmd
        .send(Command::Usb(usb::Request::simulated(false, a)))
        .unwrap();
    guest
        .cmd
        .send(Command::Usb(usb::Request::simulated(true, b)))
        .unwrap();
    let digits = host.code();
    assert_eq!(digits, guest.code());
    host.cmd.send(Command::Confirm(digits.clone())).unwrap();
    guest.cmd.send(Command::Confirm(digits)).unwrap();
    let session = |ep: &EndPoint| loop {
        match ep.events.recv_timeout(WAIT).unwrap() {
            Event::Connected {
                input_outgoing,
                outgoing,
                incoming,
                binary,
                input_lane,
                fast_files,
                usb,
                lan,
                direct,
                ..
            } => {
                assert!(
                    usb && binary
                        && !lan
                        && !input_lane
                        && fast_files.is_none()
                        && direct.is_none()
                );
                break Session(outgoing, incoming, input_outgoing);
            }
            Event::Paired(Some(p)) => assert!(p.address.is_none()),
            Event::Disconnected(reason) => panic!("{reason}"),
            _ => {}
        }
    };
    let h = session(&host);
    let g = session(&guest);
    h.2.send(json!({"t":"k.mm","route":1,"dx":6,"dy":-1}))
        .unwrap();
    assert_eq!(g.next("k.mm")["dx"], 6.);
    direct_text(&h, &g);
    let text = "串口测试".repeat(256);
    g.send(json!({"t":"clip.text","text":text}));
    assert_eq!(h.next("clip.text")["text"], text);
    let bytes = STANDARD.encode(vec![5; 4096]);
    h.send(json!({"t":"file.chunk","id":"cable","seq":0,"data":bytes}));
    assert_eq!(g.next("file.chunk")["data"], bytes);
    host.stop();
    loop {
        match guest.events.recv_timeout(WAIT).unwrap() {
            Event::Disconnected(_) => break,
            Event::Connected { .. } => panic!("unexpected reconnect"),
            _ => {}
        }
    }
    guest.stop();
}

#[test]
fn usb_wait_is_cancellable_before_tls() {
    let (a, _b) = tokio::io::duplex(256);
    let host = EndPoint::start("waiting");
    host.cmd
        .send(Command::Usb(usb::Request::simulated(false, a)))
        .unwrap();
    while !matches!(
        host.events.recv_timeout(WAIT).unwrap(),
        Event::UsbOpening { guest: false }
    ) {}
    host.cmd.send(Command::Cancel).unwrap();
    let deadline = std::time::Instant::now() + WAIT;
    loop {
        match host.events.recv_deadline(deadline).unwrap() {
            Event::Paired(None) => continue,
            Event::Disconnected(_) => break,
            _ => panic!("unexpected USB login after cancellation"),
        }
    }
    host.stop();
}

#[tokio::test(flavor = "current_thread")]
async fn usb_tablet_requires_the_previously_paired_android() {
    let dir = tempfile::tempdir().unwrap();
    let id = "a4".repeat(16);
    let token = "ab".repeat(32);
    let mut store = Store::open(dir.path()).unwrap();
    store
        .remember(&id, |p| {
            p.token_hash = Some(store::sha256(token.as_bytes()))
        })
        .unwrap();
    let fp = store.fp;
    drop(store);
    for reconnect in [false, true] {
        let config = Config {
            dir: dir.path().into(),
            name: "Desktop".into(),
            port: 0,
            auto_reconnect: false,
            direct_only: false,
        };
        let target = PhoneTarget {
            id: id.clone(),
            ip: Ipv4Addr::LOCALHOST,
        };
        let (cmd, rx) = flume::bounded(8);
        let (tx, events) = flume::bounded(16);
        let worker = thread::spawn(move || run_tablet_usb(config, rx, tx, target));
        let Event::Ready { port, .. } = events.recv_timeout(WAIT).unwrap() else {
            panic!()
        };
        let host = EndPoint {
            cmd,
            events,
            port,
            worker,
        };
        let (mut socket, _) = wire::dial(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port), None, None)
            .await
            .unwrap();
        let msg = if reconnect {
            json!({"t":"hello","v":1,"id":id,"os":"android","token":token,"fx":1})
        } else {
            json!({"t":"pair.start","v":1,"id":id,"os":"android","commit":"aa".repeat(32)})
        };
        wire::send(&mut socket, &msg).await.unwrap();
        let reply = wire::recv(&mut socket, false).await;
        if reconnect {
            let reply = reply.unwrap();
            assert_eq!(reply["t"], "welcome");
            assert!(reply["fx"].is_string());
            loop {
                match host.events.recv_timeout(WAIT).unwrap() {
                    Event::Connected {
                        id: paired,
                        lan,
                        usb,
                        ..
                    } => {
                        assert_eq!(paired, id);
                        assert!(
                            !lan && !usb,
                            "ADB reverse is loopback TCP, not LAN or serial"
                        );
                        break;
                    }
                    Event::Disconnected(reason) => panic!("{reason}"),
                    _ => {}
                }
            }
        } else {
            assert_eq!(reply.unwrap_err().to_string(), "对方拒绝了配对");
        }
        drop(socket);
        host.stop();
    }
    assert_eq!(Store::open(dir.path()).unwrap().fp, fp);
}
