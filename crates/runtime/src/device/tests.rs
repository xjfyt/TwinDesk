use super::*;

fn pair(settings: Settings) -> (Session, Receiver<Value>) {
    let (tx, rx) = flume::bounded(16);
    let mut session = Session::new(settings, tx);
    session.view.ready = true;
    (session, rx)
}

#[test]
fn busy_queue_reserves_control_replies_and_refreshes_only_current_status() {
    let (tx, rx) = flume::bounded(8);
    let mut s = Session::new(Settings::default(), tx);
    s.view.ready = true;
    s.view.local.volume = Some(72);
    for _ in 0..6 {
        s.wire.try_send(Value::Null).unwrap();
    }
    s.publish().unwrap();
    assert!(s.state_pending);
    // A slow local banner finished while settings and free space arrived.
    // Neither an overdue poll nor an early retry can bypass the inbox.
    let queued: Vec<_> = rx.drain().collect();
    s.tick(false).unwrap();
    assert!(s.state_pending && rx.is_empty());
    for message in queued {
        s.wire.try_send(message).unwrap();
    }
    // Revoke sharing before the queued traffic drains. This also makes
    // subsequent ticks independent of any real helper or system probe.
    s.configure(Settings {
        share_status: false,
        ..Default::default()
    })
    .unwrap();
    s.wire(json!({"t":"device.act","id":1,"action":"lock"}))
        .unwrap();
    s.tick(true).unwrap();
    let queued: Vec<_> = rx.drain().collect();
    assert_eq!(queued.len(), 8);
    assert_eq!(queued[6]["t"], "notify.policy");
    assert_eq!(queued[7], json!({"t":"device.result","id":1,"ok":false}));
    s.tick(true).unwrap();
    s.tick(true).unwrap();
    let latest = rx.try_recv().unwrap();
    assert_eq!(latest["t"], "device.state");
    assert_eq!(latest.get("status"), Some(&Value::Null));
    assert!(!s.state_pending && rx.is_empty());
}

#[test]
fn congested_notifications_are_neither_counted_nor_replayed() {
    let app = "chat".to_owned();
    let (tx, rx) = flume::bounded(1);
    let mut s = Session::new(
        Settings {
            send_notifications: true,
            send_preview: true,
            send_apps: Apps::from([app.clone()]),
            ..Default::default()
        },
        tx,
    );
    s.view.ready = true;
    s.view.peer_receives = true;
    s.view.peer_preview = true;
    s.view.readable = Some(true);
    s.view.allowed.insert(app.clone());
    let event = |body: &str| native::Event::Notification(app.clone(), body.into());
    s.wire.try_send(Value::Null).unwrap();
    s.local(event("old")).unwrap();
    assert_eq!(s.view.notice, NOTICES_SKIPPED);
    assert_eq!(s.view.sent, 0);
    assert_eq!(rx.try_recv().unwrap(), Value::Null);
    s.local(event("new")).unwrap();
    assert_eq!(
        rx.try_recv().unwrap(),
        json!({"t":"notify.item","app":"chat","seq":1,"preview":"new"})
    );
    assert_eq!(s.view.sent, 1);
    drop(rx);
    assert!(s.local(event("closed")).is_err());
}

