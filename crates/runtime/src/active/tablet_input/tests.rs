use super::*;

fn setup() -> (Adapter, Receiver<Value>, Receiver<Value>) {
    let (to_input, feedback) = flume::bounded(32);
    let (outgoing, wire) = flume::bounded(32);
    let mut tx = Adapter {
        to_input,
        outgoing,
        screen: None,
        policy: policy::Policy::default(),
        drive: false,
        entry: Side::Left,
        last_route: 0,
        route: None,
    };
    tx.phone(json!({"t":"phone.info","display":{"w":2001,"h":1201,"dpi":320}}))
        .unwrap();
    assert_eq!(feedback.try_recv().unwrap()["t"], "kvm.displays");
    assert_eq!(feedback.try_recv().unwrap()["driven"], false);
    (tx, feedback, wire)
}

fn start() -> (Adapter, Receiver<Value>, Receiver<Value>) {
    let (mut tx, feedback, wire) = setup();
    tx.phone(json!({"t":"phone.input","on":true,"via":"phone"}))
        .unwrap();
    let policy = feedback.try_recv().unwrap();
    assert_eq!(policy["driven"], true);
    assert_eq!(policy["drive"], false);
    tx.local(json!({"t":"kvm.policy","drive":true})).unwrap();
    assert_eq!(feedback.try_recv().unwrap()["t"], "local.tablet.input");
    tx.local(
        json!({"t":"kvm.take","route":1,"side":"right","offset":0.25,
        "mouse":true,"keyboard":true,"crossingModifierV1":true,"crossingFlags":8}),
    )
    .unwrap();
    assert_eq!(feedback.try_recv().unwrap()["t"], "kvm.accept");
    assert_eq!(
        wire.try_recv().unwrap(),
        json!({"t":"phone.pointer","on":true,"x":1976,"y":300})
    );
    (tx, feedback, wire)
}

#[test]
fn tablet_can_neither_take_control_nor_override_disabled_accessibility() {
    let (mut tx, feedback, wire) = setup();
    tx.phone(json!({"t":"kvm.take","route":1})).unwrap();
    tx.phone(json!({"t":"k.kd","route":1,"code":"KeyV"}))
        .unwrap();
    assert!(feedback.is_empty() && wire.is_empty());
    tx.phone(json!({"t":"phone.input","on":true,"via":"adb"}))
        .unwrap();
    assert_eq!(feedback.try_recv().unwrap()["driven"], false);
    tx.phone(json!({"t":"phone.input","on":false})).unwrap();
    assert_eq!(feedback.try_recv().unwrap()["driven"], false);
    tx.local(json!({"t":"kvm.policy","drive":false})).unwrap();
    assert_eq!(feedback.try_recv().unwrap()["t"], "local.tablet.input");
    assert!(wire.is_empty());
    for _ in 0..2 {
        tx.local(json!({"t":"kvm.policy","drive":true})).unwrap();
        assert_eq!(feedback.try_recv().unwrap()["t"], "local.tablet.input");
    }
    assert_eq!(wire.try_recv().unwrap()["t"], "phone.input.ask");
    tx.local(json!({"t":"kvm.take","route":1})).unwrap();
    assert_eq!(feedback.try_recv().unwrap()["t"], "kvm.refuse");
    assert!(wire.is_empty());
}

