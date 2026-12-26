//! Android is authoritative for its own Accessibility and shared-input
//! switches. A local desktop grant is still required to create a route.
use serde_json::Value;

#[derive(Default)]
pub(super) struct Policy {
    accessibility: Option<bool>,
    adb: bool,
    negotiated: bool,
    complete: bool,
    cursor: Option<bool>,
    linked: Option<bool>,
    keyboard: Option<bool>,
    speed: Option<f64>,
    reverse: bool,
}

impl Policy {
    // Older Android builds only advertise Accessibility and the selected
    // input method. Never revert to their fallback after negotiating switches.
    pub fn input(&mut self, m: &Value) -> bool {
        self.accessibility = Some(m["on"] == true);
        self.adb = !matches!(m["via"].as_str(), Some("auto" | "phone") | None);
        if m["tabletPolicy"] != true {
            return false;
        }
        self.negotiated = true;
        self.cursor = m["cursor"].as_bool();
        self.linked = m["linked"].as_bool();
        self.keyboard = m["keyboard"].as_bool();
        self.speed = speed(&m["speed"]);
        self.reverse = m["reverseScroll"] == true;
        self.complete = self.cursor.is_some() && self.linked.is_some() && self.keyboard.is_some();
        !self.complete
    }

    // Only changes to the tablet's own receiver can affect this policy.
    pub fn change(&mut self, m: &Value) -> bool {
        match m["t"].as_str() {
            Some("kvm.link") if m["on"].is_boolean() => self.linked = m["on"].as_bool(),
            Some("pair.sync")
                if m["feature"] == "cursor" && m["dir"] == "in" && m["on"].is_boolean() =>
            {
                self.cursor = m["on"].as_bool()
            }
            Some("pair.sync") if m["key"] == "keyboard" && m["value"].is_boolean() => {
                self.keyboard = m["value"].as_bool();
            }
            Some("pair.sync") if m["key"] == "speed" => {
                if let Some(speed) = speed(&m["value"]) {
                    self.speed = Some(speed);
                }
            }
            Some("pair.sync") if m["key"] == "reverseScroll" && m["value"].is_boolean() => {
                self.reverse = m["value"] == true;
            }
            _ => return false,
        }
        true
    }

    pub fn reason(&self, screen: bool) -> &'static str {
        if self.accessibility.is_none() || self.negotiated && !self.complete {
            "waiting"
        } else if self.adb {
            "adb"
        } else if self.accessibility != Some(true) {
            "accessibility"
        } else if self.cursor == Some(false) || self.linked == Some(false) {
            "paused"
        } else if !screen {
            "display"
        } else {
            "ready"
        }
    }

    pub fn keyboard(&self) -> bool {
        self.keyboard != Some(false)
    }

    // Legacy tablets can receive keys without advertising a keyboard switch.
    pub fn keyboard_reported(&self) -> bool {
        self.keyboard.is_some()
    }

    pub fn speed(&self) -> f64 {
        self.speed.unwrap_or(1.)
    }

    pub fn scroll_sign(&self) -> f64 {
        if self.reverse { -1. } else { 1. }
    }
}

fn speed(value: &Value) -> Option<f64> {
    value.as_f64().filter(|v| (0.25..=4.).contains(v))
}
