use super::*;

fn setup() -> (Adapter, Receiver<Value>, Receiver<Value>) {
    let (to_input, feedback) = flume::bounded(32);
    let (outgoing, wire) = flume::bounded(32);
    let mut tx = Adapter {
        to_input,
        outgoing,
        screen: None,
        allowed: false,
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
    assert!(wire.is_empty());
    for _ in 0..2 {
        tx.local(json!({"t":"kvm.policy","drive":true})).unwrap();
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
