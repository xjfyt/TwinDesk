//! Exercise the real route engine with a pair of bounded helper/wire queues.
use super::*;
use crate::{Event, InputAction, Settings, Side, Worker};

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

#[test]
fn idle_uses_the_display_deadline_and_ready_queues_alternate() {
    use crate::{Command, Wake};
    let mut d = desktop(true);
    d.worker.next_display_check = Instant::now() + Duration::from_secs(3);
    let helper = d.worker.helper.as_ref().unwrap();
    assert!(d.worker.next_timeout(helper) > Duration::from_secs(2));
    d.worker.settings.stay_apps.push("editor".into());
    assert_eq!(d.worker.next_timeout(helper), Duration::ZERO);
    let (tx, rx) = flume::bounded(2);
    let (out, events) = flume::bounded(2);
    d.worker.helper.as_mut().unwrap().messages = events;
    for i in 0..2 {
        tx.try_send(Command::Wire(json!({"n":i}))).unwrap();
        out.try_send(json!({"n":i})).unwrap();
    }
    for i in 0..2 {
        assert!(
            matches!(d.worker.next_wake(&rx,false), Some(Wake::Command(Command::Wire(m))) if m["n"]==i)
        );
        assert!(matches!(d.worker.next_wake(&rx,true), Some(Wake::Native(m)) if m["n"]==i));
    }
}

#[test]
fn explicit_home_fences_stale_edges_and_timed_out_drag_releases_input() {
    let (mut driver, mut peer) = driving_pair();
    driver.worker.bring_home().unwrap();
    driver
        .worker
        .native_message(json!({"event":"edge","offset":0.5}))
        .unwrap();
    assert!(driver.worker.route.is_none());
    assert!(driver.native.drain().any(|m| m["cmd"] == "kvmConfig"));
    assert!(driver.wire.drain().all(|m| m["t"] != "kvm.take"));
    peer.worker
        .expect_drag(&json!({"drag":{"count":1}}))
        .unwrap();
    peer.worker.incoming_drag.as_mut().unwrap().waiting = Some(Instant::now());
    peer.worker.tick_drag().unwrap();
    assert!(peer.worker.route.is_none());
    assert!(peer.native.drain().any(|m| m["cmd"] == "releaseAll"));
    assert_eq!(peer.wire.try_recv().unwrap()["t"], "kvm.home");
}

fn driving_pair() -> (Desktop, Desktop) {
    driving_pair_with_shortcut(false)
}

fn driving_pair_with_shortcut(enabled: bool) -> (Desktop, Desktop) {
    driving_pair_with_permissions(enabled, false)
}

fn driving_pair_with_permissions(shortcut: bool, through: bool) -> (Desktop, Desktop) {
    let mut driver = desktop(true);
    driver.worker.switch_enabled = shortcut;
    if through {
        driver.worker.settings.crossing_modifier = "";
        driver.worker.extra_edge = Some((7, Side::Right));
        driver.worker.through_side = Some(driver.worker.settings.side);
    }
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
fn drag_burst_preserves_turns_and_reversals_before_button_up() {
    let (_driver, mut peer) = driving_pair();
    peer.worker
        .wire(json!({"t":"k.md","route":1,"b":0}))
        .unwrap();
    for (dx, dy) in [(2, 0), (4, 0), (-3, 0), (0, 5)] {
        peer.worker
            .wire(json!({"t":"k.mm","route":1,"dx":dx,"dy":dy}))
            .unwrap();
    }
    peer.worker
        .wire(json!({"t":"k.mu","route":1,"b":0}))
        .unwrap();
    let events: Vec<_> = peer.native.drain().map(|v| v["ev"].clone()).collect();
    assert_eq!(events.len(), 5);
    assert_eq!(events[0]["t"], "k.md");
    assert_eq!(events[1]["dx"], 6.);
    assert_eq!(events[2]["dx"], -3.);
    assert_eq!(events[3]["dy"], 5.);
    assert_eq!(events[4]["t"], "k.mu");
}

#[test]
fn captured_drag_preserves_a_zero_net_reversal_and_a_turn_before_button_up() {
    let (mut driver, mut peer) = driving_pair();
    // All samples are waiting in the capture queue at once. Reaching the
    // opposite edge and coming back is not equivalent to standing still.
    for event in [
        json!({"t":"k.md","b":0}),
        json!({"t":"k.mm","dx":2,"dy":0}),
        json!({"t":"k.mm","dx":4,"dy":0}),
        json!({"t":"k.mm","dx":-6,"dy":0}),
        json!({"t":"k.mm","dx":0,"dy":5}),
        json!({"t":"k.mu","b":0}),
    ] {
        driver
            .worker
            .helper_event("ev", &json!({"ev":event}))
            .unwrap();
    }
    for event in driver.wire.drain() {
        peer.worker.wire(event).unwrap();
    }
    let events: Vec<_> = peer.native.drain().map(|v| v["ev"].clone()).collect();
    assert_eq!(events.len(), 5);
    assert_eq!(events[0]["t"], "k.md");
    assert_eq!(events[1]["dx"], 6.);
    assert_eq!(events[2]["dx"], -6.);
    assert_eq!(events[3]["dy"], 5.);
    assert_eq!(events[4]["t"], "k.mu");
}

#[test]
fn saturated_native_injector_reserves_room_for_motion_and_button_up() {
    let (_driver, mut peer) = driving_pair();
    let (_tx, commands) = flume::bounded(1);
    peer.worker.tick_route(&commands).unwrap();
    peer.worker
        .wire(json!({"t":"k.md","route":1,"b":0}))
        .unwrap();
    peer.native.drain().for_each(drop);
    for _ in 0..62 {
        peer.worker.native(Value::Null).unwrap();
    }
    for dx in [7, -3, 2] {
        peer.worker
            .wire(json!({"t":"k.mm","route":1,"dx":dx,"dy":0}))
            .unwrap();
        peer.worker.tick_route(&commands).unwrap();
        assert_eq!(peer.native.len(), 62);
    }
    peer.worker
        .wire(json!({"t":"k.mu","route":1,"b":0}))
        .unwrap();
    let actions: Vec<_> = peer
        .native
        .drain()
        .skip(62)
        .map(|v| v["ev"].clone())
        .collect();
    assert_eq!(actions.len(), 2);
    assert_eq!(actions[0]["t"], "k.mm");
    assert_eq!(actions[0]["dx"], 6.);
    assert_eq!(actions[1]["t"], "k.mu");
}

#[test]
fn a_capture_turn_never_overtakes_a_queued_wheel_after_pressure_clears() {
    let (mut driver, _peer) = driving_pair();
    for _ in 0..8 {
        driver.worker.outgoing.try_send(Value::Null).unwrap();
    }
    driver
        .worker
        .helper_event(
            "ev",
            &json!({"ev":{"t":"k.wh","mode":"pixel","dx":0,"dy":2}}),
        )
        .unwrap();
    assert_eq!(driver.wire.drain().count(), 8);
    for ev in [
        json!({"t":"k.mm","dx":4,"dy":0}),
        json!({"t":"k.mm","dx":-2,"dy":0}),
        json!({"t":"k.md","b":0}),
    ] {
        driver.worker.helper_event("ev", &json!({"ev":ev})).unwrap();
    }
    let events: Vec<_> = driver.wire.drain().collect();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["t"], "k.wh");
    assert_eq!(events[1]["dx"], 4.);
    assert_eq!(events[2]["dx"], -2.);
    assert_eq!(events[3]["t"], "k.md");
}

#[test]
fn noisy_turns_cannot_fill_the_wire_or_cancel_the_final_displacement() {
    let (mut driver, _peer) = driving_pair();
    driver
        .worker
        .helper_event("ev", &json!({"ev":{"t":"k.md","b":0}}))
        .unwrap();
    for i in 0..512 {
        let dx = if i % 2 == 0 { 3 } else { -2 };
        driver
            .worker
            .helper_event("ev", &json!({"ev":{"t":"k.mm","dx":dx,"dy":0}}))
            .unwrap();
    }
    assert_eq!(driver.wire.len(), 8);
    driver
        .worker
        .helper_event("ev", &json!({"ev":{"t":"k.mu","b":0}}))
        .unwrap();
    let events: Vec<_> = driver.wire.drain().collect();
    assert_eq!(events.len(), 10);
    assert_eq!(events[0]["t"], "k.md");
    assert_eq!(events.last().unwrap()["t"], "k.mu");
    assert_eq!(
        events.iter().filter_map(|m| m["dx"].as_f64()).sum::<f64>(),
        256.
    );
}

