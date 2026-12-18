//! Exercise the real route engine with a pair of bounded helper/wire queues.
use super::*;
use crate::{Event, Settings, Side, Worker};

struct Desktop {
    worker: Worker,
    native: Receiver<Value>,
    wire: Receiver<Value>,
    events: Receiver<Event>,
}

fn desktop(mouse: bool) -> Desktop {
    let settings = Settings {
        enabled: mouse,
        keyboard: true,
        gestures: true,
        input_source: true,
        drive: true,
        driven: true,
        side: Side::Left,
        along: 0,
        resistance_px: 100,
        hotkey: "AltRight",
        speed: 100,
        scroll_speed: 150,
        reverse_scroll: false,
        swap_ctrl_cmd: false,
        take_back: true,
        stay_fullscreen: true,
        stay_apps: Vec::new(),
        corner_percent: 5,
        crossing_modifier: "Shift",
        dwell_ms: 300,
        cooldown_ms: 500,
        shake_home: false,
        shake_level: "normal",
        reverse_horizontal: true,
        hotkey_switch: if mouse { 1 } else { 2 },
        emergency_keys: "Alt+Shift+X".into(),
        modifier_map: [0; 8],
    };
    let (tx, native) = flume::bounded(64);
    let (events, received) = flume::bounded(64);
    let (outgoing, wire) = flume::bounded(64);
    let mut worker = Worker::new(
        None,
        #[cfg(windows)]
        false,
        settings,
        events,
        outgoing,
    );
    worker.helper = Some(Helper {
        child: None,
        tx: Some(tx),
        messages: flume::bounded(1).1,
        ready: true,
        configuring: None,
        config_id: FIRST_CONFIG,
        ping: None,
        #[cfg(windows)]
        via_service: false,
    });
    Desktop {
        worker,
        native,
        wire,
        events: received,
    }
}

fn statuses(desktop: &Desktop) -> Vec<String> {
    desktop
        .events
        .try_iter()
        .filter_map(|e| match e {
            Event::Status(text) => Some(text),
            _ => None,
        })
        .collect()
}

fn driving_pair() -> (Desktop, Desktop) {
    let mut driver = desktop(true);
    let mut peer = desktop(true);
    driver.worker.helper_event("hotkey", &Value::Null).unwrap();
    let take = driver.wire.try_recv().unwrap();
    peer.worker.wire(take).unwrap();
    let accept = peer.wire.try_recv().unwrap();
    driver.worker.wire(accept).unwrap();
    assert_eq!(
        driver.worker.route.as_ref().map(|r| r.mode),
        Some(crate::Mode::Driving)
    );
    assert_eq!(
        peer.worker.route.as_ref().map(|r| r.mode),
        Some(crate::Mode::Driven)
    );
    driver.native.drain().for_each(drop);
    driver.wire.drain().for_each(drop);
    peer.native.drain().for_each(drop);
    peer.wire.drain().for_each(drop);
    driver.events.drain().for_each(drop);
    peer.events.drain().for_each(drop);
    (driver, peer)
}

#[test]
fn keyboard_only_roundtrip_never_moves_the_pointer_or_restarts_on_a_late_return() {
    let mut driver = desktop(false);
    let mut peer = desktop(false);
    driver.worker.configure().unwrap();
    let config = driver.native.try_recv().unwrap();
    assert_eq!(config["driveOther"], false);
    assert_eq!(config["emergencyKeys"], "Alt+Shift+X");
    driver
        .worker
        .native_message(json!({"id":config["id"], "ok":true}))
        .unwrap();
    driver.worker.helper_event("hotkey", &Value::Null).unwrap();
    assert_eq!(
        driver.native.try_recv().unwrap(),
        json!({"cmd":"capture","mouse":false,"keyboard":true,"on":true})
    );
    let take = driver.wire.try_recv().unwrap();
    assert_eq!(take["mouse"], false);
    assert!(take.get("side").is_none());
    peer.worker.wire(take).unwrap();
    driver.worker.wire(peer.wire.try_recv().unwrap()).unwrap();
    peer.worker
        .wire(json!({"t":"k.md","route":1,"b":0}))
        .unwrap();
    driver
        .worker
        .helper_event("ev", &json!({"ev":{"t":"k.kd","code":"KeyA"}}))
        .unwrap();
    peer.worker.wire(driver.wire.try_recv().unwrap()).unwrap();
    let cmds = peer.native.drain().collect::<Vec<_>>();
    assert!(
        !cmds
            .iter()
            .any(|v| v["cmd"] == "place" || v["cmd"] == "armReturn" || v["ev"]["t"] == "k.md")
    );
    assert!(cmds.iter().any(|v| v["ev"]["code"] == "KeyA"));
    peer.worker.helper_event("hotkey", &Value::Null).unwrap();
    driver.worker.wire(peer.wire.try_recv().unwrap()).unwrap();
    assert!(driver.worker.route.is_none());
    for late in [json!({"local":true}), json!({"wasCapturing":true})] {
        driver.worker.helper_event("hotkey", &late).unwrap();
    }
    assert!(driver.wire.is_empty());
    peer.worker
        .wire(json!({"t":"kvm.take","route":2,"mouse":true}))
        .unwrap();
    assert_eq!(peer.wire.try_recv().unwrap()["t"], "kvm.refuse");
}

