//! DOM codes emitted by the desktop helpers to Android KeyEvent values.
//! InputService.key applies only down events and reads modifiers from meta.
use serde_json::Value;

const SHIFT: u32 = 1;
const CTRL: u32 = 0x1000;
const CAPS: u32 = 0x100000;
const NUM: u32 = 0x200000;

#[derive(Default)]
pub(super) struct Keys {
    // Each family uses two bits so releasing one Shift doesn't release both.
    held: u8,
    crossing: u8,
    pub(super) caps: bool,
    caps_down: bool,
}

impl Keys {
    pub(super) fn new(flags: u64) -> Self {
        Self {
            crossing: flags as u8 & 15,
            ..Self::default()
        }
    }

    pub(super) fn reconcile(&mut self, flags: u64) {
        self.crossing &= flags as u8;
        // k.mod: Meta, Control, Alt, Shift. A snapshot can't tell sides apart.
        for i in 0..4 {
            if flags & (1 << i) == 0 {
                self.held &= !(3 << (2 * i));
            }
        }
    }

    pub(super) fn press(&mut self, event: &Value) -> Option<(u32, u32)> {
        let down = event["t"] == "k.kd";
        let code = event["code"].as_str()?;
        let mods = [
            "MetaLeft",
            "MetaRight",
            "ControlLeft",
            "ControlRight",
            "AltLeft",
            "AltRight",
            "ShiftLeft",
            "ShiftRight",
        ];
        if let Some(i) = mods.iter().position(|m| *m == code) {
            if down {
                self.held |= 1 << i;
            } else {
                self.crossing &= !(1 << (i / 2));
                self.held &= !(1 << i);
            }
            return None;
        }
        if code == "CapsLock" {
            if down && !self.caps_down {
                self.caps = !self.caps;
            }
            self.caps_down = down;
            return None;
        }
        if !down {
            return None;
        }
        let mut meta = 0;
        // Map Command and Ctrl to the edit shortcuts supported by InputService.
        // Do not let unsupported Alt / Win combinations type bare characters.
        if self.held & 0x30 != 0 || self.crossing & 4 != 0 {
            return None;
        }
        if self.held & 0x0f != 0 || self.crossing & 3 != 0 {
            meta |= CTRL;
        }
        if self.held & 0xc0 != 0 || self.crossing & 8 != 0 {
            meta |= SHIFT;
        }
        if self.caps {
            meta |= CAPS;
        }
        if code.starts_with("Numpad") {
            meta |= NUM;
        }
        let key = match code {
            "Enter" => 66,
            "NumpadEnter" => 160,
            "Escape" => 111,
            "Backspace" => 67,
            "Delete" => 112,
            "Tab" => 61,
            "Space" => 62,
            "Minus" => 69,
            "Equal" => 70,
            "BracketLeft" => 71,
            "BracketRight" => 72,
            "Backslash" | "IntlBackslash" => 73,
            "Semicolon" => 74,
            "Quote" => 75,
            "Backquote" => 68,
            "Comma" => 55,
            "Period" => 56,
            "Slash" => 76,
            "ArrowUp" => 19,
            "ArrowDown" => 20,
            "ArrowLeft" => 21,
            "ArrowRight" => 22,
            "Home" => 122,
            "End" => 123,
            "NumpadDivide" => 154,
            "NumpadMultiply" => 155,
            "NumpadSubtract" => 156,
            "NumpadAdd" => 157,
            "NumpadDecimal" => 158,
            "NumpadEqual" => 161,
            "MissionControl" => 187,
            _ => match code.as_bytes() {
                [b'K', b'e', b'y', key @ b'A'..=b'Z'] => {
                    let letter = match event["ch"].as_str().map(str::as_bytes) {
                        Some([ch]) if ch.is_ascii_alphabetic() => ch.to_ascii_uppercase(),
                        _ => *key,
                    };
                    29 + u32::from(letter - b'A')
                }
                [b'D', b'i', b'g', b'i', b't', n @ b'0'..=b'9'] => 7 + u32::from(*n - b'0'),
                [b'N', b'u', b'm', b'p', b'a', b'd', n @ b'0'..=b'9'] => 144 + u32::from(*n - b'0'),
                _ => return None,
            },
        };
        Some((key, meta))
    }
}