#[test]
fn wheel_burst_preserves_release_and_does_not_leak_after_return() {
    let (mut driver, mut peer) = driving_pair();
    driver
        .worker
        .helper_event("ev", &json!({"ev":{"t":"k.kd","code":"KeyA"}}))
        .unwrap();
    peer.worker.wire(driver.wire.try_recv().unwrap()).unwrap();
    for _ in 0..8 {
        driver.worker.outgoing.try_send(Value::Null).unwrap();
    }
    let wheel = json!({"ev":{"t":"k.wh","mode":"pixel","dx":0,"dy":2}});
    for _ in 0..160 {
        driver.worker.helper_event("ev", &wheel).unwrap();
    }
    driver
        .worker
        .helper_event("ev", &json!({"ev":{"t":"k.mm","dx":4,"dy":1}}))
        .unwrap();
    driver.worker.helper_event("ev", &wheel).unwrap();
    driver
        .worker
        .helper_event("ev", &json!({"ev":{"t":"k.ku","code":"KeyA"}}))
        .unwrap();
    let sent: Vec<_> = driver.wire.drain().skip(8).collect();
    assert_eq!(
        sent.iter()
            .map(|v| v["t"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["k.wh", "k.mm", "k.wh", "k.ku"]
    );
    assert_eq!(sent[0]["dy"], 320.);
    for event in sent {
        peer.worker.wire(event).unwrap();
    }
    let injected: Vec<_> = peer
        .native
        .drain()
        .filter(|m| m["cmd"] == "inject")
        .collect();
    assert_eq!(injected.first().unwrap()["ev"]["t"], "k.kd");
    assert_eq!(injected.last().unwrap()["ev"]["t"], "k.ku");

    for _ in 0..8 {
        driver.worker.outgoing.try_send(Value::Null).unwrap();
    }
    driver.worker.helper_event("ev", &wheel).unwrap();
    driver.worker.bring_home().unwrap();
    let release = driver.wire.drain().nth(8).unwrap();
    assert_eq!(release["t"], "kvm.release");
    peer.worker.wire(release).unwrap();
    assert!(
        peer.native
            .drain()
            .any(|message| message["cmd"] == "releaseAll")
    );
    confirm_config(&mut driver.worker, &driver.native);
    driver.worker.helper_event("hotkey", &Value::Null).unwrap();
    let take = driver.wire.try_recv().unwrap();
    assert_eq!(take["t"], "kvm.take");
    peer.worker.wire(take).unwrap();
    driver.worker.wire(peer.wire.try_recv().unwrap()).unwrap();
    driver
        .worker
        .helper_event("ev", &json!({"ev":{"t":"k.kd","code":"KeyB"}}))
        .unwrap();
    assert_eq!(driver.wire.try_recv().unwrap()["code"], "KeyB");
}

#[test]
fn saturated_motion_preserves_slots_for_a_final_move_and_key_release() {
    let (mut driver, _peer) = driving_pair();
    let (_tx, commands) = flume::bounded(1);
    driver.worker.tick_route(&commands).unwrap();
    driver
        .worker
        .helper_event("ev", &json!({"ev":{"t":"k.kd","code":"KeyA"}}))
        .unwrap();
    driver.wire.drain().for_each(drop);
    for _ in 0..62 {
        driver.worker.outgoing.try_send(Value::Null).unwrap();
    }
    let motion = json!({"ev":{"t":"k.mm","dx":3,"dy":-2}});
    driver.worker.helper_event("ev", &motion).unwrap();
    // Even after the normal 16 ms deadline, do not consume either slot
    // before a following key-up can flush the merged displacement.
    std::thread::sleep(Duration::from_millis(20));
    driver.worker.tick_route(&commands).unwrap();
    assert_eq!(driver.wire.len(), 62);
    driver.worker.helper_event("ev", &motion).unwrap();
    driver
        .worker
        .helper_event("ev", &json!({"ev":{"t":"k.ku","code":"KeyA"}}))
        .unwrap();
    let sent: Vec<_> = driver.wire.drain().skip(62).collect();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0], json!({"t":"k.mm","route":1,"dx":6.,"dy":-4.}));
    assert_eq!(sent[1]["t"], "k.ku");
    assert!(driver.worker.route.is_some());
}

#[test]
fn emergency_blocks_automatic_resume_on_the_primary_desktop() {
    use crate::{
        FocusChange,
        focus::{Focus, TEST_LEASE},
    };
    let _guard = TEST_LEASE.lock().unwrap();
    let (mut visitor, _) = driving_pair();
    visitor.worker.focus = Focus::initial(true);
    visitor.worker.visiting = true;
    visitor.worker.path = Some("simulated".into());
    visitor
        .worker
        .native_message(json!({"event":"emergency"}))
        .unwrap();
    assert!(visitor.worker.helper.is_none() && visitor.worker.route.is_none());
    assert!(visitor.worker.restart_at.is_none());
    assert!(visitor.native.drain().any(|m| m["cmd"] == "releaseAll"));
    assert!(visitor.wire.drain().any(|m| m["t"] == "kvm.release"));

    let mut primary = desktop(true);
    primary.worker.helper = None;
    primary.worker.focus = Focus::Standby;
    primary.worker.path = Some("simulated".into());
    let active = primary.worker.settings.clone();
    let mut disabled = active.clone();
    disabled.enabled = false;
    disabled.keyboard = false;
    primary.worker.apply(disabled.clone()).unwrap();
    primary.worker.apply(active).unwrap();
    assert!(visitor.worker.focus.stopped());
    assert!(
        visitor
            .worker
            .set_focus(FocusChange::Release, None)
            .unwrap()
    );
    assert!(
        primary
            .worker
            .set_focus(FocusChange::Acquire, None)
            .unwrap()
    );
    assert!(primary.worker.emergency && primary.worker.helper.is_none());
    assert!(primary.worker.focus.stopped() && !Focus::Independent.stopped());
    primary
        .worker
        .wire(json!({"t":"kvm.take","route":11}))
        .unwrap();
    assert!(primary.wire.drain().any(|m| m["t"] == "kvm.refuse"));
    primary.worker.apply(disabled).unwrap();
    assert!(!primary.worker.emergency && !primary.worker.focus.stopped());
}

#[test]
fn only_current_valid_snapshots_clear_stuck_modifiers() {
    let (_, mut peer) = driving_pair();
    peer.worker
        .wire(json!({"t":"k.kd","code":"ControlLeft","route":1}))
        .unwrap();
    assert_eq!(peer.native.try_recv().unwrap()["ev"]["t"], "k.kd");
    for (route, flags) in [(1, 16), (2, 0), (1, 2)] {
        peer.worker
            .wire(json!({"t":"k.mod","flags":flags,"route":route}))
            .unwrap();
    }
    assert!(peer.native.drain().all(|m| m["cmd"] != "inject"));
    peer.worker
        .wire(json!({"t":"k.mod","flags":0,"route":1}))
        .unwrap();
    assert_eq!(
        peer.native.try_recv().unwrap()["ev"],
        json!({"t":"k.ku","code":"ControlLeft"})
    );
    peer.worker
        .wire(json!({"t":"k.ku","code":"ControlLeft","route":1}))
        .unwrap();
    assert!(peer.native.drain().all(|m| m["cmd"] != "inject"));
}

#[test]
fn dequeued_emergency_survives_connection_loss_before_dispatch() {
    let (mut main, _other) = driving_pair();
    let (_tx, commands) = flume::bounded(1);
    let (send, rx) = flume::bounded(1);
    main.worker.helper.as_mut().unwrap().messages = rx;
    send.try_send(json!({"event":"emergency"})).unwrap();
    let wake = main.worker.next_wake(&commands, true);
    drop(main.wire);
    assert!(main.worker.disconnected(&commands));
    main.worker.preserve_emergency(&wake);
    main.worker.stop();
    assert!(main.worker.emergency);
    assert!(main.worker.route.is_none());
    assert!(main.worker.restart_at.is_none());
    assert!(main.native.drain().any(|m| m["cmd"] == "releaseAll"));
}

#[test]
fn diagnostics_distinguish_legacy_defaults_from_explicit_input_reports() {
    use crate::ReportedInput::*;
    let mut d = desktop(true);
    d.worker.path = Some("simulated".into());
    let report = |d: &Desktop| {
        d.events
            .drain()
            .find_map(|event| match event {
                Event::Controls(c) => Some(c.reported_input),
                _ => None,
            })
            .unwrap()
    };
    d.worker.publish_controls();
    assert_eq!(report(&d), Unknown);
    for (policy, expected) in [
        (
            json!({"t":"kvm.policy","drive":true,"driven":true,"mouse":true,"keyboard":true}),
            Both,
        ),
        (json!({"t":"kvm.link","on":false}), Unavailable),
        (json!({"t":"kvm.link","on":true}), Both),
        (
            json!({"t":"kvm.policy","driven":true,"mouse":true,"keyboard":false}),
            Mouse,
        ),
        (
            json!({"t":"kvm.policy","driven":true,"mouse":false,"keyboard":true}),
            Keyboard,
        ),
        (json!({"t":"kvm.policy","driven":false}), Unavailable),
        (
            json!({"t":"kvm.policy","driven":true,"keyboard":true}),
            Unknown,
        ),
        (
            json!({"t":"kvm.policy","driven":true,"mouse":true,"keyboard":true}),
            Both,
        ),
    ] {
        d.worker.wire(policy).unwrap();
        assert_eq!(report(&d), expected);
    }
    assert!(d.worker.route.is_none());
    assert!(d.wire.drain().all(|m| m["t"] != "kvm.take"));
}

#[test]
fn accepting_without_keyboard_downgrades_the_report_until_a_new_policy() {
    use crate::ReportedInput::*;
    for (mouse, before, after) in [(true, Both, Mouse), (false, Keyboard, Unavailable)] {
        let mut d = desktop(mouse);
        d.worker.path = Some("simulated".into());
        let policy =
            json!({"t":"kvm.policy","drive":true,"driven":true,"mouse":mouse,"keyboard":true});
        d.worker.wire(policy.clone()).unwrap();
        assert_eq!(d.worker.controls.reported_input, before);
        for config in d.native.drain().filter(|m| m["cmd"] == "kvmConfig") {
            d.worker
                .native_message(json!({"id":config["id"],"ok":true}))
                .unwrap();
        }
        d.worker.helper_event("hotkey", &Value::Null).unwrap();
        let take = d.wire.drain().find(|m| m["t"] == "kvm.take").unwrap();
        d.events.drain().for_each(drop);
        d.worker
            .wire(json!({"t":"kvm.accept","route":take["route"],"keyboard":false}))
            .unwrap();
        assert!(d.worker.route.is_none());
        assert!(
            d.events
                .drain()
                .any(|e| matches!(e, Event::Controls(c) if c.reported_input == after))
        );
        d.worker.wire(policy).unwrap();
        assert_eq!(d.worker.controls.reported_input, before);
    }
}

#[test]
fn local_revoke_survives_a_full_helper_queue_during_release() {
    for (driven, keyboard) in [(false, true), (true, false)] {
        let (_, mut peer) = driving_pair();
        peer.worker.path = Some("simulated".into());
        let mut next = peer.worker.settings.clone();
        next.driven = driven;
        next.keyboard = keyboard;
        while !peer.native.is_full() {
            peer.worker.native(Value::Null).unwrap();
        }
        let error = peer.worker.apply(next.clone()).unwrap_err();
        peer.worker.failed(error).unwrap();
        assert!(peer.worker.route.is_none() && peer.worker.restart_at.is_some());
        assert_eq!(peer.worker.settings, next);

        // A keyboard-only take now needs the revoked permission in either case.
        let fresh = desktop(true);
        peer.worker.helper = fresh.worker.helper;
        peer.worker
            .wire(json!({"t":"kvm.take","route":2,"mouse":false,"keyboard":true}))
            .unwrap();
        assert!(
            peer.wire
                .drain()
                .any(|m| m["t"] == "kvm.refuse" && m["route"] == 2)
        );
        assert!(fresh.native.is_empty());
    }
}

