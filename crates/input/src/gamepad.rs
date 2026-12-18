//! An explicit, mouse-only route. No global polling and no virtual driver.
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::Input::XboxController::{
    XINPUT_GAMEPAD, XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK,
    XINPUT_GAMEPAD_LEFT_THUMB_DEADZONE, XINPUT_STATE, XInputGetState,
};

const PERIOD: Duration = Duration::from_millis(12);
const BUTTONS: u16 = XINPUT_GAMEPAD_A | XINPUT_GAMEPAD_B | XINPUT_GAMEPAD_BACK;

pub(super) struct Pad {
    index: u32,
    held: u16,
    next: Instant,
}

fn read(index: u32) -> Option<XINPUT_GAMEPAD> {
    let mut state = XINPUT_STATE::default();
    // XInput writes exactly one state into the caller's buffer.
    (unsafe { XInputGetState(index, &mut state) } == 0).then_some(state.Gamepad)
}

pub(super) fn snapshot(index: u32) -> Option<[u8; 12]> {
    read(index).map(report)
}

pub(super) fn vibrate(index: u32, levels: [u8; 2]) {
    use windows_sys::Win32::UI::Input::XboxController::{XINPUT_VIBRATION, XInputSetState};
    // Cap physical force at half-scale even if the game requests maximum.
    let motors = XINPUT_VIBRATION {
        wLeftMotorSpeed: u16::from(levels[0]) * 128,
        wRightMotorSpeed: u16::from(levels[1]) * 128,
    };
    // Only the locally selected XInput slot can be addressed.
    unsafe {
        XInputSetState(index, &motors);
    }
}

// The pinned clients use a sequential button mask and positive Y down.
fn report(pad: XINPUT_GAMEPAD) -> [u8; 12] {
    use windows_sys::Win32::UI::Input::XboxController::*;
    let mut bits = 0u16;
    for (bit, mask) in [
        XINPUT_GAMEPAD_A,
        XINPUT_GAMEPAD_B,
        XINPUT_GAMEPAD_X,
        XINPUT_GAMEPAD_Y,
        XINPUT_GAMEPAD_LEFT_SHOULDER,
        XINPUT_GAMEPAD_RIGHT_SHOULDER,
        XINPUT_GAMEPAD_BACK,
        XINPUT_GAMEPAD_START,
        XINPUT_GAMEPAD_LEFT_THUMB,
        XINPUT_GAMEPAD_RIGHT_THUMB,
        XINPUT_GAMEPAD_DPAD_UP,
        XINPUT_GAMEPAD_DPAD_DOWN,
        XINPUT_GAMEPAD_DPAD_LEFT,
        XINPUT_GAMEPAD_DPAD_RIGHT,
    ]
    .into_iter()
    .enumerate()
    {
        if pad.wButtons & mask != 0 {
            bits |= 1 << bit;
        }
    }
    let mut bytes = [0; 12];
    bytes[..2].copy_from_slice(&bits.to_le_bytes());
    for (i, value) in [
        pad.sThumbLX,
        pad.sThumbLY.saturating_neg(),
        pad.sThumbRX,
        pad.sThumbRY.saturating_neg(),
    ]
    .into_iter()
    .enumerate()
    {
        bytes[2 + 2 * i..4 + 2 * i].copy_from_slice(&value.to_le_bytes());
    }
    bytes[10] = pad.bLeftTrigger;
    bytes[11] = pad.bRightTrigger;
    bytes
}

#[test]
fn full_report_keeps_trigger_and_button_ranges() {
    use windows_sys::Win32::UI::Input::XboxController::*;
    let bytes = report(XINPUT_GAMEPAD {
        wButtons: XINPUT_GAMEPAD_X | XINPUT_GAMEPAD_BACK | XINPUT_GAMEPAD_DPAD_RIGHT,
        sThumbLX: -1,
        sThumbLY: i16::MIN,
        sThumbRX: i16::MAX,
        sThumbRY: 255,
        bLeftTrigger: 255,
        bRightTrigger: 129,
    });
    assert_eq!(
        bytes,
        [68, 32, 255, 255, 255, 127, 255, 127, 1, 255, 255, 129]
    );
}

fn axis(value: i16) -> f64 {
    let dead = f64::from(XINPUT_GAMEPAD_LEFT_THUMB_DEADZONE);
    let v = f64::from(value);
    let scale = ((v.abs() - dead) / (32768.0 - dead)).clamp(0., 1.);
    v.signum() * 18.0 * scale * scale
}

impl Pad {
    pub fn connect() -> Option<Self> {
        let index =
            (0..4).find(|&index| read(index).is_some_and(|pad| pad.wButtons & BUTTONS == 0))?;
        Some(Self {
            index,
            held: 0,
            next: Instant::now() + PERIOD,
        })
    }

    pub fn wait(&self) -> Duration {
        self.next.saturating_duration_since(Instant::now())
    }

    pub fn poll(&mut self) -> Option<Vec<Value>> {
        let now = Instant::now();
        if now < self.next {
            return Some(Vec::new());
        }
        self.next = now + PERIOD;
        self.translate(read(self.index)?)
    }

    fn translate(&mut self, pad: XINPUT_GAMEPAD) -> Option<Vec<Value>> {
        if pad.wButtons & XINPUT_GAMEPAD_BACK != 0 {
            return None;
        }
        let mut events = Vec::new();
        let (dx, dy) = (axis(pad.sThumbLX), -axis(pad.sThumbLY));
        if dx != 0. || dy != 0. {
            events.push(json!({"t":"k.mm","dx":dx,"dy":dy}));
        }
        for (bit, b) in [(XINPUT_GAMEPAD_A, 0), (XINPUT_GAMEPAD_B, 1)] {
            if (self.held ^ pad.wButtons) & bit != 0 {
                events.push(json!({"t":if pad.wButtons & bit == 0 {"k.mu"} else {"k.md"}, "b":b}));
            }
        }
        self.held = pad.wButtons;
        Some(events)
    }
}

#[test]
fn dead_zone_click_and_return() {
    let mut pad = Pad {
        index: 0,
        held: 0,
        next: Instant::now(),
    };
    let mut state = XINPUT_GAMEPAD {
        sThumbLX: 1200,
        wButtons: XINPUT_GAMEPAD_A,
        ..Default::default()
    };
    assert_eq!(pad.translate(state).unwrap(), [json!({"t":"k.md","b":0})]);
    assert!(pad.translate(state).unwrap().is_empty());
    state.sThumbLY = i16::MIN;
    state.wButtons = 0;
    let out = pad.translate(state).unwrap();
    assert_eq!(out[0]["dy"], 18.);
    assert_eq!(out[1]["t"], "k.mu");
    state.wButtons = XINPUT_GAMEPAD_BACK;
    assert!(pad.translate(state).is_none());
}