#[test]
fn drag_scroll_and_return_use_scaled_coordinates_and_same_route() {
    let (mut tx, feedback, wire) = start();
    tx.local(json!({"t":"k.mm","route":1,"dx":-30,"dy":10}))
        .unwrap();
    tx.local(json!({"t":"k.md","route":1,"b":0})).unwrap();
    assert_eq!(wire.try_recv().unwrap()["x"], 1916);
    assert_eq!(
        wire.try_recv().unwrap(),
        json!({"t":"phone.in","a":"d","x":1916,"y":320})
    );
    tx.local(json!({"t":"k.mm","route":1,"dx":80,"dy":140}))
        .unwrap();
    let route = tx.route.as_mut().unwrap();
    route.frame_at = Instant::now();
    route.tick(&tx.outgoing).unwrap();
    assert_eq!(wire.try_recv().unwrap()["y"], 600);
    assert_eq!(wire.try_recv().unwrap()["a"], "m");
    tx.local(json!({"t":"k.mu","route":1,"b":0})).unwrap();
    assert_eq!(wire.try_recv().unwrap()["a"], "u");
    for _ in 0..2 {
        tx.local(json!({"t":"k.wh","route":1,"dy":-20})).unwrap();
    }
    assert!(wire.is_empty());
    tx.local(json!({"t":"k.mm","route":1,"dx":8})).unwrap();
    assert_eq!(wire.try_recv().unwrap()["v"], 1.);
    assert_eq!(
        wire.try_recv().unwrap(),
        json!({"t":"phone.pointer","on":false})
    );
    assert_eq!(
        feedback.try_recv().unwrap(),
        json!({"t":"kvm.home","route":1,"offset":0.5})
    );
    tx.local(json!({"t":"k.md","route":1,"b":0})).unwrap();
    assert!(wire.is_empty());
}

#[test]
fn typing_shortcuts_and_explicit_release_do_not_leak_into_next_route() {
    let (mut tx, _, wire) = start();
    for event in [
        json!({"t":"k.kd","route":1,"code":"KeyA"}),
        json!({"t":"k.ku","route":1,"code":"KeyA"}),
        json!({"t":"k.mod","route":1,"flags":0}),
        json!({"t":"k.kd","route":1,"code":"MetaLeft"}),
        json!({"t":"k.kd","route":1,"code":"KeyV"}),
        json!({"t":"kvm.release","route":2}),
        json!({"t":"k.kd","route":1,"code":"KeyC"}),
    ] {
        tx.local(event).unwrap();
    }
    assert_eq!(
        wire.try_recv().unwrap(),
        json!({"t":"phone.in","a":"k","k":29,"m":1,"d":1})
    );
    assert_eq!(
        wire.try_recv().unwrap(),
        json!({"t":"phone.in","a":"k","k":50,"m":4096,"d":1})
    );
    assert_eq!(wire.try_recv().unwrap()["on"], false);
    assert!(wire.is_empty() && tx.route.is_none());
}

#[test]
fn rotation_or_revocation_cancels_gesture_without_tapping() {
    for event in [
        json!({"t":"phone.info","display":{"w":1201,"h":2001,"dpi":320}}),
        json!({"t":"phone.input","on":false}),
    ] {
        let (mut tx, feedback, wire) = start();
        tx.local(json!({"t":"k.md","route":1,"b":0})).unwrap();
        assert_eq!(wire.try_recv().unwrap()["a"], "d");
        tx.phone(event).unwrap();
        assert_eq!(feedback.try_recv().unwrap()["t"], "kvm.home");
        assert_eq!(wire.try_recv().unwrap()["on"], false);
        tx.local(json!({"t":"k.mu","route":1,"b":0})).unwrap();
        assert!(wire.is_empty() && tx.route.is_none());
    }
}

#[test]
fn disconnected_session_stops_adapter_without_waiting_for_worker() {
    let (_worker, local) = flume::bounded(4);
    let (to_input, feedback) = flume::bounded(4);
    let (outgoing, _wire) = flume::bounded(4);
    let (session, incoming) = flume::bounded(4);
    let thread = std::thread::spawn(move || run(local, to_input, outgoing, incoming));
    assert_eq!(
        feedback.recv_timeout(Duration::from_secs(1)).unwrap()["driven"],
        false
    );
    drop(session);
    assert_eq!(
        feedback.recv_timeout(Duration::from_secs(1)),
        Err(flume::RecvTimeoutError::Disconnected)
    );
    thread.join().unwrap();
}

