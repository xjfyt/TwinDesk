use super::*;

fn pair(settings: Settings) -> (Session, Receiver<Value>) {
    let (tx, rx) = flume::bounded(16);
    let mut session = Session::new(settings, tx);
    session.view.ready = true;
    (session, rx)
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
    assert_eq!(hello, json!({"t":"device.hello","desktop":1}));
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
    assert!(b.view.link.is_none());
    b.settings.receive_links = true;
    b.wire(message).unwrap();
    assert_eq!(b.view.link.as_deref(), Some("https://example.org/v#t=62"));
    let app = "com.example.chat".to_string();
    b.settings.receive_notifications = true;
    b.settings.quiet = true;
    b.settings.receive_apps.insert(app.clone());
    b.view.offered.insert(app.clone());
    let item = |seq| json!({"t":"notify.item","app":app,"seq":seq,"preview":"hello\nworld"});
    b.wire(item(1)).unwrap();
    assert_eq!(b.view.recent[0].1, "");
    b.settings.receive_preview = true;
    b.wire(item(2)).unwrap();
    assert_eq!(b.view.recent[0].1, "helloworld");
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