#[test]
fn peer_revoke_survives_a_full_wire_queue_during_release() {
    for revoke in [
        json!({"t":"kvm.link","on":false}),
        json!({"t":"kvm.policy","drive":true,"driven":false,"keyboard":true}),
    ] {
        let (mut driver, _) = driving_pair();
        driver.worker.path = Some("simulated".into());
        while !driver.wire.is_full() {
            driver.worker.outgoing.try_send(Value::Null).unwrap();
        }
        let error = driver.worker.wire(revoke).unwrap_err();
        driver.wire.drain().for_each(drop);
        driver.worker.failed(error).unwrap();
        assert!(driver.native.drain().any(|m| m["cmd"] == "releaseAll"));
        assert!(driver.worker.route.is_none() && driver.worker.restart_at.is_some());
        let fresh = desktop(true);
        driver.worker.helper = fresh.worker.helper;
        driver
            .worker
            .helper_event("edge", &json!({"offset":0.5}))
            .unwrap();
        assert!(driver.worker.route.is_none());
        assert!(driver.wire.drain().all(|m| m["t"] != "kvm.take"));
        assert!(
            fresh
                .native
                .drain()
                .any(|m| m["cmd"] == "capture" && m["on"] == false)
        );
    }
}

fn dispatch_during_drag_expiry(command: crate::Command) -> Worker {
    use crate::Command;
    let (_, mut peer) = driving_pair();
    peer.worker.path = Some(std::path::PathBuf::new());
    let (_messages, messages) = flume::bounded(1);
    peer.worker.helper.as_mut().unwrap().messages = messages;
    peer.worker.next_display_check = Instant::now() + Duration::from_secs(60);
    peer.worker
        .expect_drag(&json!({"drag":{"count":1}}))
        .unwrap();
    peer.worker.incoming_drag.as_mut().unwrap().waiting = Some(Instant::now());
    // The timeout fails to report cancellation just after reading a command.
    drop(peer.events);
    let (tx, commands) = flume::bounded(2);
    tx.try_send(command).unwrap();
    tx.try_send(Command::Wire(json!({"t":"bye"}))).unwrap();
    peer.worker.listen(&commands).unwrap();
    assert!(peer.worker.helper.is_none() && peer.worker.route.is_none());
    assert!(peer.native.drain().any(|m| m["cmd"] == "releaseAll"));
    peer.worker
}

#[test]
fn drag_expiry_failure_keeps_policy_changes_but_drops_a_stale_take() {
    use crate::Command;
    let mut disabled = desktop(true).worker.settings;
    disabled.enabled = false;
    disabled.keyboard = false;
    let stopped = dispatch_during_drag_expiry(Command::Settings(disabled.clone()));
    assert_eq!(stopped.settings, disabled);
    assert!(stopped.restart_at.is_none());
    let locked = dispatch_during_drag_expiry(Command::Local(InputAction::Lock(true)));
    assert!(locked.controls.locked);
    let policy =
        dispatch_during_drag_expiry(Command::Wire(json!({"t":"kvm.policy","drive":false})));
    assert!(!policy.peer.drive);
    let stale = dispatch_during_drag_expiry(Command::Wire(json!({"t":"kvm.take","route":2})));
    assert_eq!(stale.peer_route, 1);
}

#[test]
fn dead_helper_preempts_wire_backlog_and_only_preserves_emergency() {
    use crate::Command;
    let (commands, requests) = flume::bounded(1);
    commands.send(Command::Wire(json!({"t":"k.mm"}))).unwrap();
    for emergency in [false, true] {
        let (mut d, _) = driving_pair();
        d.worker.path = Some("simulated".into());
        let (tx, rx) = flume::bounded(2);
        tx.send(json!({"event":"ev","ev":{"t":"k.kd","code":"KeyA"}}))
            .unwrap();
        if emergency {
            tx.send(json!({"event":"emergency"})).unwrap();
        }
        drop(tx);
        d.worker.helper.as_mut().unwrap().messages = rx;
        let error = d.worker.tick(&requests).unwrap_err();
        d.worker.failed(error).unwrap();
        assert_eq!(d.worker.emergency, emergency);
        assert_eq!(d.worker.restart_at.is_none(), emergency);
        assert!(d.worker.helper.is_none() && d.worker.route.is_none());
        assert!(d.wire.drain().all(|m| m["t"] != "k.kd"));
        assert_eq!(requests.len(), 1);
    }
}

#[test]
#[cfg(not(target_os = "linux"))]
fn a_confirmed_lock_key_change_is_applied_only_after_capture_stops() {
    let (mut driver, mut peer) = driving_pair();
    for kind in ["k.kd", "k.ku"] {
        driver
            .worker
            .helper_event("ev", &json!({"ev":{"t":kind,"code":"CapsLock"}}))
            .unwrap();
        peer.worker.wire(driver.wire.try_recv().unwrap()).unwrap();
    }
    let commands: Vec<_> = peer.native.drain().collect();
    assert_eq!(commands[0]["ev"]["t"], "k.kd");
    assert_eq!(commands[1]["ev"]["t"], "k.ku");
    assert_eq!(commands[2]["cmd"], "caps");
    peer.worker
        .native_message(json!({"id":commands[2]["id"],"ok":true,"on":true,"num":false}))
        .unwrap();
    let echo = peer.wire.try_recv().unwrap();
    assert_eq!(echo["lockRevision"], 1);
    assert!(echo.get("num").is_none());
    driver.worker.wire(echo.clone()).unwrap();
    assert!(driver.native.is_empty());
    peer.worker
        .helper_event("return", &json!({"offset":0.5}))
        .unwrap();
    driver.worker.wire(peer.wire.try_recv().unwrap()).unwrap();
    let commands: Vec<_> = driver.native.drain().collect();
    let released = commands
        .iter()
        .position(|m| m["cmd"] == "releaseAll")
        .unwrap();
    let restored = commands.iter().position(|m| m["cmd"] == "caps").unwrap();
    assert!(restored > released);
    assert_eq!(commands[restored], json!({"cmd":"caps","set":true}));
    driver.worker.wire(echo).unwrap();
    assert!(
        driver.native.is_empty(),
        "late replies must not change idle lock states"
    );
}

#[test]
fn layout_replies_do_not_cross_workers_with_the_same_route_number() {
    let mut a = desktop(true);
    let mut b = desktop(true);
    let start = |d: &mut Desktop| {
        d.worker.helper_event("hotkey", &Value::Null).unwrap();
        let take = d.wire.try_recv().unwrap();
        d.worker
            .wire(json!({"t":"kvm.accept","route":take["route"],"keyboard":true}))
            .unwrap();
        d.native.drain().find(|m| m["cmd"] == "keyLayout").unwrap()["id"].clone()
    };
    let a_id = start(&mut a);
    let b_id = start(&mut b);
    assert_ne!(a_id, b_id);
    for (id, ch) in [(b_id, "z"), (a_id, "y")] {
        b.worker
            .native_message(json!({"ok":true,"id":id,"layout":{"KeyY":ch}}))
            .unwrap();
    }
    b.worker
        .helper_event("ev", &json!({"ev":{"t":"k.kd","code":"KeyY"}}))
        .unwrap();
    assert_eq!(b.wire.try_recv().unwrap()["ch"], "z");
}

fn local_drag() -> Value {
    if cfg!(target_os = "linux") {
        json!({"uris":["file:///tmp/Test%20file"]})
    } else if cfg!(windows) {
        json!({"paths":[r"C:\temp\Test file"]})
    } else {
        json!({"paths":["/tmp/Test file"]})
    }
}

#[test]
fn only_native_drag_edges_can_supply_paths_and_invalid_edges_release() {
    let mut desktop = desktop(true);
    let edge = json!({"event":"edge","offset":0.5,"drag":local_drag()});
    desktop.worker.native_message(edge.clone()).unwrap();
    assert_eq!(desktop.native.try_recv().unwrap()["on"], false);
    desktop.worker.drag_files = true;
    let mut invalid = edge.clone();
    let field = if cfg!(target_os = "linux") {
        "uris"
    } else {
        "paths"
    };
    invalid["drag"][field]
        .as_array_mut()
        .unwrap()
        .push(json!("relative"));
    desktop.worker.native_message(invalid).unwrap();
    assert_eq!(desktop.native.try_recv().unwrap()["on"], false);
    assert!(desktop.worker.route.is_none());
    assert!(desktop.wire.is_empty());
    desktop.worker.native_message(edge).unwrap();
    let take = desktop.wire.try_recv().unwrap();
    assert_eq!(take["drag"]["count"], 1);
    assert!(!take.to_string().contains("Test"));
    let Event::DragStart(_, paths) = desktop.events.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(paths[0].file_name().unwrap(), "Test file");
    assert!(matches!(
        desktop.events.try_recv(),
        Ok(Event::Mode(crate::Mode::Driving))
    ));
    desktop
        .worker
        .wire(json!({"t":"kvm.accept","route":take["route"]}))
        .unwrap();
    desktop
        .worker
        .helper_event("ev", &json!({"ev":{"t":"k.mu","b":0}}))
        .unwrap();
    assert!(matches!(desktop.events.try_recv(), Ok(Event::DragDrop)));
    desktop
        .worker
        .wire(json!({"t":"kvm.home","route":take["route"],"offset":0.5,"drag":local_drag()}))
        .unwrap();
    assert!(desktop.worker.route.is_none());
    assert!(
        !desktop
            .events
            .drain()
            .any(|v| matches!(v, Event::DragStart(..)))
    );
    assert!(!desktop.native.drain().any(|v| v["cmd"] == "dragLocal"));
}