#[test]
fn local_focus_is_required_even_if_tablet_accessibility_is_ready() {
    let (mut tx, feedback, wire) = setup();
    tx.phone(json!({"t":"phone.input","on":true,"via":"auto"}))
        .unwrap();
    assert_eq!(feedback.try_recv().unwrap()["driven"], true);
    tx.local(json!({"t":"kvm.take","route":1,"mouse":true}))
        .unwrap();
    assert_eq!(feedback.try_recv().unwrap()["t"], "kvm.refuse");
    tx.local(json!({"t":"kvm.policy","drive":true})).unwrap();
    assert_eq!(feedback.try_recv().unwrap()["t"], "local.tablet.input");
    tx.local(json!({"t":"kvm.take","route":2,"mouse":true}))
        .unwrap();
    assert_eq!(feedback.try_recv().unwrap()["t"], "kvm.accept");
    assert_eq!(
        wire.try_recv().unwrap(),
        json!({"t":"phone.pointer","on":true,"x":1000,"y":600})
    );
    tx.local(json!({"t":"kvm.policy","drive":false})).unwrap();
    assert_eq!(feedback.try_recv().unwrap()["t"], "kvm.home");
    assert_eq!(wire.try_recv().unwrap()["on"], false);
}

#[test]
fn tablet_keyboard_report_refreshes_the_view_even_when_routing_is_unchanged() {
    use crate::{State, View, active::publish_tablet_policy};
    use std::sync::{Arc, Mutex};

    let (mut tx, feedback, wire) = setup();
    let (changed, updates) = flume::bounded(1);
    let state = State {
        view: Arc::new(Mutex::new(View {
            tablet: true,
            ..Default::default()
        })),
        changed,
        history_dirty: flume::bounded(1).0,
    };
    for (message, enabled, reported) in [
        (
            json!({"t":"phone.input","on":true,"via":"auto"}),
            true,
            false,
        ),
        (
            json!({"t":"pair.sync","key":"keyboard","value":true}),
            true,
            true,
        ),
        (
            json!({"t":"pair.sync","key":"keyboard","value":false}),
            false,
            true,
        ),
    ] {
        tx.phone(message).unwrap();
        let status = feedback.try_recv().unwrap();
        assert_eq!(status["t"], "kvm.policy");
        publish_tablet_policy(&state, &status);
        updates.try_recv().unwrap();
        let v = state.view.lock().unwrap();
        assert!(v.tablet_ready && !v.tablet_reverse && !v.alternate_input);
        assert_eq!(v.tablet_keyboard, enabled);
        assert_eq!(v.tablet_keyboard_reported, reported);
    }
    assert!(wire.is_empty() && tx.route.is_none());
    let mut v = state.view.lock().unwrap();
    v.reset_session();
    assert!(!v.tablet_keyboard_reported && !v.tablet_keyboard && !v.tablet_ready);
}

#[test]
fn negotiated_policy_waits_for_the_tablets_own_switches_and_honors_revocation() {
    let (mut tx, feedback, wire) = setup();
    tx.phone(json!({"t":"phone.input","on":true,"via":"auto","tabletPolicy":true}))
        .unwrap();
    assert_eq!(
        wire.try_recv().unwrap(),
        json!({"t":"phone.input.ask","tabletPolicy":true,"checkOnly":true})
    );
    assert_eq!(feedback.try_recv().unwrap()["tabletReason"], "waiting");
    tx.phone(json!({"t":"phone.input","on":true,"via":"phone"}))
        .unwrap();
    assert_eq!(feedback.try_recv().unwrap()["driven"], false);
    tx.phone(
        json!({"t":"phone.input","on":true,"via":"auto","tabletPolicy":true,
        "linked":true,"cursor":false,"keyboard":false}),
    )
    .unwrap();
    let paused = feedback.try_recv().unwrap();
    assert_eq!(paused["tabletReason"], "paused");
    assert_eq!(paused["tabletKeyboardReported"], true);
    tx.phone(json!({"t":"pair.sync","feature":"cursor","dir":"out","on":true}))
        .unwrap();
    assert!(feedback.is_empty());
    tx.phone(json!({"t":"pair.sync","feature":"cursor","dir":"in","on":true}))
        .unwrap();
    let status = feedback.try_recv().unwrap();
    assert_eq!(status["tabletReason"], "ready");
    assert_eq!(status["keyboard"], false);
    assert_eq!(status["tabletKeyboardReported"], true);
    tx.local(json!({"t":"kvm.policy","drive":true})).unwrap();
    assert_eq!(feedback.try_recv().unwrap()["t"], "local.tablet.input");
    tx.local(json!({"t":"kvm.take","route":3,"mouse":true,"keyboard":true}))
        .unwrap();
    assert_eq!(feedback.try_recv().unwrap()["keyboard"], false);
    assert_eq!(wire.try_recv().unwrap()["on"], true);
    tx.local(json!({"t":"k.kd","route":3,"code":"KeyV"}))
        .unwrap();
    assert!(wire.is_empty());
    tx.phone(json!({"t":"kvm.link","on":false})).unwrap();
    assert_eq!(feedback.try_recv().unwrap()["t"], "kvm.home");
    assert_eq!(feedback.try_recv().unwrap()["tabletReason"], "paused");
    assert_eq!(wire.try_recv().unwrap()["on"], false);
    tx.phone(json!({"t":"pair.sync","key":"keyboard","value":true}))
        .unwrap();
    assert_eq!(feedback.try_recv().unwrap()["driven"], false);
    assert!(tx.route.is_none());
}

