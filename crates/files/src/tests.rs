use super::*;
use serde_json::json;
use std::{fs, path::Path, thread};
use tempfile::tempdir;

const WAIT: Duration = Duration::from_secs(5);

struct Worker {
    commands: Sender<Command>,
    events: Receiver<Event>,
    wire: Receiver<Value>,
    thread: thread::JoinHandle<Result<()>>,
}

impl Worker {
    fn start(directory: &Path, store: &ResumeStore, peer: &str) -> Self {
        let settings = Settings {
            directory: directory.to_owned(),
            receive: true,
            send: true,
            copy: true,
            paste: true,
            auto_copy: true,
            auto_paste: true,
        };
        let (commands, cmd) = flume::bounded(16);
        let (tx, events) = flume::bounded(64);
        let (outgoing, wire) = flume::bounded(16);
        let store = store.clone();
        let peer = peer.to_owned();
        let thread =
            thread::spawn(move || run_with_resume(settings, cmd, tx, outgoing, store, peer));
        Self {
            commands,
            events,
            wire,
            thread,
        }
    }

    fn command(&self, cmd: Command) {
        self.commands.send_timeout(cmd, WAIT).unwrap();
    }

    fn deliver(&self, msg: Value) {
        self.command(Command::Wire(msg));
    }

    fn next(&self, kind: &str) -> Value {
        let msg = self.wire.recv_timeout(WAIT).unwrap();
        assert_eq!(msg["t"], kind);
        msg
    }

    fn wait_for(&self, test: impl Fn(&Event) -> bool) -> Event {
        loop {
            let event = self.events.recv_timeout(WAIT).unwrap();
            if test(&event) {
                return event;
            }
        }
    }

    fn stop(self) {
        drop(self.commands);
        self.thread.join().unwrap().unwrap();
    }
}

#[test]
fn early_write_failure_skips_read_ahead_and_preserves_batch_and_queue() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("a"), vec![0x41; 2 * 1024 * 1024]).unwrap();
    fs::write(source.join("b"), "declined").unwrap();
    fs::write(source.join("c"), "abc").unwrap();
    fs::write(root.path().join("queued"), "next").unwrap();
    let worker = Worker::start(root.path(), &ResumeStore::default(), "peer");
    worker.command(Command::Send(vec![source.clone()]));
    let first = worker.next("file.offer");
    assert_eq!(first["count"], 3);
    fs::write(source.join("new"), "never selected").unwrap();
    worker.command(Command::Send(vec![root.path().join("queued")]));
    worker.deliver(json!({"t":"file.accept", "id":first["id"]}));
    assert_eq!(worker.next("file.chunk")["id"], first["id"]);
    worker.deliver(json!({"t":"file.done","id":first["id"],"ok":false,"error":"write"}));
    worker.wait_for(|e| matches!(e, Event::Status(s) if s.contains("对方保存文件失败")));
    // Already dispatched frames cannot be recalled, but the source is
    // retired before reaching its end and must not be read as the next file.
    let second = loop {
        let msg = worker.wire.recv_timeout(WAIT).unwrap();
        if msg["t"] == "file.offer" {
            break msg;
        }
        assert_eq!(msg["t"], "file.chunk");
        assert_eq!(msg["id"], first["id"]);
    };
    assert_eq!(second["batch"], first["batch"]);
    assert_eq!(second["index"], 1);
    worker.deliver(json!({"t":"file.refuse","id":second["id"],"why":"busy"}));
    let third = worker.next("file.offer");
    assert_eq!(third["batch"], first["batch"]);
    assert_eq!(third["rel"], "source/c");
    assert_eq!(third["index"], 2);
    worker.deliver(json!({"t":"file.done","id":first["id"],"ok":false}));
    worker.deliver(json!({"t":"file.accept","id":third["id"]}));
    let chunk = worker.next("file.chunk");
    assert_eq!(chunk["id"], third["id"]);
    assert_eq!(chunk["data"], "YWJj");
    assert_eq!(worker.next("file.end")["id"], third["id"]);
    worker.deliver(json!({"t":"file.done","id":third["id"],"ok":true}));
    worker.wait_for(|e| matches!(e,Event::Status(s) if s.contains("2 个发送失败")));
    let queued = worker.next("file.offer");
    assert_ne!(queued["batch"], first["batch"]);
    assert_eq!(queued["name"], "queued");
    worker.stop();
}

#[test]
fn refused_clipboard_batch_releases_queued_ordinary_send() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    fs::write(&source, "content").unwrap();
    let worker = Worker::start(root.path(), &ResumeStore::default(), "peer");
    worker.command(Command::Copy(vec![source.clone(), source.clone()]));
    let manifest = worker.next("fclip.offer");
    worker.deliver(json!({"t":"fclip.paste","id":manifest["id"]}));
    let first = worker.next("file.offer");
    worker.command(Command::Send(vec![source]));
    worker.deliver(json!({"t":"file.refuse","id":first["id"],"why":"busy"}));
    assert_eq!(worker.next("file.cancel")["stop"], true);
    assert_eq!(worker.next("fclip.gone")["id"], manifest["id"]);
    assert_eq!(worker.next("file.offer")["drop"], "send");
    worker.stop();
}