#[test]
fn login_node_never_completes_desktop_handshake() {
    let (outgoing, wire) = flume::bounded(8);
    let p = Settings {
        share_status: true,
        share_wake: true,
        allow_power: true,
        ..Default::default()
    };
    let mut s = Session::new(p, outgoing);
    s.wire(json!({"t":"device.hello","desktop":false})).unwrap();
    s.wire(json!({"t":"notify.policy","receive":true,"offer":[],"accept":[]}))
        .unwrap();
    s.wire(json!({"t":"device.act","id":1,"action":"lock"}))
        .unwrap();
    s.wire(json!({"t":"device.state","power":true,"audio":true}))
        .unwrap();
    s.act(Action::Lock).unwrap();
    assert!(wire.is_empty() && !s.view.ready && s.helper.is_none());
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn session_requires_local_action_and_matching_reply() {
    let (tx, rx) = flume::bounded(8);
    let (events, views) = flume::bounded(8);
    let (outgoing, wire) = flume::bounded(8);
    let worker = thread::spawn(move || {
        let settings = Settings {
            share_status: false,
            ..Default::default()
        };
        run(settings, "paired".into(), rx, events, outgoing)
    });
    let next = || wire.recv_timeout(Duration::from_secs(2)).unwrap();
    let hello = next();
    assert_eq!(hello, json!({"t":"device.hello","desktop":1,"tdChat":1}));
    tx.send(Command::Wire(hello)).unwrap();
    assert_eq!(next()["t"], "notify.policy");
    assert_eq!(next()["status"], Value::Null);
    tx.send(Command::Wire(json!({"t":"device.state","power":true})))
        .unwrap();
    tx.send(Command::Act(Action::Lock)).unwrap();
    assert_eq!(next(), json!({"t":"device.act","id":1,"action":"lock"}));
    for id in [2, 1] {
        tx.send(Command::Wire(
            json!({"t":"device.result","id":id,"ok":id == 1}),
        ))
        .unwrap();
    }
    let mut pending = false;
    loop {
        let view = views.recv_timeout(Duration::from_secs(2)).unwrap();
        pending |= view.pending;
        if pending && !view.pending {
            assert_eq!(view.result, "对方系统助手已提交操作");
            break;
        }
    }
    drop(tx);
    worker.join().unwrap().unwrap();
    assert!(wire.is_disconnected());
}

#[test]
fn explicit_opt_out_denies_actions_and_discloses_no_status() {
    let (mut s, wire) = pair(Settings {
        share_status: false,
        ..Default::default()
    });
    s.view.helper = true;
    s.view.local.volume = Some(50);
    s.publish().unwrap();
    assert_eq!(
        wire.recv().unwrap(),
        json!({"t":"device.state","status":null,"audio":false,"power":false,"macs":[]})
    );
    s.wire(json!({"t":"device.act","id":1,"action":"deckAppOpen","cmd":"deckSys"}))
        .unwrap();
    assert!(wire.is_empty());
    let msg = json!({"t":"device.act","id":1,"action":"sleep"});
    s.wire(msg.clone()).unwrap();
    assert_eq!(
        wire.recv().unwrap(),
        json!({"t":"device.result","id":1,"ok":false})
    );
    s.wire(msg).unwrap();
    assert!(wire.is_empty());
}

#[test]
fn handshake_is_distinct_from_a_peer_declining_status() {
    let (mut s, _) = pair(Settings::default());
    assert!(s.view.ready && !s.view.status_received);
    s.wire(json!({"t":"device.state", "status":null})).unwrap();
    assert!(s.view.status_received && s.view.status_disabled && s.view.remote.is_none());
    s.wire(json!({"t":"device.state","audio":false})).unwrap();
    assert!(s.view.status_received && !s.view.status_disabled && s.view.remote.is_none());
    s.wire(json!({"t":"device.state", "status":{"windows":true,"battery":41}}))
        .unwrap();
    assert_eq!(s.view.remote.unwrap().battery, Some(41));
    assert!(!s.view.status_disabled);
    s.wire(json!({"t":"device.state","status":{"windows":true,"volume":110}}))
        .unwrap();
    assert!(s.view.remote.is_none() && !s.view.status_disabled);
}

#[test]
fn default_shares_read_only_status_without_granting_controls() {
    let defaults = Settings::default();
    assert!(defaults.share_status);
    assert!(!defaults.allow_audio && !defaults.allow_power && !defaults.share_wake);
    assert!(!defaults.send_notifications && !defaults.receive_notifications);
    assert!(defaults.wake_addresses.is_empty() && defaults.send_apps.is_empty());

    let (mut s, wire) = pair(defaults);
    s.view.helper = true;
    s.view.local = Status {
        windows: true,
        battery: Some(75),
        plugged: Some(true),
        charging: Some(true),
        volume: Some(40),
        muted: Some(false),
    };
    s.publish().unwrap();
    assert_eq!(
        wire.recv().unwrap(),
        json!({
            "t": "device.state",
            "status": {
                "windows": true,
                "battery": 75,
                "plugged": true,
                "charging": true,
                "volume": 40,
                "muted": false
            },
            "audio": false,
            "power": false,
            "macs": []
        })
    );

    // Viewing status never grants remote control, even with a live helper.
    for (id, action) in [(1, "lock"), (2, "mute"), (3, "sleep")] {
        s.wire(json!({"t":"device.act","id":id,"action":action}))
            .unwrap();
        assert_eq!(
            wire.recv().unwrap(),
            json!({"t":"device.result","id":id,"ok":false})
        );
    }
}

#[test]
fn both_directions_require_the_same_app_and_revocation_stops_delivery() {
    let app = "com.example.chat".to_owned();
    let sender = Settings {
        send_notifications: true,
        send_apps: Apps::from([app.clone()]),
        ..Default::default()
    };
    let receiver = Settings {
        receive_notifications: true,
        ..Default::default()
    };
    let (mut a, ab) = pair(sender);
    let (mut b, ba) = pair(receiver.clone());
    a.view.readable = Some(true);
    a.policy().unwrap();
    assert_eq!(ab.recv().unwrap()["offer"], json!([]));
    b.policy().unwrap();
    a.wire(ba.recv().unwrap()).unwrap();
    b.wire(ab.recv().unwrap()).unwrap();
    assert!(b.view.offered.contains(&app));
    a.wire(ba.recv().unwrap()).unwrap();
    a.local(native::Event::Notification(app.clone(), String::new()))
        .unwrap();
    assert!(ab.is_empty());
    b.settings.receive_apps.insert(app.clone());
    b.policy().unwrap();
    a.wire(ba.recv().unwrap()).unwrap();
    a.local(native::Event::Notification("other".into(), String::new()))
        .unwrap();
    assert!(ab.is_empty());
    a.local(native::Event::Notification(app.clone(), String::new()))
        .unwrap();
    let item = ab.recv().unwrap();
    assert_eq!(item, json!({"t":"notify.item","app":app,"seq":1}));
    // Suppress real system pop-ups in this protocol test.
    b.popup_at = Some(Instant::now());
    b.wire(item.clone()).unwrap();
    b.wire(item).unwrap();
    assert_eq!(b.view.received, 1);
    b.configure(receiver).unwrap();
    b.wire(json!({"t":"notify.item","app":app,"seq":2}))
        .unwrap();
    assert_eq!(b.view.received, 1);
    assert!(b.view.recent.is_empty());
    for m in ba.try_iter() {
        a.wire(m).unwrap();
    }
    a.local(native::Event::Notification(app, String::new()))
        .unwrap();
    assert!(ab.is_empty());
}

#[test]
fn links_and_notification_previews_require_local_opt_in() {
    for invalid in [
        "file:///path",
        "javascript:void(0)",
        "https://me:secret@example.org",
        "https://a/\nx",
    ] {
        assert!(web_link(invalid).is_none());
    }
    let (mut b, _) = pair(Settings::default());
    let message = json!({"t":"device.handoff","url":"https://example.org/v#t=62"});
    b.wire(message.clone()).unwrap();
    assert!(b.view.links.is_empty());
    b.settings.receive_links = true;
    b.wire(message).unwrap();
    assert_eq!(b.view.links[0].url, "https://example.org/v#t=62");
    let app = "com.example.chat".to_string();
    b.settings.receive_notifications = true;
    b.settings.quiet = true;
    b.settings.receive_apps.insert(app.clone());
    b.view.offered.insert(app.clone());
    let item = |seq| json!({"t":"notify.item","app":app,"seq":seq,"preview":"hello\nworld"});
    b.wire(item(1)).unwrap();
    assert_eq!(b.view.recent[0].body, "");
    b.settings.receive_preview = true;
    b.wire(item(2)).unwrap();
    assert_eq!(b.view.recent[0].body, "helloworld");
    assert!(b.popup_at.is_none());
    b.settings.priority_only = true;
    b.wire(item(3)).unwrap();
    assert_eq!(b.view.received, 2);
    b.settings.priority_apps.insert(app.clone());
    b.wire(item(4)).unwrap();
    assert_eq!(b.view.received, 3);
}

#[test]
fn malicious_policy_and_unavailable_audio_are_not_rendered_as_valid() {
    assert!(apps(&json!(vec!["test"; MAX_APPS + 1])).is_none());
    assert!(apps(&json!(["ok", "/Users/name/private"])).is_none());
    let (mut s, _) = pair(Settings::default());
    s.wire(json!({"t":"device.state","status":{"windows":false,"volume":101}}))
        .unwrap();
    assert!(s.view.remote.is_none());
}

#[test]
fn rezume_web_is_independent_of_desktop_and_never_pushes() {
    let (tx, rx) = flume::bounded(8);
    let mut s = Session::new(Settings::default(), tx);
    let offer = json!({"t":"rz.offer","kind":"web","id":"1234","url":"https://example.org/a#t=10","push":true});
    s.wire(offer.clone()).unwrap();
    s.wire(json!({"t":"rz.policy","on":true,"web":true}))
        .unwrap();
    let denied = rx.try_recv().unwrap();
    assert_eq!(denied["t"], "rz.policy");
    assert_eq!(denied["on"], false);
    s.wire(offer.clone()).unwrap();
    assert!(s.view.rezume && s.view.peer_links && !s.view.ready && s.view.links.is_empty());
    let settings = Settings {
        receive_links: true,
        ..Default::default()
    };
    s.configure(settings).unwrap();
    let allowed = rx.try_recv().unwrap();
    assert_eq!(allowed["on"], true);
    assert_eq!(allowed["web"], true);
    for capability in ["docs", "push", "apps", "windows", "live"] {
        assert_eq!(allowed[capability], false);
    }
    s.wire(json!({"t":"rz.offer","kind":"doc","id":"1234","url":"https://example.org/a"}))
        .unwrap();
    s.wire(json!({"t":"device.act","id":1,"action":"sleep"}))
        .unwrap();
    s.wire(json!({"t":"rz.policy","on":true,"web":true}))
        .unwrap();
    assert!(s.view.links.is_empty() && rx.is_empty());
    s.wire(offer.clone()).unwrap();
    assert_eq!(s.view.links[0].url, "https://example.org/a#t=10");
    s.wire(json!({"t":"rz.clear","id":"other"})).unwrap();
    assert_eq!(s.view.links.len(), 1);
    s.wire(json!({"t":"rz.clear","id":"1234"})).unwrap();
    assert!(s.view.links.is_empty());
    s.handoff(Handoff::Send("https://example.org/path?a=b".into()))
        .unwrap();
    let sent = rx.try_recv().unwrap();
    assert_eq!(sent["t"], "rz.offer");
    assert_eq!(sent["kind"], "web");
    assert_eq!(sent["url"], "https://example.org/path?a=b");
    assert!(sent.get("push").is_none());
    s.wire(json!({"t":"rz.policy","on":true,"web":false}))
        .unwrap();
    s.handoff(Handoff::Send("https://example.org".into()))
        .unwrap();
    assert!(rx.is_empty());
    s.wire(offer).unwrap();
    s.configure(Settings::default()).unwrap();
    assert!(s.view.links.is_empty());
    assert_eq!(rx.try_recv().unwrap()["on"], false);
}

#[test]
fn desktop_links_are_bounded_and_dismissal_cannot_remove_new_arrivals() {
    for text in [
        "https:///a",
        "https:a",
        "https://example.org/ private text",
        "http://a/\u{0007}b",
    ] {
        assert!(web_link(text).is_none());
    }
    let (mut s, _) = pair(Settings {
        receive_links: true,
        ..Default::default()
    });
    let msg = |i| json!({"t":"device.handoff","url":format!("https://example.org/{i}")});
    for i in 0..10 {
        s.wire(msg(i)).unwrap();
    }
    assert_eq!(s.view.links.len(), 8);
    let latest = s.view.links[0].id;
    s.wire(msg(9)).unwrap();
    s.handoff(Handoff::Dismiss(latest)).unwrap();
    assert_eq!(s.view.links.len(), 8);
    s.handoff(Handoff::ClearThrough(latest)).unwrap();
    assert_eq!(s.view.links.len(), 1);
    assert_eq!(s.view.links[0].url, "https://example.org/9");
}

#[test]
fn original_notifications_require_separate_consent_and_honor_removal() {
    let app = "org.example.reader";
    let (tx, rx) = flume::bounded(16);
    let mut prefs = Settings {
        receive_notifications: true,
        receive_preview: true,
        receive_apps: Apps::from([app.to_owned()]),
        ..Default::default()
    };
    let mut s = Session::new(prefs.clone(), tx);
    let notification = |time| json!({"t":"notif","app":app,"id":"0|org.example.reader|42","at":time,"title":"hello\n","body":"\u{202e}world","reply":true,"actions":["open"]});
    s.wire(json!({"t":"notif.policy","accept":true})).unwrap();
    assert_eq!(
        rx.try_recv().unwrap(),
        json!({"t":"notif.policy","accept":false,"rich":false})
    );
    s.wire(notification(1)).unwrap();
    assert!(s.view.offered.is_empty() && !s.view.ready && !s.view.can_send_notifications());
    s.wire(json!({"t":"device.hello","desktop":1})).unwrap();
    s.wire(json!({"t":"device.act","id":1,"action":"sleep"}))
        .unwrap();
    assert!(!s.view.ready && rx.is_empty());

    prefs.receive_original_notifications = true;
    s.configure(prefs.clone()).unwrap();
    assert_eq!(
        rx.try_recv().unwrap(),
        json!({"t":"notif.policy","accept":true,"rich":false})
    );
    s.wire(notification(2)).unwrap();
    assert!(s.view.offered.contains(app) && s.view.recent.is_empty());
    prefs.original_apps.insert(app.into());
    s.configure(prefs.clone()).unwrap();
    s.wire(notification(3)).unwrap();
    assert_eq!(s.view.recent[0].body, "");
    prefs.receive_original_preview = true;
    prefs.priority_only = true;
    s.configure(prefs.clone()).unwrap();
    s.wire(notification(4)).unwrap();
    assert!(s.view.recent.is_empty());
    prefs.priority_apps.insert(app.into());
    s.configure(prefs.clone()).unwrap();
    s.wire(notification(5)).unwrap();
    s.wire(notification(5)).unwrap();
    assert_eq!(s.view.received, 2);
    assert_eq!(s.view.recent[0].body, "hello · world");
    assert!(rx.is_empty() && s.popup_at.is_none());
    s.wire(json!({"t":"notif.gone","id":"0|org.example.reader|42"}))
        .unwrap();
    assert!(s.view.recent.is_empty());
    s.wire(notification(6)).unwrap();
    prefs.receive_original_preview = false;
    s.configure(prefs.clone()).unwrap();
    assert_eq!(s.view.recent[0].body, "");
    prefs.receive_original_notifications = false;
    s.configure(prefs).unwrap();
    assert!(s.view.recent.is_empty() && s.view.offered.is_empty());
    assert_eq!(rx.try_recv().unwrap()["accept"], false);
}

#[test]
fn notification_channel_only_negotiates_app_policy() {
    let (tx, rx) = flume::bounded(16);
    let prefs = Settings {
        receive_links: true,
        share_wake: true,
        allow_power: true,
        send_notifications: true,
        receive_notifications: true,
        send_apps: Apps::from(["Reader".to_owned()]),
        receive_apps: Apps::from(["Reader".to_owned()]),
        ..Default::default()
    };
    let mut s = Session::new(prefs, tx);
    s.wire(json!({"t":"notify.hello","version":1,"sender":SUPPORTED}))
        .unwrap();
    assert!(!s.view.notification_ready() && rx.is_empty());
    s.wire(json!({"t":"notify.hello","version":1,"sender":!SUPPORTED}))
        .unwrap();
    if SUPPORTED {
        assert_eq!(rx.try_recv().unwrap()["t"], "notify.hello");
    }
    let policy = rx.try_recv().unwrap();
    assert_eq!(policy["links"], false);
    assert_eq!(policy["receive"], !SUPPORTED);
    s.wire(json!({"t":"notify.policy","offer":["Reader"],"receive":true,"accept":[],"links":true}))
        .unwrap();
    let agreed = rx.try_recv().unwrap();
    assert_eq!(agreed["t"], "notify.policy");
    assert_eq!(
        agreed["offer"],
        if SUPPORTED {
            json!(["Reader"])
        } else {
            json!([])
        }
    );
    assert_eq!(
        agreed["accept"],
        if SUPPORTED {
            json!([])
        } else {
            json!(["Reader"])
        }
    );
    s.wire(json!({"t":"device.hello","desktop":1})).unwrap();
    s.wire(json!({"t":"device.act","id":1,"action":"sleep"}))
        .unwrap();
    s.wire(json!({"t":"notify.item","app":"Reader","seq":1}))
        .unwrap();
    assert_eq!(s.view.received, u32::from(!SUPPORTED));
    assert!(!s.view.ready && !s.view.peer_links && rx.is_empty());
    s.publish().unwrap();
    assert!(rx.is_empty());
}
