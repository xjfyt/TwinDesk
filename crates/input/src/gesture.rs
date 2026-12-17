//! 3.3.5 k.ge carries gesture semantics, never a native command or key list.
use super::keyboard::Keys;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const ZOOM_IDLE: Duration = Duration::from_millis(250);

fn discrete(name: &str) -> bool {
    matches!(
        name,
        "smartZoom"
            | "back"
            | "forward"
            | "overview"
            | "appWindows"
            | "desktop"
            | "spaceLeft"
            | "spaceRight"
            | "launcher"
    )
}

pub(super) fn checked(m: &Value) -> Option<Value> {
    let g = m["g"].as_str()?;
    let mut event = json!({"t":"k.ge"});
    if discrete(g) {
        event["g"] = json!(g);
        return Some(event);
    }
    if !matches!(g, "dock" | "zoom" | "rotate") {
        return None;
    }
    let phase = match m.get("phase") {
        None if g == "zoom" => "change",
        Some(p) => match p.as_str()? {
            p @ ("begin" | "change" | "end" | "cancel") => p,
            _ => return None,
        },
        _ => return None,
    };
    let number = |key: &str| match m.get(key) {
        None => Some(0.),
        Some(v) => v.as_f64().filter(|n| n.abs() <= 65536.),
    };
    event["g"] = json!(g);
    event["phase"] = json!(phase);
    event["v"] = json!(number("v")?);
    if g == "dock" {
        let motion = m["motion"].as_u64().filter(|n| (1..=4).contains(n))?;
        event["motion"] = json!(motion);
        event["exit"] = json!(number("exit")?);
        if phase == "end"
            && let Some(mean) = m["mean"].as_str().filter(|s| discrete(s))
        {
            event["mean"] = json!(mean);
        }
    }
    Some(event)
}

#[derive(Default)]
pub(super) struct Gestures {
    zoom_end: Option<Instant>,
    zoom_steps: f64,
    dock: Option<u64>,
}

fn zoom(phase: &str, v: f64) -> Value {
    json!({"cmd":"gesture", "kind":"zoom", "phase":phase, "v":v})
}

fn dock(phase: &str, motion: u64, v: f64, exit: f64) -> Value {
    json!({"cmd":"gesture", "kind":"dock", "phase":phase, "motion":motion, "v":v, "exit":exit})
}

fn key(down: bool, code: &str) -> Value {
    json!({"cmd":"inject", "ev":{"t":if down {"k.kd"} else {"k.ku"}, "code":code}})
}

impl Gestures {
    pub fn deadline(&self) -> Option<Instant> {
        self.zoom_end
    }

    pub fn expire(&mut self, now: Instant) -> Option<Value> {
        if self.zoom_end.is_some_and(|end| now >= end) {
            self.zoom_end = None;
            return Some(zoom("end", 0.));
        }
        None
    }

    pub fn cancel(self) -> Vec<Value> {
        let mut commands = Vec::new();
        if self.zoom_end.is_some() {
            commands.push(zoom("cancel", 0.));
        }
        if let Some(motion) = self.dock {
            commands.push(dock("cancel", motion, 0., 0.));
        }
        commands
    }

    pub fn handle(&mut self, event: &Value, keys: &Keys, now: Instant) -> Vec<Value> {
        self.translate(event, keys.busy(), now, cfg!(target_os = "macos"))
    }