#[test]
fn explicit_switch_skips_corners_but_respects_policy_and_shake_preference() {
    let mut driver = desktop(true);
    let mut peer = desktop(true);
    driver
        .worker
        .helper_event("edge", &json!({"offset":0.01}))
        .unwrap();
    assert_eq!(
        driver.native.try_recv().unwrap(),
        json!({"cmd":"capture","on":false})
    );
    assert!(driver.wire.is_empty());
    driver.worker.peer.driven = false;
    driver.worker.helper_event("hotkey", &Value::Null).unwrap();
    assert!(driver.native.is_empty());
    driver.worker.peer.driven = true;
    driver.worker.helper_event("hotkey", &Value::Null).unwrap();
    peer.worker.wire(driver.wire.try_recv().unwrap()).unwrap();
    assert!(
        peer.native
            .drain()
            .any(|cmd| cmd["cmd"] == "place" && cmd["center"] == true)
    );
    peer.worker
        .wire(json!({"t":"k.wh","route":1,"dx":2,"dy":4}))
        .unwrap();
    let scroll = peer.native.try_recv().unwrap();
    assert_eq!(scroll["ev"]["dx"], -3.);
    assert_eq!(scroll["ev"]["dy"], 6.);
    driver.worker.helper_event("shake", &Value::Null).unwrap();
    assert!(driver.worker.route.is_some());
    driver.worker.settings.shake_home = true;
    driver.worker.helper_event("shake", &Value::Null).unwrap();
    assert!(driver.worker.route.is_none());
    assert_eq!(driver.wire.try_recv().unwrap()["t"], "kvm.release");
}

#[cfg(windows)]
#[test]
fn edge_drive_restates_capture_so_service_replay_keeps_capturing() {
    let mut driver = desktop(true);
    driver.worker.helper.as_mut().unwrap().via_service = true;
    driver
        .worker
        .helper_event("edge", &json!({"offset":0.5}))
        .unwrap();
    let cmds = driver.native.drain().collect::<Vec<_>>();
    assert!(cmds.iter().any(|m| {
        m["cmd"] == "capture" && m["on"] == true && m["mouse"] == true && m["keyboard"] == true
    }));
    assert!(driver.worker.route.is_some());
    assert_eq!(driver.wire.try_recv().unwrap()["t"], "kvm.take");
}

