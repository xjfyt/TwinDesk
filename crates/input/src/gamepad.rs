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