    fn translate(&mut self, event: &Value, held: bool, now: Instant, mac: bool) -> Vec<Value> {
        let mut g = event["g"].as_str().unwrap_or_default();
        let phase = event["phase"].as_str().unwrap_or_default();
        let v = event["v"].as_f64().unwrap_or_default();
        if g == "dock" {
            if mac {
                let motion = event["motion"].as_u64().unwrap_or_default().min(3);
                self.dock = (!matches!(phase, "end" | "cancel")).then_some(motion);
                return vec![dock(
                    phase,
                    motion,
                    v,
                    event["exit"].as_f64().unwrap_or_default(),
                )];
            }
            if phase != "end" {
                return vec![];
            }
            g = event["mean"].as_str().unwrap_or_default();
        }
        if g == "zoom" && mac {
            let mut commands = Vec::new();
            if phase == "cancel" {
                if self.zoom_end.take().is_some() {
                    commands.push(zoom("cancel", 0.));
                }
                return commands;
            }
            if self.zoom_end.is_none() || phase == "begin" {
                commands.push(zoom("begin", 0.));
            }
            if phase != "begin" {
                commands.push(zoom("change", v.clamp(-10., 10.)));
            }
            if phase == "end" {
                self.zoom_end = None;
                commands.push(zoom("end", 0.));
            } else {
                self.zoom_end = Some(now + ZOOM_IDLE);
            }
            return commands;
        }
        // Never let a synthesized chord release somebody else's modifier
        // or combine it with a key that's still down.
        if held {
            self.zoom_steps = 0.;
            return vec![];
        }
        if g == "zoom" {
            if matches!(phase, "begin" | "cancel") {
                self.zoom_steps = 0.;
            }
            if phase == "cancel" {
                return vec![];
            }
            self.zoom_steps += v.clamp(-10., 10.);
            let steps = (self.zoom_steps / 0.15).trunc() as i32;
            self.zoom_steps -= f64::from(steps) * 0.15;
            if steps == 0 {
                return vec![];
            }
            return vec![
                key(true, "ControlLeft"),
                json!({"cmd":"inject","ev":{"t":"k.wh","mode":"line","dx":0,"dy":-steps}}),
                key(false, "ControlLeft"),
            ];
        }
        if !mac && matches!(g, "back" | "forward") {
            let button = if g == "back" { 3 } else { 4 };
            return ["k.md", "k.mu"]
                .map(|t| json!({"cmd":"inject","ev":{"t":t,"b":button}}))
                .into();
        }
        // Destination-native shortcuts, independent of Ctrl/Cmd swapping.
        let codes: &[&str] = match (mac, g) {
            (true, "smartZoom") => &["MetaLeft", "Digit0"],
            (true, "back") => &["MetaLeft", "BracketLeft"],
            (true, "forward") => &["MetaLeft", "BracketRight"],
            (true, "overview") => &["ControlLeft", "ArrowUp"],
            (true, "appWindows") => &["ControlLeft", "ArrowDown"],
            (true, "desktop") => &["F11"],
            (true, "spaceLeft") => &["ControlLeft", "ArrowLeft"],
            (true, "spaceRight") => &["ControlLeft", "ArrowRight"],
            (true, "launcher") => &["MetaLeft", "Space"],
            (false, "smartZoom") => &["ControlLeft", "Digit0"],
            (false, "overview") => &["MetaLeft", "Tab"],
            (false, "appWindows" | "desktop") => &["MetaLeft", "KeyD"],
            (false, "spaceLeft") => &["ControlLeft", "MetaLeft", "ArrowLeft"],
            (false, "spaceRight") => &["ControlLeft", "MetaLeft", "ArrowRight"],
            (false, "launcher") => &["MetaLeft"],
            _ => return vec![], // rotate has no system-wide binding
        };
        codes
            .iter()
            .map(|code| key(true, code))
            .chain(codes.iter().rev().map(|code| key(false, code)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_is_native_on_mac_and_one_balanced_shortcut_on_windows() {
        let mut g = Gestures::default();
        let now = Instant::now();
        let mut event = json!({"g":"dock","phase":"change","motion":4,"v":0.2,
            "mean":"spaceRight","cmd":"type","text":"ignored"});
        let change = checked(&event).unwrap();
        assert!(change.get("cmd").is_none() && change.get("mean").is_none());
        assert!(g.translate(&change, false, now, false).is_empty());
        assert_eq!(
            g.translate(&change, false, now, true),
            [dock("change", 3, 0.2, 0.)]
        );
        event["phase"] = json!("end");
        let end = checked(&event).unwrap();
        assert!(g.translate(&end, true, now, false).is_empty());
        let chord = g.translate(&end, false, now, false);
        assert_eq!(
            chord,
            [
                key(true, "ControlLeft"),
                key(true, "MetaLeft"),
                key(true, "ArrowRight"),
                key(false, "ArrowRight"),
                key(false, "MetaLeft"),
                key(false, "ControlLeft")
            ]
        );
        assert_eq!(g.cancel(), [dock("cancel", 3, 0., 0.)]);
        assert!(checked(&json!({"g":"dock","phase":"begin","motion":9})).is_none());
        assert!(checked(&json!({"g":"inject","code":"Space"})).is_none());
    }

    #[test]
    fn unphased_zoom_times_out_and_windows_accumulates_partial_notches() {
        let now = Instant::now();
        let step = checked(&json!({"g":"zoom","v":0.08})).unwrap();
        let mut mac = Gestures::default();
        assert_eq!(
            mac.translate(&step, false, now, true),
            [zoom("begin", 0.), zoom("change", 0.08)]
        );
        assert!(mac.expire(now).is_none());
        assert_eq!(mac.expire(now + ZOOM_IDLE), Some(zoom("end", 0.)));
        assert!(mac.cancel().is_empty());
        let mut win = Gestures::default();
        assert!(win.translate(&step, false, now, false).is_empty());
        let commands = win.translate(&step, false, now, false);
        assert_eq!(
            commands[1]["ev"],
            json!({"t":"k.wh","mode":"line","dx":0,"dy":-1})
        );
        assert_eq!(commands[2], key(false, "ControlLeft"));
    }
}