#[test]
fn admin_window_and_secure_desktop_release_only_driven_routes() {
    let (mut driver, mut peer) = driving_pair();

    // The driver ignores adminWindow (only the driven side injects) and keeps
    // its route; a letGo notice never ends a route either.
    driver
        .worker
        .native_message(json!({"event":"adminWindow"}))
        .unwrap();
    driver
        .worker
        .native_message(json!({"event":"letGo","buttons":"0","silentMs":1600}))
        .unwrap();
    assert_eq!(
        driver.worker.route.as_ref().map(|r| r.mode),
        Some(crate::Mode::Driving)
    );
    assert!(driver.wire.is_empty());

    // Driven: letGo is informational only.
    peer.worker
        .native_message(json!({"event":"letGo","buttons":"0","silentMs":1600}))
        .unwrap();
    assert!(peer.worker.route.is_some());
    assert!(peer.wire.is_empty());
    assert!(statuses(&peer).is_empty());

    // Driven: clicks over an elevated window hand control back with a reason.
    peer.worker
        .native_message(json!({"event":"adminWindow"}))
        .unwrap();
    assert!(peer.worker.route.is_none());
    assert_eq!(peer.wire.try_recv().unwrap()["t"], "kvm.home");
    assert!(statuses(&peer).iter().any(|s| s.contains("管理员")));

    // Secure desktop on the driven side homes and disables policy until it ends.
    let (mut driver, mut peer) = driving_pair();
    peer.worker
        .native_message(json!({"event":"secureDesktop","on":true}))
        .unwrap();
    assert!(peer.worker.route.is_none());
    assert!(peer.worker.secure_desktop);
    assert_eq!(peer.wire.try_recv().unwrap()["t"], "kvm.home");
    let config = peer
        .native
        .drain()
        .find(|m| m["cmd"] == "kvmConfig")
        .unwrap();
    assert_eq!(config["driveOther"], false);
    let policy = peer.wire.try_recv().unwrap();
    assert_eq!(policy["t"], "kvm.policy");
    assert_eq!(policy["drive"], false);
    assert_eq!(policy["driven"], false);
    assert!(statuses(&peer).iter().any(|s| s.contains("锁屏")));

    peer.worker
        .native_message(json!({"event":"secureDesktop","on":false}))
        .unwrap();
    assert!(!peer.worker.secure_desktop);
    let config = peer
        .native
        .drain()
        .find(|m| m["cmd"] == "kvmConfig")
        .unwrap();
    assert_eq!(config["driveOther"], true);
    let policy = peer.wire.try_recv().unwrap();
    assert_eq!(policy["drive"], true);
    assert_eq!(policy["driven"], true);

    // Secure desktop while driving (captureEnded arrives first) releases the
    // route and explains where the pointer went.
    driver
        .worker
        .native_message(json!({"event":"captureEnded","reason":"secureDesktop"}))
        .unwrap();
    driver
        .worker
        .native_message(json!({"event":"secureDesktop","on":true}))
        .unwrap();
    assert!(driver.worker.route.is_none());
    assert!(driver.worker.secure_desktop);
    assert_eq!(driver.wire.try_recv().unwrap()["t"], "kvm.release");
    let status = statuses(&driver);
    assert_eq!(
        status.iter().filter(|s| s.contains("锁屏")).count(),
        1,
        "{status:?}"
    );
}

#[test]
fn helper_ready_event_homes_an_active_route_and_failures_schedule_restart() {
    let (mut driver, _peer) = driving_pair();
    driver
        .worker
        .native_message(json!({"event":"ready"}))
        .unwrap();
    assert!(driver.worker.route.is_none());
    assert_eq!(driver.wire.try_recv().unwrap()["t"], "kvm.release");
    assert!(statuses(&driver).iter().any(|s| s.contains("重新启动")));

    let (mut driver, _peer) = driving_pair();
    driver.worker.path = Some(std::path::PathBuf::from("missing-helper"));
    driver
        .worker
        .failed(anyhow::anyhow!("键鼠助手已退出"))
        .unwrap();
    assert!(driver.worker.helper.is_none());
    assert!(driver.worker.restart_at.is_some());
    assert_eq!(
        driver.worker.restart_delay,
        std::time::Duration::from_secs(2)
    );
    assert_eq!(driver.wire.try_recv().unwrap()["t"], "kvm.release");
    driver
        .worker
        .failed(anyhow::anyhow!("键鼠助手已退出"))
        .unwrap();
    assert_eq!(
        driver.worker.restart_delay,
        std::time::Duration::from_secs(4)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_numeric_layout_reply_is_scoped_to_this_route() {
    let mut driver = desktop(false);
    let mut peer = desktop(false);
    driver.worker.helper_event("hotkey", &Value::Null).unwrap();
    peer.worker.wire(driver.wire.try_recv().unwrap()).unwrap();
    driver.worker.wire(peer.wire.try_recv().unwrap()).unwrap();
    let request = driver
        .native
        .drain()
        .find(|m| m["cmd"] == "keyLayout")
        .unwrap();
    let id = request["id"].as_u64().unwrap();
    for (reply, letter) in [(id, "z"), (id - 1, "y")] {
        driver
            .worker
            .native_message(json!({
                "id":reply,"ok":true,"layout":{"KeyY":letter},"type":true
            }))
            .unwrap();
    }
    driver
        .worker
        .helper_event("ev", &json!({"ev":{"t":"k.kd","code":"KeyY"}}))
        .unwrap();
    assert_eq!(driver.wire.try_recv().unwrap()["ch"], "z");
}