#[test]
fn driven_local_file_return_sends_only_a_count_and_id() {
    let (mut driver, mut driven) = driving_pair();
    driven.worker.drag_files = true;
    driver
        .worker
        .helper_event("ev", &json!({"ev":{"t":"k.md","b":0}}))
        .unwrap();
    driven.worker.wire(driver.wire.try_recv().unwrap()).unwrap();
    driven
        .worker
        .native_message(json!({"event":"return","offset":0.5,"drag":local_drag()}))
        .unwrap();
    let home = driven.wire.drain().find(|v| v["t"] == "kvm.home").unwrap();
    assert_eq!(home["drag"]["count"], 1);
    assert!(!home.to_string().contains("Test"));
    assert!(driven.native.drain().any(|v| v["cmd"] == "releaseAll"));
    let Event::DragStart(tag, paths) = driven.events.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(home["drag"]["id"], tag);
    assert_eq!(paths[0].file_name().unwrap(), "Test file");

    #[cfg(target_os = "macos")]
    {
        driver.worker.wire(home).unwrap();
        assert!(driver.worker.route.is_none());
        arm_mac_file_drag(&mut driver, &tag, true);
    }
}

#[cfg(target_os = "macos")]
fn arm_mac_file_drag(mac: &mut Desktop, wire_id: &str, home: bool) -> Value {
    let mut events = mac.events.drain();
    let mode = if home {
        crate::Mode::Home
    } else {
        crate::Mode::Driven
    };
    assert!(events.any(|e| matches!(e, Event::Mode(m) if m == mode)));
    let expected = events
        .find_map(|e| match e {
            Event::DragHelper(m) if m["event"] == "dragExpected" => Some(m),
            _ => None,
        })
        .unwrap();
    assert_eq!(expected["wireId"], wire_id);
    let tag = &expected["tag"];
    mac.worker
        .arm_drag(
            wire_id.to_owned(),
            json!({"cmd":"dragStart","drag":tag,"items":[{"name":"Test file","dir":false}]}),
        )
        .unwrap();
    let start = mac
        .native
        .drain()
        .find(|v| v["cmd"] == "dragStart")
        .unwrap();
    assert_eq!(start["home"], home);
    assert_eq!(start["drag"], *tag);
    tag.clone()
}

#[cfg(target_os = "macos")]
#[test]
fn mac_remote_drop_waits_for_finder_before_replaying_button_up() {
    let mut driver = desktop(true);
    driver.worker.drag_files = true;
    driver
        .worker
        .native_message(json!({"event":"edge","offset":0.5,"drag":local_drag()}))
        .unwrap();
    let take = driver.wire.try_recv().unwrap();
    let mut mac = desktop(true);
    mac.worker.wire(take.clone()).unwrap();
    let tag = arm_mac_file_drag(&mut mac, take["drag"]["id"].as_str().unwrap(), false);
    for event in [
        json!({"t":"k.mm","route":take["route"],"dx":4,"dy":0}),
        json!({"t":"k.mu","route":take["route"],"b":0}),
    ] {
        mac.worker.wire(event).unwrap();
    }
    assert!(mac.native.is_empty());
    mac.worker
        .native_message(json!({"event":"dragStarted","drag":tag}))
        .unwrap();
    assert_eq!(mac.native.try_recv().unwrap()["ev"]["t"], "k.mm");
    assert_eq!(mac.native.try_recv().unwrap()["ev"]["t"], "k.mu");
    assert!(mac.native.is_empty());
}

fn switch_keys(worker: &mut Worker) {
    for (kind, code) in [
        ("k.kd", "ControlLeft"),
        ("k.kd", "ShiftRight"),
        ("k.kd", "F12"),
        ("k.kd", "F12"),
        ("k.ku", "ShiftRight"),
        ("k.ku", "F12"),
        ("k.ku", "ControlLeft"),
    ] {
        worker
            .helper_event("ev", &json!({"ev":{"t":kind,"code":code}}))
            .unwrap();
    }
}

fn switch_middle(worker: &mut Worker) {
    for event in [
        json!({"t":"k.kd","code":"ControlLeft"}),
        json!({"t":"k.kd","code":"ShiftRight"}),
        json!({"t":"k.md","b":2}),
        json!({"t":"k.ku","code":"ShiftRight"}),
        json!({"t":"k.ku","code":"ControlLeft"}),
        json!({"t":"k.mu","b":2}),
    ] {
        assert!(
            worker.route.is_some(),
            "wait until the last key or button is up"
        );
        worker.helper_event("ev", &json!({"ev":event})).unwrap();
    }
}

fn confirm_config(worker: &mut Worker, native: &Receiver<Value>) {
    let config = native
        .drain()
        .filter(|v| v["cmd"] == "kvmConfig")
        .last()
        .unwrap();
    worker
        .native_message(json!({"ok":true,"id":config["id"]}))
        .unwrap();
}

fn confirm_visit(worker: &mut Worker, native: &Receiver<Value>, screens: &Value) {
    worker
        .native_message(json!({"id":"portals","version":3,"ok":true}))
        .unwrap();
    worker.display_change(screens.clone()).unwrap();
    confirm_config(worker, native);
    worker.enter_target().unwrap();
}

#[test]
fn shortcut_releases_each_peer_before_switching_directly_both_ways() {
    direct_roundtrip(false, Switch::Shortcut, Side::Right);
    direct_roundtrip(false, Switch::Shortcut, Side::Left);
}

#[test]
fn revoked_return_restores_helper_without_taking_peer() {
    direct_roundtrip(true, Switch::Shortcut, Side::Right);
    direct_roundtrip(true, Switch::Shortcut, Side::Left);
}

fn push_pointer(worker: &mut Worker, dx: f64) {
    push_delta(worker, dx, 1.);
}

fn push_delta(worker: &mut Worker, dx: f64, dy: f64) {
    for _ in 0..2 {
        worker
            .helper_event("ev", &json!({"ev":{"t":"k.mm","dx":dx,"dy":dy}}))
            .unwrap();
    }
}

#[test]
fn fast_push_enters_the_corresponding_edge_and_honors_revocation_both_ways() {
    direct_roundtrip(false, Switch::Desktop, Side::Right);
    direct_roundtrip(true, Switch::Desktop, Side::Right);
}

#[test]
fn same_side_fast_push_lands_in_the_center_to_avoid_bouncing_back() {
    direct_roundtrip(false, Switch::Desktop, Side::Left);
    direct_roundtrip(true, Switch::Desktop, Side::Left);
}

#[test]
fn adjacent_fast_push_centers_both_ways_and_honors_revocation() {
    for side in [Side::Top, Side::Bottom] {
        direct_roundtrip(false, Switch::Desktop, side);
        direct_roundtrip(true, Switch::Desktop, side);
    }
}

#[test]
fn local_tablet_crossing_can_return_to_the_primary_in_all_layouts() {
    for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
        direct_roundtrip(false, Switch::Tablet, side);
        direct_roundtrip(true, Switch::Tablet, side);
    }
}

#[test]
fn only_a_local_adapter_return_can_skip_home_without_a_route_heartbeat() {
    for (local, dx, point, switched) in [
        (false, 80., 0.5, false),
        (true, 8., 0.5, false),
        (true, 80., 0.9, false),
        (true, 80., 0.5, true),
    ] {
        let mut extra = desktop(true);
        let worker = &mut extra.worker;
        worker.path = Some("simulated".into());
        worker.settings.crossing_modifier = "";
        worker.settings.driven = false;
        worker.visiting = true;
        worker.switch_enabled = true;
        worker.through_side = Some(worker.settings.side);
        worker.start_drive(true, None, None).unwrap();
        worker.wire(json!({"t":"kvm.accept","route":1,"keyboard":true,"heartbeat":false,"crossingModifierV1":true})).unwrap();
        push_pointer(worker, dx);
        if local {
            worker.tablet_return(1, point).unwrap();
        } else {
            worker
                .wire(json!({"t":"kvm.home","route":1,"offset":point}))
                .unwrap();
        }
        assert!(worker.route.is_none());
        assert_eq!(worker.switch_back.is_some(), switched);
    }
}

#[test]
fn only_a_local_fast_push_and_a_clean_center_return_can_skip_home() {
    for (through, dx, offset, block) in [
        (false, 80., 0.5, ""),
        (true, 0., 0.5, "wire"),
        (true, -80., 0.5, ""),
        (true, 8., 0.5, ""),
        (true, 80., 0.2, ""),
        (true, 80., 0.5, "button"),
        (true, 80., 0.5, "drag"),
        (true, 80., 0.5, "key"),
        (true, 80., 0.5, "missing"),
    ] {
        let (mut main, _peer) = driving_pair_with_permissions(true, through);
        main.worker.path = Some("simulated".into());
        main.worker.portal_capable = true;
        main.worker.extra_edge = Some((7, Side::Right));
        main.worker
            .monitors
            .update_local(json!([{"id":"0","x":0,"y":0,"w":900,"h":600}]));
        let mut home = json!({"t":"kvm.home","route":1,"offset":offset});
        match block {
            "wire" => {
                for _ in 0..2 {
                    main.worker
                        .wire(json!({"t":"k.mm","route":1,"dx":80,"dy":1}))
                        .unwrap();
                }
            }
            "button" => main
                .worker
                .helper_event("ev", &json!({"ev":{"t":"k.md","b":0}}))
                .unwrap(),
            "key" => main
                .worker
                .helper_event("ev", &json!({"ev":{"t":"k.kd","code":"KeyA"}}))
                .unwrap(),
            "drag" => home["drag"] = json!({"id":"files","count":1}),
            "missing" => home["offset"] = Value::Null,
            _ => {}
        }
        if dx != 0. {
            push_pointer(&mut main.worker, dx);
        }
        main.worker.wire(home).unwrap();
        assert!(main.worker.route.is_none());
        assert!(!main.events.drain().any(|e| matches!(e, Event::Cross(_))));
        assert!(main.native.drain().any(|m| m["cmd"] == "releaseAll"));
    }
}