#[test]
fn paste_status_survives_bulk_progress_and_precedes_clipboard_publication() {
    let (events, rx) = flume::bounded(1);
    let (wire, _out) = flume::bounded(1);
    let mut output = Output::new(events);
    output.status("busy");
    output.paste_status("preparing");
    output.paste_status("receiving");
    output.clipboard = Some(Event::ClipboardFiles(vec![], 42, std::sync::Weak::new()));
    rx.recv().unwrap();
    output.progress("unrelated", false, 1, 2);
    output.flush(&wire, (false, false), (false, false)).unwrap();
    assert!(matches!(rx.try_recv(), Ok(Event::Progress { .. })));
    output.flush(&wire, (false, false), (false, false)).unwrap();
    assert!(matches!(rx.try_recv(), Ok(Event::PasteStatus(s)) if s == "receiving"));
    output.flush(&wire, (false, false), (false, false)).unwrap();
    assert!(matches!(rx.try_recv(), Ok(Event::ClipboardFiles(_, 42, _))));
}

#[test]
fn full_ui_queue_preserves_the_latest_summary_without_stale_status_replay() {
    let (events, rx) = flume::bounded(1);
    let (wire, _out) = flume::bounded(1);
    let mut output = Output::new(events);
    output.status("first");
    output.status("old");
    output.status("summary");
    output.flush(&wire, (false, false), (false, false)).unwrap();
    rx.recv().unwrap();
    output.flush(&wire, (false, false), (false, false)).unwrap();
    assert!(matches!(rx.recv_timeout(WAIT).unwrap(), Event::Status(s) if s == "summary"));
    output.status("first");
    output.status("stale");
    rx.recv().unwrap();
    output.progress("new", false, 1, 2);
    assert!(matches!(
        rx.recv_timeout(WAIT).unwrap(),
        Event::Progress { .. }
    ));
    output.flush(&wire, (false, false), (false, false)).unwrap();
    assert!(rx.is_empty());
}

#[test]
fn interrupted_batch_resumes_only_missing_bytes_with_fresh_ids_and_confirmed_history() {
    interrupted_batch(false, false);
}

#[test]
fn restart_requires_continue_and_reuses_verified_prefix_and_directory() {
    interrupted_batch(true, false);
}

#[test]
fn live_journal_restores_only_verified_progress_without_shutdown() {
    interrupted_batch(true, true);
}