#[test]
fn tablet_pointer_tuning_and_keyboard_revocation_apply_during_control() {
    let (mut tx, feedback, wire) = start();
    for m in [
        json!({"t":"pair.sync","key":"speed","value":2.}),
        json!({"t":"pair.sync","key":"speed","value":1000000.}),
        json!({"t":"pair.sync","key":"reverseScroll","value":true}),
    ] {
        tx.phone(m).unwrap();
        assert_eq!(feedback.try_recv().unwrap()["tabletReason"], "ready");
    }
    tx.local(json!({"t":"k.mm","route":1,"dx":-20})).unwrap();
    assert_eq!(tx.route.as_ref().unwrap().point(), (1896, 300));
    tx.local(json!({"t":"k.wh","route":1,"dy":1,"mode":"line"}))
        .unwrap();
    tx.local(json!({"t":"k.md","route":1,"b":0})).unwrap();
    assert_eq!(wire.try_recv().unwrap()["v"], 1.);
    assert_eq!(wire.try_recv().unwrap()["x"], 1896);
    assert_eq!(wire.try_recv().unwrap()["a"], "d");
    tx.phone(json!({"t":"pair.sync","key":"keyboard","value":false}))
        .unwrap();
    assert_eq!(feedback.try_recv().unwrap()["t"], "kvm.home");
    assert_eq!(feedback.try_recv().unwrap()["keyboard"], false);
    assert_eq!(wire.try_recv().unwrap()["on"], false);
    assert!(wire.is_empty());
}

#[test]
fn manual_take_returns_across_the_declared_layout_and_feedback_is_local_only() {
    for (side, dx, dy) in [
        ("top", 0, 700),
        ("bottom", 0, -700),
        ("right", -700, 0),
        ("left", 700, 0),
    ] {
        let (mut tx, feedback, wire) = setup();
        tx.phone(json!({"t":"phone.input","on":true,"via":"phone"}))
            .unwrap();
        assert_eq!(feedback.try_recv().unwrap()["driven"], true);
        tx.local(json!({"t":"kvm.layout","pcSide":side,"along":120,"extra":"unused"}))
            .unwrap();
        assert_eq!(
            wire.try_recv().unwrap(),
            json!({"t":"kvm.layout","pcSide":side})
        );
        for event in [
            json!({"t":"kvm.policy","drive":true}),
            json!({"t":"kvm.accept","route":1}),
            json!({"t":"kvm.refuse","route":1}),
            json!({"t":"kvm.home","route":1}),
        ] {
            tx.phone(event.clone()).unwrap();
            assert!(feedback.is_empty());
            tx.local(event.clone()).unwrap();
            assert_eq!(
                feedback.try_recv().unwrap(),
                json!({"t":"local.tablet.input","m":event})
            );
        }
        tx.local(json!({"t":"kvm.take","route":1,"mouse":true}))
            .unwrap();
        assert_eq!(feedback.try_recv().unwrap()["t"], "kvm.accept");
        assert_eq!(wire.try_recv().unwrap()["on"], true);
        tx.local(json!({"t":"k.mm","route":1,"dx":dx,"dy":dy}))
            .unwrap();
        assert_eq!(
            feedback.try_recv().unwrap(),
            json!({"t":"kvm.home","route":1,"offset":0.5})
        );
        assert_eq!(wire.try_recv().unwrap()["on"], false);
    }
}