enum Switch {
    Shortcut,
    Desktop,
    Tablet,
}

fn direct_roundtrip(revoke: bool, switch: Switch, extra_side: Side) {
    use crate::{
        FocusChange, Handoff,
        focus::{Focus, TEST_LEASE},
    };
    let _lease = TEST_LEASE.lock().unwrap();
    let screens = json!([{"id":"screen","x":0,"y":0,"w":1920,"h":1080}]);
    let through = !matches!(switch, Switch::Shortcut);
    let tablet = matches!(switch, Switch::Tablet);
    let (mut main, mut primary) = driving_pair_with_permissions(true, through);
    let opposite = extra_side == main.worker.settings.layout().reverse().side;
    main.worker.focus = Focus::initial(true);
    main.worker.path = Some("simulated".into());
    main.worker.portal_capable = true;
    main.worker.extra_edge = Some((7, extra_side));
    main.worker.display_change(screens.clone()).unwrap();
    confirm_config(&mut main.worker, &main.native);
    main.events.drain().for_each(drop);
    if through {
        push_pointer(&mut main.worker, 80.);
        main.worker
            .wire(json!({"t":"kvm.home","route":1,"offset":0.4}))
            .unwrap();
    } else {
        switch_keys(&mut main.worker);
    }
    assert!(matches!(
        main.events.try_recv(),
        Ok(Event::Mode(crate::Mode::Home))
    ));
    let Event::Cross(hit) = main.events.try_recv().unwrap() else {
        panic!()
    };
    assert!(main.events.is_empty(), "key repeat must not double-switch");
    assert!(main.native.drain().any(|m| m["cmd"] == "releaseAll"));
    for m in main.wire.drain() {
        assert_ne!(m["code"], "F12");
        primary.worker.wire(m).unwrap();
    }
    assert!(primary.worker.route.is_none());
    let handoff = Handoff::new(hit);
    assert!(
        main.worker
            .set_focus(FocusChange::Lend, Some(handoff.clone()))
            .unwrap()
    );
    let mut extra = desktop(true);
    extra.worker.focus = Focus::Standby;
    extra.worker.helper = None;
    extra.worker.path = Some("simulated".into());
    extra.worker.settings.side = extra_side;
    extra.worker.settings.crossing_modifier = main.worker.settings.crossing_modifier;
    extra.worker.settings.driven = false;
    assert!(
        extra
            .worker
            .set_focus(FocusChange::Visit, Some(handoff.clone()))
            .unwrap()
    );
    assert!(main.worker.helper.is_none());
    confirm_visit(&mut extra.worker, &main.native, &screens);
    let take = extra.wire.drain().find(|m| m["t"] == "kvm.take").unwrap();
    if through && opposite {
        assert_eq!(take["offset"], 0.4);
        assert_eq!(take["side"], "left");
    } else {
        assert!(take.get("offset").is_none(), "manual center placement");
    }
    extra
        .worker
        .wire(json!({"t":"kvm.accept","route":take["route"],"keyboard":true,"heartbeat":!tablet,"crossingModifierV1":true}))
        .unwrap();
    if through {
        let (dx, dy) = match extra_side {
            Side::Left => (80., 1.),
            Side::Right => (-80., 1.),
            Side::Top => (1., 80.),
            Side::Bottom => (1., -80.),
        };
        push_delta(&mut extra.worker, dx, dy);
        if tablet {
            let id = take["route"].as_u64().unwrap();
            extra.worker.tablet_return(id + 1, 0.6).unwrap();
            assert!(extra.worker.route.is_some(), "ignore stale adapter return");
            extra.worker.tablet_return(id, 0.6).unwrap();
        } else {
            extra
                .worker
                .wire(json!({"t":"kvm.home","route":take["route"],"offset":0.6}))
                .unwrap();
        }
    } else {
        switch_middle(&mut extra.worker);
    }
    let return_events: Vec<_> = extra.wire.drain().collect();
    assert!(return_events.iter().all(|m| m["b"] != 2));
    assert!(return_events.iter().any(|m| m["t"] == "kvm.release"));
    assert!(extra.worker.switch_back.is_some());
    assert!(
        extra
            .worker
            .set_focus(FocusChange::Release, Some(handoff.clone()))
            .unwrap()
    );
    if revoke {
        handoff.revoke();
    }
    assert!(
        main.worker
            .set_focus(FocusChange::Acquire, Some(handoff))
            .unwrap()
    );
    assert!(extra.worker.helper.is_none());
    assert!(main.worker.route.is_none(), "wait for the primary config");
    confirm_visit(&mut main.worker, &main.native, &screens);
    if revoke {
        assert!(main.worker.helper.is_some());
        assert!(main.worker.pending_edge.is_none());
        assert!(!main.wire.drain().any(|m| m["t"] == "kvm.take"));
        return;
    }
    let take = main.wire.drain().find(|m| m["t"] == "kvm.take").unwrap();
    if through && opposite {
        assert_eq!(take["offset"], 0.6);
        assert_eq!(take["side"], "right");
    } else {
        assert!(take.get("side").is_none());
    }
    assert!(main.worker.pending_edge.is_none());
    assert!(main.worker.switch_enabled && !main.worker.visiting);
}

#[test]
fn shortcut_requires_local_authorization_and_an_idle_mouse() {
    let (mut main, mut other) = switching_pair(true);
    other.worker.switch_enabled = true;
    other.worker.extra_edge = main.worker.extra_edge;
    main.worker
        .helper_event("ev", &json!({"ev":{"t":"k.md","b":0}}))
        .unwrap();
    switch_keys(&mut main.worker);
    switch_middle(&mut main.worker);
    main.worker
        .helper_event("ev", &json!({"ev":{"t":"k.mu","b":0}}))
        .unwrap();
    for event in main.wire.drain() {
        other.worker.wire(event).unwrap();
    }
    assert!(
        other.worker.route.is_some(),
        "wire keys may never request a handoff"
    );
    assert!(other.events.is_empty());
    assert!(main.worker.route.is_some(), "no switching during drag");
    main.worker.secure_desktop = true;
    switch_keys(&mut main.worker);
    assert!(main.worker.route.is_some());
    assert!(main.events.is_empty());
}

fn switching_pair(enabled: bool) -> (Desktop, Desktop) {
    let (mut main, other) = driving_pair_with_shortcut(enabled);
    main.worker.path = Some("simulated".into());
    main.worker.portal_capable = true;
    main.worker.extra_edge = Some((7, Side::Right));
    main.worker
        .monitors
        .update_local(json!([{"id":"0","x":0,"y":0,"w":900,"h":600}]));
    (main, other)
}

#[test]
fn ordinary_shortcuts_and_held_keys_do_not_switch_targets() {
    for enabled in [false, true] {
        let (mut main, _other) = switching_pair(enabled);
        if enabled {
            main.worker
                .helper_event("ev", &json!({"ev":{"t":"k.kd","code":"KeyA"}}))
                .unwrap();
        }
        switch_keys(&mut main.worker);
        switch_middle(&mut main.worker);
        let sent: Vec<_> = main.wire.drain().collect();
        assert!(sent.iter().any(|m| m["code"] == "F12"));
        assert_eq!(sent.iter().filter(|m| m["b"] == 2).count(), 2);
        assert!(main.worker.route.is_some());
        assert!(main.events.is_empty());
    }
}

#[test]
fn ordinary_buttons_and_an_already_held_f12_stay_on_the_original_peer() {
    let (mut main, _other) = switching_pair(true);
    for button in [2, 3, 4] {
        for kind in ["k.md", "k.mu"] {
            main.worker
                .helper_event("ev", &json!({"ev":{"t":kind,"b":button}}))
                .unwrap();
            let message = main.wire.try_recv().unwrap();
            assert_eq!(message["t"], kind);
            assert_eq!(message["b"], button);
        }
    }
    main.worker
        .helper_event("ev", &json!({"ev":{"t":"k.kd","code":"F12"}}))
        .unwrap();
    switch_keys(&mut main.worker);
    assert_eq!(main.wire.drain().filter(|m| m["code"] == "F12").count(), 4);
    assert!(main.worker.route.is_some());
    assert!(main.events.is_empty());
}

#[test]
fn disarm_mid_chord_consumes_repeats_and_release_without_switching() {
    for (down, up) in [
        (
            json!({"t":"k.kd","code":"F12"}),
            json!({"t":"k.ku","code":"F12"}),
        ),
        (json!({"t":"k.md","b":2}), json!({"t":"k.mu","b":2})),
    ] {
        let (mut main, _other) = switching_pair(true);
        for code in ["ControlLeft", "ShiftRight"] {
            main.worker
                .helper_event("ev", &json!({"ev":{"t":"k.kd","code":code}}))
                .unwrap();
        }
        main.worker.helper_event("ev", &json!({"ev":down})).unwrap();
        main.worker.arm_target(None, false, false).unwrap();
        main.worker.helper_event("ev", &json!({"ev":down})).unwrap();
        main.worker.helper_event("ev", &json!({"ev":up})).unwrap();
        main.worker
            .arm_target(Some((8, Side::Right)), true, false)
            .unwrap();
        confirm_config(&mut main.worker, &main.native);
        for code in ["ControlLeft", "ShiftRight"] {
            main.worker
                .helper_event("ev", &json!({"ev":{"t":"k.ku","code":code}}))
                .unwrap();
        }
        assert!(main.wire.drain().all(|m| m["code"] != "F12" && m["b"] != 2));
        assert!(main.worker.route.is_some());
        assert!(main.events.is_empty());
    }
}