fn interrupted_batch(restart: bool, live: bool) {
    let root = tempdir().unwrap();
    let src = root.path().join("src");
    let dst = root.path().join("dst");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a"), b"already sent").unwrap();
    let data: Vec<u8> = (0..1_300_005).map(|n| (n % 251) as u8).collect();
    fs::write(src.join("b"), &data).unwrap();
    let (left, right) = (tempdir().unwrap(), tempdir().unwrap());
    let (outbox, inbox) = if live {
        (
            ResumeStore::load(left.path()).unwrap(),
            ResumeStore::load(right.path()).unwrap(),
        )
    } else {
        (ResumeStore::default(), ResumeStore::default())
    };
    let a = Worker::start(&src, &outbox, "B");
    let b = Worker::start(&dst, &inbox, "A");
    a.command(Command::Send(vec![src.clone()]));
    b.deliver(a.next("file.offer"));
    a.deliver(b.next("file.accept"));
    b.deliver(a.next("file.chunk"));
    b.deliver(a.next("file.end"));
    a.deliver(b.next("file.done"));
    let offer = a.next("file.offer");
    b.deliver(offer.clone());
    a.deliver(b.next("file.accept"));
    b.deliver(a.next("file.chunk"));
    // In-order barrier: the receiver has processed the first chunk.
    b.deliver(json!({"t":"file.offer","id":"probe","name":"probe","size":0}));
    assert_eq!(b.next("file.accept")["id"], "probe");
    // Read each live journal before either worker gets a chance to export
    // its shutdown state. These are isolated temporary profiles.
    let crashed = live.then(|| {
        let deadline = Instant::now() + WAIT;
        for dir in [&left, &right] {
            let file = dir.path().join(".transfer-live-v1");
            while !file.is_file() {
                assert!(Instant::now() < deadline, "missing live journal");
                thread::sleep(Duration::from_millis(40));
            }
            assert!(file.metadata().unwrap().len() < 8192);
            #[cfg(any(windows, target_os = "macos"))]
            assert!(
                !fs::read(&file)
                    .unwrap()
                    .windows(6)
                    .any(|s| s == br#""peer""#)
            );
        }
        (
            ResumeStore::load(left.path()).unwrap(),
            ResumeStore::load(right.path()).unwrap(),
        )
    });
    a.stop();
    b.stop();
    assert_eq!(fs::read_dir(dst.join("src")).unwrap().count(), 1);
    assert!(outbox.take("C").1.is_none());
    assert!(inbox.take("C").2.is_none());

    let (outbox, inbox) = if let Some(pair) = crashed {
        pair
    } else if restart {
        let reload = |store: ResumeStore| {
            let profile = tempdir().unwrap();
            store.shutdown(profile.path()).unwrap();
            #[cfg(any(windows, target_os = "macos"))]
            assert!(
                !fs::read(profile.path().join(".transfer-v1"))
                    .unwrap()
                    .windows(6)
                    .any(|s| s == br#""peer""#)
            );
            let store = ResumeStore::load(profile.path()).unwrap();
            assert_eq!(fs::read_dir(profile.path()).unwrap().count(), 0);
            store
        };
        (reload(outbox), reload(inbox))
    } else {
        (outbox, inbox)
    };
    let a = Worker::start(&src, &outbox, "B");
    let b = Worker::start(&dst, &inbox, "A");
    if restart {
        a.wait_for(|e| {
            matches!(
                e,
                Event::SendState {
                    active: true,
                    paused: true
                }
            )
        });
        a.command(Command::Pause(false));
    }
    let retry = a.next("file.offer");
    assert_eq!(retry["count"], 1);
    assert_eq!(retry["cont"], offer["batch"]);
    assert_eq!(retry["resumeId"], offer["resumeId"]);
    assert_ne!(retry["id"], offer["id"]);
    b.deliver(retry);
    let accept = b.next("file.accept");
    assert_eq!(accept["offset"], 65536);
    a.deliver(accept);
    for side in [&a, &b] {
        side.wait_for(|e| matches!(e, Event::Progress { bytes: 65536, .. }));
    }
    let mut bytes = 0;
    let mut seq = 0;
    while bytes < data.len() as u64 - 65536 {
        let frame = a.next("file.chunk");
        assert_eq!(frame["seq"], seq);
        seq += 1;
        bytes += decoded_len(frame["data"].as_str().unwrap());
        b.deliver(frame);
    }
    assert_eq!(bytes + 65536, data.len() as u64);
    b.deliver(a.next("file.end"));
    let done = b.next("file.done");
    assert_eq!(done["ok"], true);
    assert!(
        !a.events
            .drain()
            .any(|e| matches!(e, Event::Completed { .. }))
    );
    a.deliver(done);
    for (side, direction) in [(&a, false), (&b, true)] {
        side.wait_for(|e| {
            matches!(e, Event::Completed {received, bytes, name}
            if *received == direction && *bytes == data.len() as u64 && name.ends_with('b'))
        });
    }
    b.wait_for(|e| matches!(e, Event::Done(path, Some(_), _) if path.ends_with("src/b")));
    assert_eq!(fs::read(dst.join("src/b")).unwrap(), data);
    assert_eq!(fs::read_dir(&dst).unwrap().count(), 1);
    a.stop();
    b.stop();
}

#[test]
fn reconnect_rejects_changed_source_and_false_prefix_before_emitting_bytes() {
    for edit in [false, true] {
        let root = tempdir().unwrap();
        let path = root.path().join("item");
        fs::write(&path, b"original").unwrap();
        let store = ResumeStore::default();
        let a = Worker::start(root.path(), &store, "B");
        a.command(Command::Send(vec![path.clone()]));
        a.next("file.offer");
        a.stop();
        if edit {
            fs::rename(&path, root.path().join("old")).unwrap();
            fs::write(&path, b"replaced").unwrap();
        }
        let a = Worker::start(root.path(), &store, "B");
        let m = a.next("file.offer");
        let mut accept = json!({"t":"file.accept","id":m["id"]});
        if !edit {
            accept["resumeId"] = m["resumeId"].clone();
            accept["offset"] = json!(3);
            accept["prefixSha256"] = json!("0".repeat(64));
        }
        a.deliver(accept);
        assert_eq!(a.next("file.cancel")["id"], m["id"]);
        a.stop();
        assert!(store.take("B").1.is_none());
    }
}

#[test]
fn cancellation_and_forget_revoke_anonymous_receives_and_stale_writers() {
    for cancel in [true, false] {
        let dst = tempdir().unwrap();
        let store = ResumeStore::default();
        let b = Worker::start(dst.path(), &store, "A");
        b.deliver(
            json!({"t":"file.offer","id":"f","name":"item","size":3,"drop":"send",
            "batch":"b","count":1,"resumeId":uuid::Uuid::new_v4().to_string()}),
        );
        b.next("file.accept");
        b.deliver(json!({"t":"file.chunk","id":"f","seq":0,"data":"YWJj"}));
        b.wait_for(|e| matches!(e, Event::Progress { bytes: 3, .. }));
        if cancel {
            b.command(Command::Cancel);
        } else {
            store.clear();
        }
        b.stop();
        assert!(store.take("A").2.is_none());
        assert_eq!(fs::read_dir(dst.path()).unwrap().count(), 0);
    }
}

#[test]
fn revoked_worker_can_only_checkpoint_after_processing_the_latest_reset() {
    for race in [true, false] {
        let dir = tempdir().unwrap();
        let path = dir.path().join("new.txt");
        fs::write(&path, b"next").unwrap();
        let store = ResumeStore::default();
        let sender = Worker::start(dir.path(), &store, "peer");
        sender.command(Command::Send(vec![path.clone()]));
        sender.next("file.offer");
        let first = store.clear();
        // A second cancellation may reach the supervisor before the router
        // has applied the first. An older acknowledgement must not undo it.
        if race {
            store.clear();
        }
        sender.command(Command::Cancel);
        sender.command(Command::Rearm(first));
        sender.command(Command::Send(vec![path]));
        sender.next("file.cancel");
        sender.next("file.offer");
        sender.stop();
        assert_eq!(store.take("peer").1.is_some(), !race);
    }
}

#[test]
fn paused_retry_waits_for_user_and_legacy_accept_cannot_duplicate_a_lost_ack() {
    let root = tempdir().unwrap();
    let src = root.path().join("item");
    fs::write(&src, b"abc").unwrap();
    let store = ResumeStore::default();
    let a = Worker::start(root.path(), &store, "B");
    a.command(Command::Send(vec![src]));
    let m = a.next("file.offer");
    a.command(Command::Pause(true));
    a.deliver(json!({"t":"file.accept","id":m["id"],"hold":1}));
    assert_eq!(a.next("file.hold")["on"], true);
    a.stop();

    let a = Worker::start(root.path(), &store, "B");
    a.wait_for(|e| {
        matches!(
            e,
            Event::SendState {
                active: true,
                paused: true
            }
        )
    });
    assert!(a.wire.is_empty());
    a.command(Command::Pause(false));
    let retry = a.next("file.offer");
    assert_eq!(retry["cont"], m["batch"]);
    a.deliver(json!({"t":"file.accept","id":retry["id"]}));
    assert_eq!(a.next("file.chunk")["data"], "YWJj");
    a.next("file.end");
    a.stop();

    let a = Worker::start(root.path(), &store, "B");
    let probe = a.next("file.offer");
    a.deliver(json!({"t":"file.accept","id":probe["id"]}));
    assert_eq!(a.next("file.cancel")["id"], probe["id"]);
    a.stop();
}

#[test]
fn cancelling_paused_retry_also_releases_peers_parked_file() {
    let root = tempdir().unwrap();
    let src = root.path().join("item");
    fs::write(&src, b"abc").unwrap();
    let dst = root.path().join("dst");
    let (outbox, inbox) = (ResumeStore::default(), ResumeStore::default());
    let a = Worker::start(root.path(), &outbox, "B");
    let b = Worker::start(&dst, &inbox, "A");
    a.command(Command::Send(vec![src]));
    let offer = a.next("file.offer");
    b.deliver(offer.clone());
    a.command(Command::Pause(true));
    a.deliver(b.next("file.accept"));
    a.next("file.hold");
    // Model data already in transit when the sender paused.
    b.deliver(json!({"t":"file.chunk","id":offer["id"],"seq":0,"data":"YWJj"}));
    b.wait_for(|e| matches!(e, Event::Progress { bytes: 3, .. }));
    a.stop();
    b.stop();
    let a = Worker::start(root.path(), &outbox, "B");
    let b = Worker::start(&dst, &inbox, "A");
    a.command(Command::Cancel);
    b.deliver(a.next("file.cancel"));
    b.deliver(json!({"t":"file.offer","id":"probe","name":"probe","size":0}));
    b.next("file.accept");
    a.stop();
    b.stop();
    assert!(inbox.take("A").2.is_none());
    assert!(outbox.take("B").1.is_none());
}

fn grant(b: &Worker, id: &str, folder: &Path) {
    b.deliver(
        json!({"t":"fclip.offer","id":id,"list":[{"rel":"item","size":3}],"files":1,"bytes":3}),
    );
    let Event::Paste(Some((token, _))) = b.wait_for(|e| matches!(e, Event::Paste(Some(_)))) else {
        unreachable!()
    };
    b.command(Command::PasteTo(token, folder.to_owned()));
    assert_eq!(b.next("fclip.paste")["id"], id);
}

#[test]
fn android_flat_clipboard_waits_for_user_and_matches_exact_files() {
    let root = tempdir().unwrap();
    let destination = root.path().join("chosen");
    fs::create_dir(&destination).unwrap();
    let worker = Worker::start(
        &root.path().join("default"),
        &ResumeStore::default(),
        "phone",
    );
    let offer = json!({"t":"fclip.offer","id":"phone-batch","items":[
        {"name":"item.txt","dir":false,"size":3},{"name":"item.txt","dir":false,"size":3}
    ],"files":2,"bytes":6});
    worker.deliver(offer);
    let Event::Paste(Some((token, 2))) = worker.wait_for(|e| matches!(e, Event::Paste(Some(_))))
    else {
        unreachable!()
    };
    assert!(worker.wire.is_empty());
    worker.command(Command::PasteTo(token, destination.clone()));
    assert_eq!(worker.next("fclip.paste")["id"], "phone-batch");
    for (index, name) in ["item.txt", "item 2.txt"].iter().enumerate() {
        let id = format!("phone-{index}");
        worker.deliver(json!({"t":"file.offer","id":id,"name":name,"rel":name,
            "size":3,"drop":"paste","batch":"phone-batch","count":2,"index":index,"bytes":6}));
        assert_eq!(worker.next("file.accept")["id"], id);
        worker.deliver(json!({"t":"file.chunk","id":id,"seq":0,"data":"YWJj"}));
        worker.deliver(json!({"t":"file.end","id":id,
            "sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}));
        assert_eq!(worker.next("file.done")["ok"], true);
        assert_eq!(fs::read(destination.join(name)).unwrap(), b"abc");
    }
    assert_eq!(worker.next("files.done")["ok"], true);
    worker.deliver(
        json!({"t":"file.offer","id":"relay","name":"forward","rel":"forward",
        "size":3,"drop":"send","batch":"mesh","count":1,"index":0,"to":"other"}),
    );
    assert_eq!(worker.next("file.refuse")["why"], "not_allowed");
    worker.stop();
    assert!(!root.path().join("default").exists());
}

#[test]
fn out_of_order_grants_cancel_independently() {
    let root = tempdir().unwrap();
    let dst = root.path().join("default");
    let b = Worker::start(&dst, &ResumeStore::default(), "A");
    for id in ["first", "second"] {
        let folder = root.path().join(id);
        fs::create_dir(&folder).unwrap();
        grant(&b, id, &folder);
    }
    for id in ["second", "first"] {
        b.deliver(
            json!({"t":"file.offer","id":id,"name":"item","rel":"item","size":3,
            "drop":"paste","batch":id,"count":1,"index":0}),
        );
        assert_eq!(b.next("file.accept")["id"], id);
        b.deliver(json!({"t":"file.chunk","id":id,"seq":0,"data":"YWJj"}));
    }
    b.deliver(json!({"t":"fclip.gone","id":"first"}));
    assert_eq!(b.next("file.cancel")["id"], "first");
    assert_eq!(b.next("files.done")["ok"], false);
    for id in ["first", "second"] {
        b.deliver(json!({"t":"file.end","id":id,
            "sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}));
    }
    assert_eq!(b.next("file.done")["id"], "second");
    b.stop();
    assert_eq!(fs::read_dir(root.path().join("first")).unwrap().count(), 0);
    assert_eq!(fs::read(root.path().join("second/item")).unwrap(), b"abc");
    assert!(!dst.exists());
}

#[cfg(unix)]
#[test]
fn replacing_the_selected_folder_with_a_link_cannot_redirect_the_write() {
    let root = tempdir().unwrap();
    let folder = root.path().join("selected");
    fs::create_dir(&folder).unwrap();
    let b = Worker::start(root.path(), &ResumeStore::default(), "A");
    grant(&b, "clip", &folder);
    b.deliver(
        json!({"t":"file.offer","id":"p","name":"item","rel":"item","size":3,
        "drop":"paste","batch":"clip","count":1,"index":0}),
    );
    b.next("file.accept");
    fs::remove_dir(&folder).unwrap();
    std::os::unix::fs::symlink(root.path(), &folder).unwrap();
    b.deliver(json!({"t":"file.chunk","id":"p","seq":0,"data":"YWJj"}));
    assert_eq!(b.next("file.done")["ok"], false);
    b.stop();
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn app_paste_receipt_requires_every_verified_file_even_without_ui_updates() {
    for corrupt in [false, true] {
        let root = tempdir().unwrap();
        let folder = root.path().canonicalize().unwrap();
        let b = Worker::start(&folder, &ResumeStore::default(), "A");
        b.deliver(json!({"t":"fclip.offer","id":"batch","list":[
            {"rel":"a","size":3},{"rel":"b","size":3}],"files":2,"bytes":6}));
        let Event::Paste(Some((token, 2))) = b.wait_for(|e| matches!(e, Event::Paste(Some(_))))
        else {
            unreachable!()
        };
        let (tx, rx) = flume::bounded(1);
        b.command(Command::PasteIntoApp(token, folder.clone(), tx));
        b.next("fclip.paste");
        for (i, name) in ["a", "b"].iter().enumerate() {
            b.deliver(
                json!({"t":"file.offer","id":name,"name":name,"rel":name,"size":3,
                "drop":"paste","batch":"batch","count":2,"index":i}),
            );
            b.next("file.accept");
            b.deliver(json!({"t":"file.chunk","id":name,"seq":0,
                "data":if corrupt && i == 1 { "ZGVm" } else { "YWJj" }}));
            assert!(matches!(rx.try_recv(), Err(flume::TryRecvError::Empty)));
            b.deliver(json!({"t":"file.end","id":name,
                "sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}));
            b.next("file.done");
        }
        b.next("files.done");
        if corrupt {
            assert!(matches!(
                rx.try_recv(),
                Err(flume::TryRecvError::Disconnected)
            ));
        } else {
            assert_eq!(rx.try_recv().unwrap(), [folder.join("a"), folder.join("b")]);
        }
        b.stop();
    }
}

#[test]
fn paste_to_is_fenced_to_one_manifest_and_never_redirects_concurrent_sends() {
    let root = tempdir().unwrap();
    let dst = root.path().join("default");
    let folder = root.path().join("folder");
    fs::create_dir(&folder).unwrap();
    let b = Worker::start(&dst, &ResumeStore::default(), "A");
    b.deliver(
        json!({"t":"fclip.offer","id":"clip","list":[{"rel":"item","size":3}],"files":1,"bytes":3}),
    );
    let Event::Paste(Some((token, _))) = b.wait_for(|e| matches!(e, Event::Paste(Some(_)))) else {
        unreachable!()
    };
    b.command(Command::PasteTo("wrong".into(), dst.clone()));
    b.command(Command::PasteTo(token.clone(), PathBuf::from("relative")));
    b.command(Command::PasteTo(token, folder.clone()));
    assert_eq!(b.next("fclip.paste")["id"], "clip");
    let offer = json!({"t":"file.offer","id":"p","name":"item","rel":"item","size":3,
        "drop":"paste","batch":"clip","count":1,"index":0});
    b.deliver(offer.clone());
    assert_eq!(b.next("file.accept")["id"], "p");
    assert!(!dst.exists());
    b.deliver(json!({"t":"file.offer","id":"s","name":"item","size":3}));
    assert_eq!(b.next("file.accept")["id"], "s");
    for id in ["s", "p"] {
        b.deliver(json!({"t":"file.chunk","id":id,"seq":0,"data":"YWJj"}));
    }
    for id in ["s", "p"] {
        b.deliver(json!({"t":"file.end","id":id,
            "sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}));
        assert_eq!(b.next("file.done")["ok"], true);
    }
    b.next("files.done");
    b.deliver(offer);
    b.next("file.refuse");
    b.stop();
    for dir in [dst, folder] {
        assert_eq!(fs::read(dir.join("item")).unwrap(), b"abc");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }
}

#[test]
fn system_clipboard_copy_is_auto_received_and_published_to_the_local_clipboard() {
    let root = tempdir().unwrap();
    let src = root.path().join("source.txt");
    fs::write(&src, b"abc").unwrap();
    let dst = root.path().join("incoming");
    let a = Worker::start(root.path(), &ResumeStore::default(), "B");
    let b = Worker::start(&dst, &ResumeStore::default(), "A");

    a.command(Command::AutoCopy(vec![src]));
    let manifest = a.next("fclip.offer");
    assert_eq!(manifest["auto"], true);
    b.command(Command::AutoOffer(manifest.clone(), 42));
    assert_eq!(b.next("fclip.paste")["id"], manifest["id"]);
    a.deliver(json!({"t":"fclip.paste","id":manifest["id"]}));

    let offer = a.next("file.offer");
    assert_eq!(offer["drop"], "paste");
    assert_eq!(offer["batch"], manifest["id"]);
    b.deliver(offer.clone());
    assert_eq!(b.next("file.accept")["id"], offer["id"]);
    a.deliver(json!({"t":"file.accept","id":offer["id"]}));
    b.deliver(a.next("file.chunk"));
    b.deliver(a.next("file.end"));
    let done = b.next("file.done");
    assert_eq!(done["ok"], true);
    a.deliver(done);
    a.deliver(b.next("files.done"));

    let Event::ClipboardFiles(paths, seq, live) =
        b.wait_for(|e| matches!(e, Event::ClipboardFiles(..)))
    else {
        unreachable!()
    };
    assert_eq!(paths.len(), 1);
    assert!(paths[0].starts_with(dst.canonicalize().unwrap()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let stage = paths[0].parent().unwrap().metadata().unwrap();
        assert_eq!(stage.permissions().mode() & 0o077, 0);
    }
    assert_eq!(seq, 42);
    assert!(live.upgrade().is_some());
    assert_eq!(fs::read(&paths[0]).unwrap(), b"abc");
    // A redelivery of the one-shot offer must not clear Finder/Explorer's
    // backing file or ask the sender to grant it a second time.
    b.command(Command::AutoOffer(manifest, 42));
    b.deliver(json!({"t":"file.offer","id":"barrier","name":"barrier","size":0}));
    assert_eq!(b.next("file.accept")["id"], "barrier");
    assert!(live.upgrade().is_some());
    assert_eq!(fs::read(&paths[0]).unwrap(), b"abc");
    let added = paths[0].with_file_name("unrelated");
    fs::write(&added, b"keep").unwrap();
    b.command(Command::ClipboardChanged(Some(43)));
    b.deliver(json!({"t":"file.offer","id":"probe","name":"probe","size":0}));
    b.next("file.accept");
    assert!(live.upgrade().is_none());
    assert!(!paths[0].exists());
    assert!(added.exists());
    a.stop();
    b.stop();
}

#[test]
fn changed_or_missing_staged_file_does_not_publish_a_partial_selection() {
    let root = tempdir().unwrap();
    let settings = Settings {
        send: false,
        receive: true,
        copy: false,
        paste: true,
        auto_copy: false,
        auto_paste: true,
        directory: root.path().into(),
    };
    let offer = json!({"t":"fclip.offer","auto":true,"id":"batch","list":[
        {"rel":"a","size":1},{"rel":"b","size":1}],"files":2,"bytes":2});
    for missing in [false, true] {
        let mut output = Output::new(flume::bounded(4).0);
        let mut clipboard = paste::Clipboard::default();
        let manifest = paste::Manifest::automatic(&offer).unwrap();
        clipboard.auto_offer(manifest, 7, &settings, &mut output);
        let mut grant = clipboard.take_grant("batch").unwrap();
        let stage = grant.directory.clone().unwrap();
        for name in ["a", "b"] {
            let file = stage.join(name);
            fs::write(&file, [0]).unwrap();
            assert!(grant.committed(&file));
        }
        grant.finish();
        let receipt = clipboard.auto_receiver().unwrap().recv();
        if missing {
            fs::remove_file(stage.join("a")).unwrap();
        } else {
            fs::write(stage.join("a"), b"changed").unwrap();
        }
        clipboard.auto_done(receipt, &mut output);
        assert!(output.clipboard.is_none());
        assert!(clipboard.auto_id().is_none());
        assert!(!stage.join("b").exists());
        if !missing {
            assert_eq!(fs::read(stage.join("a")).unwrap(), b"changed");
        }
    }
}

#[test]
fn auto_folder_paste_keeps_top_level_selection_and_revokes_pending_handoff() {
    let root = tempdir().unwrap();
    let (events, receipts) = flume::bounded(4);
    let mut output = Output::new(events);
    let mut clipboard = paste::Clipboard::default();
    let settings = Settings {
        send: false,
        receive: true,
        copy: false,
        paste: true,
        auto_copy: false,
        auto_paste: true,
        directory: root.path().into(),
    };
    let offer = json!({"t":"fclip.offer","auto":true,"id":"batch","list":[
        {"rel":"folder/a","size":1},{"rel":"folder/b","size":1}],"files":2,"bytes":2});
    let manifest = paste::Manifest::automatic(&offer).unwrap();
    clipboard.auto_offer(manifest, 7, &settings, &mut output);
    let mut grant = clipboard.take_grant("batch").unwrap();
    let folder = grant.directory.as_ref().unwrap().join("folder");
    fs::create_dir(&folder).unwrap();
    for name in ["a", "b"] {
        let file = folder.join(name);
        fs::write(&file, [0]).unwrap();
        assert!(grant.committed(&file));
    }
    grant.finish();
    let paths = clipboard.auto_receiver().unwrap().recv();
    clipboard.auto_done(paths, &mut output);
    assert!(
        matches!(output.clipboard, Some(Event::ClipboardFiles(ref items, 7, _)) if items == std::slice::from_ref(&folder))
    );
    // The final sibling may already be gone when the user copies again.
    // Coalescing directory cleanup must still remove the empty stage.
    fs::remove_file(folder.join("b")).unwrap();
    stop_auto(&mut clipboard, &mut receive::Queue::default(), &mut output);
    assert!(output.clipboard.is_none());
    assert!(
        matches!(receipts.try_iter().last(), Some(Event::PasteStatus(s)) if s == "剪贴板文件接收中断，请重新复制")
    );
    assert!(!folder.exists());
}

#[test]
fn queued_clipboard_waits_for_previous_send_and_honors_replacement() {
    let root = tempdir().unwrap();
    let src = root.path().join("a");
    fs::write(&src, b"text").unwrap();
    let a = Worker::start(root.path(), &ResumeStore::default(), "B");
    a.command(Command::Send(vec![src.clone()]));
    let regular = a.next("file.offer");
    a.command(Command::AutoCopy(vec![src.clone()]));
    let first = a.next("fclip.offer");
    a.deliver(json!({"t":"fclip.paste", "id":first["id"]}));
    a.command(Command::ClipboardChanged(Some(7)));
    assert_eq!(a.next("fclip.gone")["id"], first["id"]);
    a.command(Command::AutoCopy(vec![src]));
    let next = a.next("fclip.offer");
    a.deliver(json!({"t":"fclip.paste", "id":next["id"]}));
    a.deliver(json!({"t":"file.accept","id":regular["id"]}));
    a.next("file.chunk");
    a.next("file.end");
    a.deliver(json!({"t":"file.done","id":regular["id"],"ok":true}));
    assert_eq!(a.next("file.offer")["batch"], next["id"]);
    a.stop();
}

#[test]
fn newer_copy_withdraws_only_system_file_offers() {
    let root = tempdir().unwrap();
    let src = root.path().join("a");
    fs::write(&src, b"text").unwrap();
    let a = Worker::start(root.path(), &ResumeStore::default(), "B");
    a.command(Command::AutoCopy(vec![src.clone()]));
    let auto = a.next("fclip.offer");
    a.command(Command::ClipboardChanged(Some(1)));
    assert_eq!(a.next("fclip.gone")["id"], auto["id"]);
    a.command(Command::Copy(vec![src]));
    let manual = a.next("fclip.offer");
    a.command(Command::ClipboardChanged(Some(2)));
    a.deliver(json!({"t":"fclip.paste","id":manual["id"]}));
    assert_eq!(a.next("file.offer")["batch"], manual["id"]);
    a.stop();
}

#[test]
fn priority_paste_preserves_both_streams_and_directory_grants() {
    let root = tempdir().unwrap();
    let dst = root.path().join("dst");
    let pasted = root.path().join("paste");
    fs::create_dir(&pasted).unwrap();
    let src = root.path().join("large");
    let clip = root.path().join("item");
    fs::write(&src, vec![42; 256 * 1024]).unwrap();
    fs::write(&clip, b"abc").unwrap();
    let a = Worker::start(root.path(), &ResumeStore::default(), "B");
    let b = Worker::start(&dst, &ResumeStore::default(), "A");
    a.command(Command::Send(vec![src.clone()]));
    let regular = a.next("file.offer");
    b.deliver(regular.clone());
    let accept = b.next("file.accept");
    a.command(Command::Copy(vec![clip]));
    b.deliver(a.next("fclip.offer"));
    let Event::Paste(Some((token, _))) = b.wait_for(|e| matches!(e, Event::Paste(Some(_)))) else {
        unreachable!()
    };
    b.command(Command::PasteTo(token, pasted.clone()));
    a.deliver(b.next("fclip.paste"));
    a.deliver(accept);
    let hold = a.next("file.hold");
    assert_eq!(hold["id"], regular["id"]);
    assert_eq!(hold["on"], true);
    b.deliver(hold);
    let paste = a.next("file.offer");
    assert_eq!(paste["drop"], "paste");
    b.deliver(paste);
    a.deliver(b.next("file.accept"));
    b.deliver(a.next("file.chunk"));
    b.deliver(a.next("file.end"));
    a.deliver(b.next("file.done"));
    a.deliver(b.next("files.done"));
    assert_eq!(fs::read(pasted.join("item")).unwrap(), b"abc");
    let resume = a.next("file.hold");
    assert_eq!(resume["id"], regular["id"]);
    assert_eq!(resume["on"], false);
    b.deliver(resume);
    for seq in 0..4 {
        let frame = a.next("file.chunk");
        assert_eq!(frame["id"], regular["id"]);
        assert_eq!(frame["seq"], seq);
        b.deliver(frame);
    }
    b.deliver(a.next("file.end"));
    a.deliver(b.next("file.done"));
    a.deliver(b.next("files.done"));
    assert_eq!(fs::read(dst.join("large")).unwrap(), fs::read(src).unwrap());
    assert!(!dst.join("item").exists());
    a.stop();
    b.stop();
}

#[test]
fn withdrawn_auto_paste_cancels_the_waiting_grant_before_offer() {
    let root = tempdir().unwrap();
    let path = root.path().join("sample");
    fs::write(&path, b"abc").unwrap();
    let a = Worker::start(root.path(), &ResumeStore::default(), "B");
    let b = Worker::start(&root.path().join("dst"), &ResumeStore::default(), "A");
    a.command(Command::Send(vec![path.clone()]));
    let regular = a.next("file.offer");
    a.command(Command::AutoCopy(vec![path]));
    let manifest = a.next("fclip.offer");
    b.command(Command::AutoOffer(manifest.clone(), 1));
    a.deliver(b.next("fclip.paste"));
    b.command(Command::ClipboardChanged(Some(2)));
    // The ordinary offer acts as a barrier. If the old request survives,
    // the regular file is gratuitously held after its acceptance.
    b.deliver(regular.clone());
    let stop = b.next("files.done");
    assert_eq!(
        stop,
        json!({"t":"files.done","batch":manifest["id"],"ok":false,"files":0})
    );
    a.deliver(stop);
    a.deliver(b.next("file.accept"));
    let data = a.next("file.chunk");
    assert_eq!(data["id"], regular["id"]);
    b.deliver(data);
    b.deliver(a.next("file.end"));
    a.deliver(b.next("file.done"));
    a.deliver(b.next("files.done"));

    // If the source already withdrew another waiting grant there is no
    // request to cancel. Do not echo a negative acknowledgement back.
    let mut newer = manifest;
    newer["id"] = "withdrawn".into();
    b.command(Command::AutoOffer(newer, 3));
    assert_eq!(b.next("fclip.paste")["id"], "withdrawn");
    b.deliver(json!({"t":"fclip.gone","id":"withdrawn"}));
    b.deliver(json!({"t":"file.offer","id":"probe","name":"probe","size":0}));
    assert_eq!(b.next("file.accept")["id"], "probe");
    a.stop();
    b.stop();
}

#[test]
fn late_auto_manifest_cannot_replace_a_newer_copy() {
    let root = tempdir().unwrap();
    let b = Worker::start(root.path(), &ResumeStore::default(), "A");
    let offer = |id| {
        json!({"t":"fclip.offer","auto":true,"id":id,
        "list":[{"rel":"item","size":3}],"files":1,"bytes":3})
    };
    b.command(Command::AutoOffer(offer("old"), 1));
    assert_eq!(b.next("fclip.paste")["id"], "old");
    b.command(Command::AutoOffer(offer("new"), 2));
    assert_eq!(b.next("files.done")["batch"], "old");
    assert_eq!(b.next("fclip.paste")["id"], "new");
    b.command(Command::AutoOffer(offer("old"), 2));
    b.deliver(
        json!({"t":"file.offer","id":"item","name":"item","rel":"item",
        "size":3,"drop":"paste","batch":"new","count":1,"index":0}),
    );
    assert_eq!(b.next("file.accept")["id"], "item");
    b.command(Command::ClipboardChanged(Some(3)));
    assert_eq!(b.next("file.cancel")["id"], "item");
    assert_eq!(b.next("files.done")["batch"], "new");
    b.command(Command::AutoOffer(offer("new"), 3));
    b.deliver(json!({"t":"file.offer","id":"probe","name":"probe","size":0}));
    assert_eq!(b.next("file.accept")["id"], "probe");
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    b.stop();
}

#[test]
fn late_offer_cannot_reopen_a_completed_batch() {
    let root = tempdir().unwrap();
    let b = Worker::start(root.path(), &ResumeStore::default(), "A");
    let offer = |i, name| {
        json!({"t":"file.offer","id":name,"name":name,
        "rel":name,"size":0,"drop":"send","batch":"finished","count":2,"index":i})
    };
    for (i, name) in ["a", "b"].into_iter().enumerate() {
        b.deliver(offer(i, name));
        b.next("file.accept");
        b.deliver(json!({"t":"file.end","id":name,
            "sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"}));
        assert_eq!(b.next("file.done")["ok"], true);
    }
    assert_eq!(b.next("files.done")["ok"], true);
    b.deliver(offer(1, "b"));
    assert_eq!(b.next("file.refuse")["id"], "b");
    let mut fresh = offer(0, "a");
    fresh["batch"] = "another".into();
    b.deliver(fresh);
    assert_eq!(b.next("file.accept")["id"], "a");
    b.stop();
}

#[test]
fn failed_paste_revokes_remaining_offers_without_a_round_trip() {
    let root = tempdir().unwrap();
    let b = Worker::start(root.path(), &ResumeStore::default(), "A");
    let manifest = json!({"t":"fclip.offer","id":"batch","auto":true,
        "list":[{"rel":"a","size":3},{"rel":"b","size":3},{"rel":"c","size":3}],
        "files":3,"bytes":9});
    b.command(Command::AutoOffer(manifest, 2));
    b.next("fclip.paste");
    let offer = |i, name| {
        json!({"t":"file.offer","id":name,"name":name,
        "rel":name,"size":3,"drop":"paste","batch":"batch","count":3,"index":i})
    };
    for (i, name) in ["a", "b"].into_iter().enumerate() {
        b.deliver(offer(i, name));
        b.next("file.accept");
        b.deliver(
            json!({"t":"file.chunk","id":name,"seq":0,"data":if i==0 {"YWJj"} else {"ZGVm"}}),
        );
        b.deliver(json!({"t":"file.end","id":name,
            "sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}));
        assert_eq!(b.next("file.done")["ok"], i == 0);
    }
    // No file.cancel from the peer. A failed middle file must immediately
    // release the receipt, retire the grant and clean the earlier stage.
    b.deliver(offer(2, "c"));
    let summary = b.next("files.done");
    assert_eq!(summary["ok"], false);
    assert_eq!(summary["files"], 1);
    assert_eq!(b.next("file.refuse")["id"], "c");
    b.wait_for(|e| matches!(e, Event::PasteStatus(s) if s.contains("中断")));
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    b.stop();
}

#[test]
fn forwarding_is_bound_to_one_verified_file_and_rejects_replacement() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("item.txt");
    fs::write(&path, b"abc").unwrap();
    let file = fs::File::open(&path).unwrap();
    let receipt = SavedFile::capture(&path, &file).unwrap();
    assert!(receipt.unchanged());
    assert!(!receipt.same(&SavedFile::capture(&path, &file).unwrap()));
    let a = Worker::start(&root, &ResumeStore::default(), "receiver");
    a.command(Command::Forward(receipt.clone()));
    let offer = a.next("file.offer");
    assert_eq!(offer["count"], 1);
    assert_eq!(offer["name"], "item.txt");
    fs::rename(&path, root.join("kept")).unwrap();
    fs::write(&path, b"xyz").unwrap();
    assert!(!receipt.unchanged());
    a.deliver(json!({"t":"file.accept","id":offer["id"]}));
    a.next("file.cancel");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(!receipt.unchanged());
    a.stop();
}
