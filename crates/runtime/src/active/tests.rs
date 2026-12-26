use super::*;
use serde_json::json;

fn device_port() -> (
    Port<device::Command, device::View>,
    Receiver<device::Command>,
) {
    let (cmd, rx) = flume::bounded(4);
    let events = flume::bounded(1).1;
    (Port { cmd, events }, rx)
}

fn notice(seq: u64) -> Value {
    json!({"t":"notify.item","app":"mail","seq":seq})
}

#[test]
fn notification_burst_preserves_order_and_room_for_control_and_legacy_frames() {
    for [first, second] in [
        ["notify.policy", "device.result"],
        ["notify.hello", "device.act"],
        ["notif", "notif.gone"],
        ["notif.policy", "device.state"],
    ] {
        let (port, rx) = device_port();
        for seq in 1..=32 {
            port.push_wire(notice(seq)).unwrap();
        }
        assert_eq!(rx.len(), 2);
        let first = json!({"t":first});
        let second = json!({"t":second});
        port.push_wire(first.clone()).unwrap();
        port.push_wire(notice(33)).unwrap();
        port.push_wire(second.clone()).unwrap();
        assert!(rx.is_full());
        port.push_wire(notice(34)).unwrap();
        for expected in [notice(1), notice(2), first, second] {
            assert!(matches!(rx.try_recv(), Ok(device::Command::Wire(m)) if m == expected));
        }
        port.push_wire(notice(35)).unwrap();
        assert!(matches!(rx.try_recv(), Ok(device::Command::Wire(m)) if m == notice(35)));
        assert!(rx.is_empty());
    }
}

#[test]
fn notification_shedding_never_hides_a_disconnected_worker() {
    for depth in [0, 2, 4] {
        let (port, rx) = device_port();
        for _ in 0..depth {
            port.push_wire(json!({"t":"notify.policy"})).unwrap();
        }
        drop(rx);
        assert!(port.push_wire(notice(1)).is_err());
        assert!(port.push_wire(json!({"t":"notify.policy"})).is_err());
    }
}