#[test]
fn transient_secure_desktop_or_peer_revoke_invalidates_pending_switch() {
    for secure in [true, false] {
        let (mut main, _other) = switching_pair(true);
        switch_keys(&mut main.worker);
        let hit = main
            .events
            .drain()
            .find_map(|event| match event {
                Event::Cross(hit) => Some(hit),
                _ => None,
            })
            .unwrap();
        let handoff = crate::Handoff::new(hit);
        main.worker.pending_edge = Some((handoff.clone(), Value::Null));
        if secure {
            for on in [true, false] {
                main.worker
                    .native_message(json!({"event":"secureDesktop","on":on}))
                    .unwrap();
            }
        } else {
            for on in [false, true] {
                main.worker.wire(json!({"t":"kvm.link","on":on})).unwrap();
            }
        }
        assert!(!handoff.valid());
        assert!(main.worker.pending_edge.is_none());
        assert!(main.worker.route.is_none());
    }
}

#[test]
fn standby_caches_peer_layout_without_starting_input_or_echoing_policy() {
    let mut standby = desktop(true);
    standby.worker.path = Some("inactive".into());
    standby.worker.helper = None;
    standby.worker.focus = crate::focus::Focus::Standby;
    standby
        .worker
        .apply(standby.worker.settings.clone())
        .unwrap();
    let policy = standby.wire.try_recv().unwrap();
    assert_eq!(policy["drive"], false);
    assert_eq!(policy["driven"], false);
    standby.worker.wire(json!({"t":"kvm.policy","drive":true,"driven":true,"keyboard":true,"displayRoutesV1":true})).unwrap();
    standby
        .worker
        .wire(json!({"t":"kvm.layout","pcSide":"left","along":30}))
        .unwrap();
    standby.worker.wire(json!({"t":"kvm.displays","displayEpoch":8,"displays":[{"x":0,"y":0,"w":1280,"h":720}]})).unwrap();
    assert!(standby.worker.peer.portals);
    assert_eq!(standby.worker.monitors.incoming.unwrap().along, -30);
    assert_eq!(standby.worker.controls.remote[0].w, 1280);
    assert!(standby.wire.is_empty());
    standby
        .worker
        .wire(json!({"t":"kvm.take","route":2}))
        .unwrap();
    assert_eq!(standby.wire.try_recv().unwrap()["t"], "kvm.refuse");
    assert!(standby.worker.helper.is_none());
    assert!(standby.worker.route.is_none());
}

#[test]
fn direct_pad_needs_current_local_approval_and_cannot_run_while_locked() {
    use crate::{DirectPad, passthrough::Channel};
    let mut peer = desktop(true);
    peer.worker.path = Some("ordinary".into());
    let id = uuid::Uuid::new_v4();
    peer.worker.direct = Some(Channel::new(id, 0));
    peer.worker.controls.pad_token = id.as_u128();
    peer.worker.controls.direct = DirectPad::Incoming;
    peer.worker
        .wire(json!({"t":"kvm.pad","op":"accept","id":id.to_string()}))
        .unwrap();
    peer.worker.wire(json!({"t":"kvm.pad","op":"state","seq":1,"id":id.to_string(),"data":"AAAAAAAAAAAAAAAA"})).unwrap();
    peer.worker
        .local_action(InputAction::ApprovePad {
            token: 0,
            ds4: false,
        })
        .unwrap();
    assert_eq!(peer.worker.controls.direct, DirectPad::Incoming);
    assert!(peer.native.is_empty() && peer.wire.is_empty());
    peer.worker.local_action(InputAction::Lock(true)).unwrap();
    assert_eq!(peer.worker.controls.direct, DirectPad::Idle);
    assert!(peer.worker.direct.is_none());
    assert_eq!(peer.wire.try_recv().unwrap()["op"], "close");
}

#[cfg(windows)]
#[test]
fn bluetooth_reverses_roles_once_and_ignores_a_late_start_failure() {
    let mut a = desktop(true);
    let mut b = desktop(true);
    for d in [&mut a, &mut b] {
        d.worker.path = Some("ordinary".into());
        d.worker.peer.ble_v2 = true;
        d.worker.bluetooth(true).unwrap();
    }
    a.worker.wire(b.wire.try_recv().unwrap()).unwrap();
    b.worker.wire(a.wire.try_recv().unwrap()).unwrap();
    let first = a.native.try_recv().unwrap();
    let second = b.native.try_recv().unwrap();
    let (mut host, mut guest, old) = if first["cmd"] == "bleStart" {
        (a, b, first)
    } else {
        (b, a, second)
    };
    host.worker
        .native_message(json!({"event":"ble.state","state":"unsupported"}))
        .unwrap();
    guest.worker.wire(host.wire.try_recv().unwrap()).unwrap();
    let new = guest
        .native
        .drain()
        .find(|m| m["cmd"] == "bleStart")
        .unwrap();
    assert_ne!(old["info"], new["info"]);
    host.worker
        .native_message(json!({"id":old["id"],"ok":false}))
        .unwrap();
    assert_eq!(host.worker.controls.bluetooth, crate::Bluetooth::Connecting);
    guest
        .worker
        .native_message(json!({"event":"ble.state","state":"unsupported"}))
        .unwrap();
    assert_eq!(guest.worker.controls.bluetooth, crate::Bluetooth::Failed);
    assert_eq!(guest.wire.try_recv().unwrap()["off"], true);
}

#[test]
fn session_lock_releases_capture_rejects_stale_edges_and_blocks_incoming_take() {
    let (mut driver, _) = driving_pair();
    driver.worker.path = Some("ordinary".into());
    driver.worker.local_action(InputAction::Lock(true)).unwrap();
    assert!(driver.worker.route.is_none());
    let messages = driver.wire.drain().collect::<Vec<_>>();
    assert!(messages.iter().any(|m| m["t"] == "kvm.release"));
    assert!(
        messages
            .iter()
            .any(|m| m["t"] == "kvm.policy" && m["drive"] == false && m["driven"] == false)
    );
    let commands = driver.native.drain().collect::<Vec<_>>();
    assert!(commands.iter().any(|m| m["cmd"] == "releaseAll"));
    let config = commands.iter().find(|m| m["cmd"] == "kvmConfig").unwrap();
    assert_eq!(config["driveOther"], false);
    driver
        .worker
        .native_message(json!({"ok":true,"id":config["id"]}))
        .unwrap();
    driver
        .worker
        .native_message(json!({"event":"edge","offset":0.5}))
        .unwrap();
    assert_eq!(
        driver.native.try_recv().unwrap(),
        json!({"cmd":"capture","on":false})
    );
    driver
        .worker
        .wire(json!({"t":"kvm.take","route":1}))
        .unwrap();
    assert_eq!(driver.wire.try_recv().unwrap()["t"], "kvm.refuse");
    driver
        .worker
        .local_action(InputAction::Lock(false))
        .unwrap();
    assert!(
        driver
            .native
            .drain()
            .any(|m| m["cmd"] == "kvmConfig" && m["driveOther"] == true)
    );
}

#[test]
fn mapped_monitor_waits_for_native_placement_and_rejects_old_topology() {
    let mut driver = desktop(true);
    let mut peer = desktop(true);
    for desktop in [&mut driver, &mut peer] {
        desktop.worker.path = Some("ordinary".into());
        desktop.worker.peer.portals = true;
        desktop.worker.portal_capable = true;
        desktop
            .worker
            .display_change(json!([
                {"id":"12","x":0,"y":0,"w":1920,"h":1080},
                {"id":"42","x":-1920,"y":0,"w":1920,"h":1080}
            ]))
            .unwrap();
    }
    driver.worker.wire(peer.wire.try_recv().unwrap()).unwrap();
    peer.worker.wire(driver.wire.try_recv().unwrap()).unwrap();
    let generation = driver.worker.controls.generation;
    driver
        .worker
        .local_action(InputAction::Map {
            generation,
            source: 0,
            edge: Some((Side::Right, 1)),
        })
        .unwrap();
    let config = driver.native.drain().last().unwrap();
    assert_eq!(config["zones"], "none");
    assert_eq!(config["portals"][0]["source"]["cx"], 0.75);
    driver
        .worker
        .native_message(json!({"ok":true,"id":config["id"]}))
        .unwrap();
    driver
        .worker
        .native_message(json!({"event":"portal","id":config["portals"][0]["id"],"offset":0.35}))
        .unwrap();
    let mut take = driver.wire.try_recv().unwrap();
    assert_eq!(take["portal"]["index"], 1);
    take["portal"]["display"] = json!("untrusted");
    peer.worker.wire(take.clone()).unwrap();
    assert!(peer.wire.is_empty());
    let place = peer
        .native
        .drain()
        .find(|m| m["cmd"] == "placePortal")
        .unwrap();
    assert_eq!(place["display"], "42");
    assert_eq!(place["cx"], 0.25);
    assert_eq!(place["side"], "left");
    peer.worker
        .native_message(json!({"id":place["id"], "ok":true}))
        .unwrap();
    driver.worker.wire(peer.wire.try_recv().unwrap()).unwrap();
    assert!(
        peer.native
            .drain()
            .any(|m| m["cmd"] == "armReturn" && m["portal"]["display"] == "42")
    );
    peer.worker
        .display_change(json!([{"id":"12","x":0,"y":0,"w":1920,"h":1080}]))
        .unwrap();
    assert!(peer.worker.route.is_none());
    peer.wire.drain().for_each(drop);
    take["route"] = json!(2);
    take["portal"]["index"] = json!(0);
    peer.worker.wire(take).unwrap();
    assert_eq!(peer.wire.try_recv().unwrap()["t"], "kvm.refuse");
}

#[cfg(windows)]
#[test]
fn bluetooth_handshake_and_disconnect_return_to_the_normal_lane() {
    use crate::Bluetooth;
    let mut a = desktop(true);
    let mut b = desktop(true);
    for d in [&mut a, &mut b] {
        d.worker.path = Some("ordinary".into());
        d.worker.local_action(InputAction::Bluetooth(true)).unwrap();
        assert_eq!(d.worker.controls.bluetooth, Bluetooth::Waiting);
    }
    a.worker.wire(b.wire.try_recv().unwrap()).unwrap();
    b.worker.wire(a.wire.try_recv().unwrap()).unwrap();
    let first = a.native.try_recv().unwrap();
    let second = b.native.try_recv().unwrap();
    let (mut host, mut guest, info) = if first["cmd"] == "bleStart" {
        (a, b, first["info"].clone())
    } else {
        (b, a, second["info"].clone())
    };
    guest
        .worker
        .native_message(json!({"event":"ble.found","info":info,"dev":"h"}))
        .unwrap();
    assert!(guest.native.drain().any(|m| m["cmd"] == "bleOpen"));
    guest
        .worker
        .native_message(json!({"event":"ble.opened","dev":"h"}))
        .unwrap();
    let probe = guest.native.try_recv().unwrap();
    host.worker
        .native_message(json!({"event":"ble.data","dev":"g","data":probe["data"]}))
        .unwrap();
    let proof = host.native.drain().find(|m| m["cmd"] == "bleSend").unwrap();
    guest
        .worker
        .native_message(json!({"event":"ble.data","dev":"h","data":proof["data"]}))
        .unwrap();
    assert_eq!(guest.worker.controls.bluetooth, Bluetooth::Ready);
    guest.worker.local_action(InputAction::Take).unwrap();
    host.worker.wire(guest.wire.try_recv().unwrap()).unwrap();
    guest.worker.wire(host.wire.try_recv().unwrap()).unwrap();
    guest
        .worker
        .native_message(json!({"event":"ev","ev":{"t":"k.md","b":0}}))
        .unwrap();
    assert!(guest.wire.is_empty());
    let packet = guest
        .native
        .drain()
        .find(|m| m["cmd"] == "bleSend")
        .unwrap();
    host.worker
        .native_message(json!({"event":"ble.data","dev":"g","data":packet["data"]}))
        .unwrap();
    assert!(host.native.drain().any(|m| m["ev"]["t"] == "k.md"));
    guest
        .worker
        .native_message(json!({"event":"ble.gone","dev":"h"}))
        .unwrap();
    assert!(guest.worker.route.is_none());
    assert_eq!(guest.worker.controls.bluetooth, Bluetooth::Failed);
    for frame in guest.wire.drain() {
        host.worker.wire(frame).unwrap();
    }
    assert!(host.worker.route.is_none());
    assert!(host.native.drain().any(|m| m["cmd"] == "releaseAll"));
    guest.worker.local_action(InputAction::Take).unwrap();
    assert!(guest.wire.try_recv().unwrap().get("bleV1").is_none());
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
    assert!(
        statuses(&peer)
            .iter()
            .any(|s| s.contains("上次远程操作") && s.contains("管理员"))
    );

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

fn split_desktop(side: Side, screens: Value) -> (Desktop, Value) {
    let mut main = desktop(true);
    main.worker.path = Some("simulated".into());
    main.worker.portal_capable = true;
    main.worker.settings.side = side;
    main.worker.display_change(screens).unwrap();
    main.worker
        .arm_target(Some((21, side)), true, true)
        .unwrap();
    let config = main.native.drain().last().unwrap();
    main.worker
        .native_message(json!({"ok":true,"id":config["id"]}))
        .unwrap();
    main.events.drain().for_each(drop);
    main.wire.drain().for_each(drop);
    (main, config)
}

#[test]
fn same_side_reserves_the_midpoint_even_if_the_portal_cannot_fire() {
    for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
        let (mut main, config) =
            split_desktop(side, json!([{"id":"0","x":0,"y":0,"w":1920,"h":1080}]));
        assert_eq!(config["zones"], "0.0500-0.5000");
        let portal = &config["portals"][0];
        assert_eq!(portal["source"]["side"], json!(side));
        assert_eq!(portal["source"]["from"], 0.5);
        assert_eq!(portal["source"]["to"], 0.95);
        assert_eq!(portal["modifiers"], json!(["Shift"]));
        let id = &portal["id"];
        for denied in [
            json!({"event":"edge","offset":0.5}),
            json!({"event":"edge","offset":0.8}),
            json!({"event":"portal","id":id,"offset":0.49}),
            json!({"event":"portal","id":id,"offset":0.98}),
            json!({"event":"portal","id":id,"offset":0.7,"drag":{}}),
        ] {
            main.worker.native_message(denied).unwrap();
            assert_eq!(
                main.native.try_recv().unwrap(),
                json!({"cmd":"capture","on":false})
            );
            assert!(main.worker.route.is_none() && main.events.is_empty() && main.wire.is_empty());
        }
        main.worker
            .native_message(json!({"event":"portal","id":id,"offset":0.5,"crossingFlags":4}))
            .unwrap();
        let Event::Cross(hit) = main.events.try_recv().unwrap() else {
            panic!()
        };
        assert!(main.worker.may_lend(hit));
        assert!(main.wire.is_empty());
        main.worker
            .native_message(json!({"event":"edge","offset":0.49}))
            .unwrap();
        let take = main.wire.try_recv().unwrap();
        assert_eq!(take["t"], "kvm.take");
        assert_eq!(take["offset"], 0.49);
    }
}

#[test]
fn adjacent_edges_require_both_grants_and_no_crossing_modifier() {
    let (mut main, _) = split_desktop(
        Side::Right,
        json!([{"id":"0","x":0,"y":0,"w":1920,"h":1080}]),
    );
    let worker = &mut main.worker;
    worker.settings.crossing_modifier = "";
    let target = Some((22, Side::Bottom));
    worker.arm_target(target, true, false).unwrap();
    assert!(!worker.through_available());
    worker.arm_target(target, false, true).unwrap();
    assert!(!worker.through_available());
    worker.arm_target(target, true, true).unwrap();
    assert!(worker.through_available());
    worker.settings.crossing_modifier = "shift";
    assert!(!worker.through_available());
    worker.settings.crossing_modifier = "";
    worker.arm_target(None, true, true).unwrap();
    assert!(!worker.through_available());
}

#[test]
fn moving_the_primary_to_the_extra_side_fences_pending_fast_push_permission() {
    let (mut main, _) = split_desktop(
        Side::Right,
        json!([{"id":"0","x":0,"y":0,"w":1920,"h":1080}]),
    );
    main.worker.settings.crossing_modifier = "";
    main.worker.settings.side = Side::Left;
    main.worker
        .arm_target(Some((22, Side::Right)), true, true)
        .unwrap();
    assert!(main.worker.through_available());
    let config = main.native.drain().last().unwrap();
    main.worker
        .native_message(json!({"ok":true,"id":config["id"]}))
        .unwrap();
    main.worker
        .native_message(json!({"event":"portal","id":config["portals"][0]["id"],"offset":0.8}))
        .unwrap();
    let Event::Cross(hit) = main.events.try_recv().unwrap() else {
        panic!()
    };
    assert!(main.worker.may_lend(hit));
    main.worker.settings.side = Side::Right;
    assert!(!main.worker.through_available());
    assert!(!main.worker.may_lend(hit));
}

#[test]
fn same_side_clips_at_desktop_midpoint_and_disarm_restores_full_main_edge() {
    let (mut main, config) = split_desktop(
        Side::Top,
        json!([
            {"id":"a","x":-400,"y":0,"w":400,"h":720},
            {"id":"b","x":0,"y":0,"w":1200,"h":720}
        ]),
    );
    assert_eq!(config["portals"].as_array().unwrap().len(), 1);
    let portal = &config["portals"][0];
    assert_eq!(portal["source"]["display"], "b");
    assert_eq!(portal["source"]["from"], 1. / 3.);
    let midpoint = json!({"event":"portal","id":portal["id"],"offset":0.333333,"crossingFlags":4});
    main.worker.native_message(midpoint.clone()).unwrap();
    let Event::Cross(hit) = main.events.try_recv().unwrap() else {
        panic!()
    };
    assert!(main.worker.may_lend(hit));
    main.worker.settings.crossing_modifier = "";
    main.worker
        .arm_target(Some((22, Side::Top)), true, true)
        .unwrap();
    assert!(main.worker.through_available());
    main.worker.arm_target(None, false, false).unwrap();
    let full = main.native.drain().last().unwrap();
    assert_eq!(full["zones"], "0.0500-0.9500");
    assert_eq!(full["portals"], json!([]));
    main.worker
        .native_message(json!({"ok":true,"id":full["id"]}))
        .unwrap();
    assert!(!main.worker.may_lend(hit));
    main.worker.native_message(midpoint).unwrap();
    assert!(main.wire.is_empty() && main.worker.route.is_none());
    main.worker
        .native_message(json!({"event":"edge","offset":0.8}))
        .unwrap();
    assert_eq!(main.wire.try_recv().unwrap()["t"], "kvm.take");
}

#[test]
fn second_edge_reuses_the_same_helper_and_rejects_stale_edges() {
    use crate::{
        FocusChange, Handoff,
        focus::{Focus, TEST_LEASE},
    };
    let _guard = TEST_LEASE.lock().unwrap();
    let mut main = desktop(true);
    main.worker.path = Some("simulated".into());
    main.worker.focus = Focus::initial(true);
    main.worker.extra_edge = Some((21, Side::Right));
    main.worker.portal_capable = true;
    let screens = json!([
        {"x":0,"y":-720,"w":1280,"h":720},
        {"x":0,"y":0,"w":1280,"h":720}
    ]);
    let snapshot = crate::geometry::helper_displays(&screens).unwrap();
    main.worker.display_change(snapshot.clone()).unwrap();
    let config = main.native.drain().last().unwrap();
    assert_eq!(config["portals"][0]["source"]["side"], "right");
    assert_eq!(config["portals"][0]["source"]["from"], 0.1);
    assert_eq!(config["portals"][1]["source"]["to"], 0.9);
    main.worker
        .native_message(json!({"ok":true,"id":config["id"]}))
        .unwrap();
    main.events.drain().for_each(drop);
    main.worker
        .native_message(json!({"event":"portal","id":"peer-20-1","offset":0.4}))
        .unwrap();
    assert!(main.events.is_empty());
    assert_eq!(main.native.try_recv().unwrap()["on"], false);
    main.worker
        .native_message(json!({"event":"portal","id":config["portals"][1]["id"],"offset":0.4,"crossingFlags":4}))
        .unwrap();
    let Event::Cross(hit) = main.events.try_recv().unwrap() else {
        panic!()
    };
    // A revoke can race the new owner's configuration acknowledgement.
    let canceled = Handoff::new(hit);
    main.worker.pending_edge = Some((canceled.clone(), snapshot.clone()));
    canceled.revoke();
    main.worker.enter_target().unwrap();
    assert!(main.worker.pending_edge.is_none());
    assert!(main.worker.route.is_none());
    // The user changed layout after the event but before the router granted it.
    main.worker.reset_layout().unwrap();
    assert!(
        !main
            .worker
            .set_focus(FocusChange::Lend, Some(Handoff::new(hit)))
            .unwrap()
    );
    assert!(main.worker.helper.is_some());
    main.worker.configure().unwrap();
    let next = main.native.drain().last().unwrap();
    main.worker
        .native_message(json!({"ok":true,"id":next["id"]}))
        .unwrap();
    main.events.drain().for_each(drop);
    for (id, offset) in [
        (&config["portals"][1]["id"], 0.4),
        (&next["portals"][1]["id"], 0.96),
    ] {
        main.worker
            .native_message(json!({"event":"portal","id":id,"offset":offset}))
            .unwrap();
    }
    assert!(main.events.is_empty());
    main.worker
        .native_message(
            json!({"event":"portal","id":next["portals"][1]["id"],"offset":0.4,"crossingFlags":4}),
        )
        .unwrap();
    let Event::Cross(hit) = main.events.try_recv().unwrap() else {
        panic!()
    };
    let transfer = Handoff::new(hit);
    assert!(
        main.worker
            .set_focus(FocusChange::Lend, Some(transfer.clone()))
            .unwrap()
    );
    assert!(main.worker.helper.is_none());
    let parked = main.native.drain().last().unwrap();
    assert_eq!(parked["driveOther"], false);
    assert_eq!(parked["portals"], json!([]));
    let mut extra = desktop(true);
    extra.worker.path = Some("simulated".into());
    extra.worker.helper = None;
    extra.worker.focus = Focus::Standby;
    extra.worker.settings.driven = false;
    assert!(
        !extra
            .worker
            .set_focus(FocusChange::Visit, Some(transfer.clone()))
            .unwrap(),
        "reject a visit if the target side has changed"
    );
    extra.worker.settings.side = Side::Right;
    extra
        .worker
        .monitors
        .update_remote(&json!([{"x":0,"y":0,"w":1280,"h":720}]));
    assert!(
        extra
            .worker
            .set_focus(FocusChange::Visit, Some(transfer.clone()))
            .unwrap()
    );
    extra.worker.enter_target().unwrap();
    assert!(extra.worker.route.is_none(), "wait for new configuration");
    let config = main.native.drain().last().unwrap();
    assert_eq!(config["cmd"], "kvmConfig");
    assert_eq!(config["driveOther"], false);
    extra
        .worker
        .native_message(json!({"ok":true,"id":config["id"]}))
        .unwrap();
    extra
        .worker
        .native_message(json!({"ok":true,"id":DISPLAYS,"displays":screens}))
        .unwrap();
    extra.worker.enter_target().unwrap();
    assert!(
        extra.worker.route.is_none(),
        "ignore the lender's old display poll"
    );
    extra
        .worker
        .native_message(json!({"ok":true,"id":"visit-displays","displays":screens}))
        .unwrap();
    let config = main.native.drain().last().unwrap();
    extra
        .worker
        .native_message(json!({"ok":true,"id":config["id"]}))
        .unwrap();
    extra.worker.enter_target().unwrap();
    let take = extra.wire.drain().find(|m| m["t"] == "kvm.take").unwrap();
    assert_eq!(take["side"], "left");
    assert!((take["offset"].as_f64().unwrap() - 0.7).abs() < 1e-9);
    assert_eq!(take["along"], 504);
    assert_eq!(take["crossingFlags"], 4);
    assert!(!main.wire.drain().any(|m| m["t"] == "kvm.take"));
    assert!(
        main.native
            .drain()
            .any(|m| m["cmd"] == "capture" && m["on"] == true)
    );
    extra
        .worker
        .wire(json!({"t":"kvm.home","route":take["route"]}))
        .unwrap();
    assert!(
        extra
            .worker
            .set_focus(FocusChange::Release, Some(transfer.clone()))
            .unwrap()
    );
    assert!(
        main.worker
            .set_focus(FocusChange::Acquire, Some(transfer))
            .unwrap()
    );
    assert!(extra.worker.helper.is_none());
    assert!(
        main.native
            .drain()
            .any(|m| m["cmd"] == "kvmConfig" && m["side"] == "left")
    );
    assert!(main.worker.helper.is_some());
}

#[test]
fn hotplug_during_transfer_cancels_capture_and_releases_active_visit() {
    let mut d = desktop(true);
    d.worker.path = Some("simulated".into());
    d.worker.extra_edge = Some((10, Side::Right));
    d.worker.portal_capable = true;
    let before = json!([{"id":"0","x":0,"y":0,"w":1280,"h":720}]);
    d.worker.display_change(before.clone()).unwrap();
    let config = d.native.drain().last().unwrap();
    d.worker.controls.edges[0] = Some((Side::Left, 0));
    assert!(!d.worker.target_available());
    assert!(d.worker.target_rules().is_empty());
    d.worker.controls.edges[0] = None;
    d.worker
        .native_message(json!({"ok":true,"id":config["id"]}))
        .unwrap();
    d.events.drain().for_each(drop);
    d.worker
        .native_message(json!({"event":"portal","id":config["portals"][0]["id"],"offset":0.4}))
        .unwrap();
    let Event::Cross(hit) = d.events.try_recv().unwrap() else {
        panic!()
    };
    let grant = crate::Handoff::new(hit);
    d.worker.visiting = true;
    d.worker.settings.driven = false;
    d.worker.settings.side = Side::Right;
    d.worker.pending_edge = Some((grant.clone(), before.clone()));
    d.worker
        .display_change(json!([{"id":"0","x":0,"y":0,"w":1600,"h":900}]))
        .unwrap();
    d.worker.enter_target().unwrap();
    assert!(!grant.valid());
    assert!(d.worker.pending_edge.is_none());
    assert!(
        !d.native
            .drain()
            .any(|m| m["cmd"] == "capture" && m["on"] == true)
    );
    d.worker
        .start_drive(true, Some(&json!({"offset":0.5})), None)
        .unwrap();
    d.worker.display_change(before).unwrap();
    assert!(d.worker.route.is_none());
    assert!(d.native.drain().any(|m| m["cmd"] == "releaseAll"));
    assert!(d.wire.drain().any(|m| m["t"] == "kvm.release"));
}

#[cfg(windows)]
#[test]
fn service_path_needs_a_config_ack_and_disappears_on_stop() {
    let mut d = desktop(true);
    d.worker.path = Some("mock".into());
    d.worker.defer_service(false);
    assert_eq!(
        d.worker.controls.service_failure,
        Some("上次服务连接未完成初始化")
    );
    d.worker.professional = true;
    d.worker.retry_service = None;
    let helper = d.worker.helper.as_mut().unwrap();
    helper.ready = false;
    helper.via_service = true;
    let snapshot = |d: &Desktop| {
        d.events
            .drain()
            .filter_map(|e| match e {
                Event::Controls(c) => Some(c),
                _ => None,
            })
            .last()
            .unwrap()
    };
    d.worker.configure().unwrap();
    d.worker.publish_controls();
    let pending = snapshot(&d);
    assert!(!pending.service_ready && !pending.helper_ready);
    confirm_config(&mut d.worker, &d.native);
    let active = snapshot(&d);
    assert!(active.service_ready && active.helper_ready);
    assert!(active.service_failure.is_none());
    d.worker.stop();
    let stopped = snapshot(&d);
    assert!(!stopped.service_ready && !stopped.helper_ready);
}

#[cfg(windows)]
#[test]
fn stable_service_gets_a_fresh_retry_budget_and_idle_agent_must_answer() {
    let mut d = desktop(true);
    d.worker.service_attempts = 2;
    d.worker.service_ready_since = Some(Instant::now());
    d.worker.defer_service(true);
    assert!(d.worker.retry_service.is_none());
    d.worker.service_ready_since = Some(Instant::now() - Duration::from_secs(31));
    d.worker.defer_service(true);
    assert_eq!(d.worker.service_attempts, 1);
    assert!(d.worker.retry_service.is_some());

    // Keep the event queue alive; the local helper can still answer displays
    // when the service agent has stopped processing messages.
    let (events, messages) = flume::bounded(1);
    let helper = d.worker.helper.as_mut().unwrap();
    helper.messages = messages;
    helper.via_service = true;
    let (_tx, commands) = flume::bounded(1);
    d.worker.tick(&commands).unwrap();
    assert!(d.native.try_iter().any(|m| m["cmd"] == "ping"));
    let helper = d.worker.helper.as_mut().unwrap();
    helper.ping = Some(Instant::now() - Duration::from_secs(6));
    helper.ping_agent(true).unwrap();
    assert!(helper.check().is_err());
    helper.reply(&json!({"id": PING, "ok": true})).unwrap();
    helper.check().unwrap();
    drop(events);
}

#[cfg(windows)]
#[test]
fn service_retry_is_bounded_and_cannot_interrupt_control_or_emergency() {
    let (mut d, _peer) = driving_pair();
    d.worker.path = Some("mock".into());
    for expected in [true, true, false] {
        d.worker.defer_service(true);
        assert_eq!(
            d.worker.controls.service_failure,
            Some("上次服务通道在接通后中断")
        );
        assert_eq!(d.worker.retry_service.is_some(), expected);
        assert!(!d.worker.professional);
    }
    d.worker.retry_service = Some(Instant::now());
    d.worker.retry_service_if_idle().unwrap();
    assert!(d.worker.route.is_some() && d.worker.helper.is_some());
    d.worker
        .native_message(json!({"event":"emergency"}))
        .unwrap();
    d.worker.retry_service_if_idle().unwrap();
    assert!(d.worker.emergency && d.worker.helper.is_none() && !d.worker.professional);
}
