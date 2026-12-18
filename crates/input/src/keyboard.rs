//! 3.3.5 sends physical DOM codes. Shortcuts also carry their Latin letter,
//! typing keys may carry the source IM language or one non-Latin key's text.
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const MODS: [&str; 8] = [
    "ControlLeft",
    "ControlRight",
    "MetaLeft",
    "MetaRight",
    "AltLeft",
    "AltRight",
    "ShiftLeft",
    "ShiftRight",
];

pub(super) fn switch_key(code: &str) -> bool {
    MODS.contains(&code) || matches!(code, "Fn" | "Space" | "CapsLock")
}

fn valid_code(code: &str) -> bool {
    !code.is_empty() && code.len() <= 32 && code.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn language(value: &Value) -> Option<&str> {
    let lang = value.as_str()?;
    let (base, suffix) = lang
        .split_once('-')
        .map_or((lang, None), |(a, b)| (a, Some(b)));
    ((2..=3).contains(&base.len())
        && base.bytes().all(|b| b.is_ascii_lowercase())
        && suffix.is_none_or(|s| {
            (2..=8).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
        }))
    .then_some(lang)
}

fn letter(s: &str) -> bool {
    s.len() == 1 && s.as_bytes()[0].is_ascii_lowercase()
}

fn printable(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.chars().count() <= 8 && !s.chars().any(char::is_control)
}

// Layouts come only from the local helper. Keep accented Latin keys in
// their physical place, but send punctuation too on non-Latin layouts.
fn other_alphabet(text: &str) -> bool {
    text.chars().any(|c| match c {
        '\0'..='\u{024f}'
        | '\u{1e00}'..='\u{1eff}'
        | '\u{2c60}'..='\u{2c7f}'
        | '\u{a720}'..='\u{a7ff}'
        | '\u{ab30}'..='\u{ab6f}'
        | '\u{ff21}'..='\u{ff5a}' => false,
        _ => c.is_alphabetic(),
    })
}

type Map = BTreeMap<String, String>;

fn layout(value: &Value) -> Map {
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(code, ch)| {
            let ch = ch.as_str()?;
            (valid_code(code) && printable(ch)).then(|| (code.clone(), ch.to_owned()))
        })
        .collect()
}

#[derive(Default)]
pub(super) struct Keys {
    pub input_source: bool,
    /// Indices in MODS, one-based. Zero keeps the normal cross-OS mapping.
    pub modifier_map: [u8; 8],
    plain: Map,
    shifted: Map,
    by_letter: Map,
    foreign: bool,
    can_type: bool,
    can_select: bool,
    source: Option<String>,
    selected: Option<String>,
    modifiers: [bool; 8],
    // Pin even unchanged mappings on key-down. A repeat after a layout or
    // modifier change must not leave the original key depressed. None = text.
    held: BTreeMap<String, Option<String>>,
}

impl Keys {
    pub fn set_layout(&mut self, reply: &Value) {
        self.plain = layout(&reply["layout"]);
        self.shifted = layout(&reply["shift"]);
        self.can_type = reply["type"] == true;
        self.can_select = reply["selectInput"] == true;
        self.source = language(&reply["im"]).map(str::to_owned);
        self.foreign = self
            .plain
            .iter()
            .any(|(code, ch)| code.starts_with("Key") && other_alphabet(ch));
        self.by_letter.clear();
        for (code, ch) in &self.plain {
            if letter(ch)
                && (!self.by_letter.contains_key(ch)
                    || *code == format!("Key{}", ch.to_ascii_uppercase()))
            {
                self.by_letter.insert(ch.clone(), code.clone());
            }
        }
    }

    fn text(&self, code: &str, plain: &str) -> String {
        if self.modifiers[6..].contains(&true) {
            self.shifted
                .get(code)
                .cloned()
                .unwrap_or_else(|| plain.to_uppercase())
        } else {
            plain.to_owned()
        }
    }

    fn shortcut(&self) -> bool {
        self.modifiers[..6].contains(&true)
    }

    pub fn ctrl_shift(&self) -> bool {
        self.modifiers[..2].contains(&true)
            && !self.modifiers[2..6].contains(&true)
            && self.modifiers[6..].contains(&true)
    }

    pub fn modifiers_up(&self) -> bool {
        !self.modifiers.contains(&true)
    }

    pub fn busy(&self) -> bool {
        !self.held.is_empty()
    }

    pub fn checked(&mut self, m: &Value, sending: bool) -> Option<Value> {
        let code = m["code"].as_str().filter(|s| valid_code(s))?;
        let down = m["t"] == "k.kd";
        let mut event = json!({"t":m["t"], "code":code});
        if sending {
            if let Some(i) = MODS.iter().position(|&k| k == code) {
                self.modifiers[i] = down;
            }
            if let Some(ch) = self.plain.get(code) {
                if self.input_source
                    && down
                    && let Some(lang) = &self.source
                {
                    event["im"] = json!(lang);
                }
                if letter(ch) {
                    event["ch"] = json!(ch);
                } else if self.input_source
                    && down
                    && !self.shortcut()
                    && (self.foreign || other_alphabet(ch))
                {
                    let text = self.text(code, ch);
                    if printable(&text) {
                        event["tx"] = json!(text);
                    }
                }
            }
        } else if down {
            if let Some(ch) = m["ch"].as_str().filter(|s| letter(s)) {
                event["ch"] = json!(ch);
            }
            if self.input_source {
                if let Some(lang) = language(&m["im"]) {
                    event["im"] = json!(lang);
                }
                if let Some(text) = m["tx"].as_str().filter(|s| printable(s)) {
                    event["tx"] = json!(text);
                }
            }
        }
        Some(event)
    }

    // Called only on delivery, after drag arming and any preceding moves.
    // The ordered helper pipe selects the IM before the composing keystroke.
    pub fn receive(&mut self, event: &Value, swap: bool) -> Result<Vec<Value>> {
        let code = event["code"].as_str().expect("checked key");
        let down = event["t"] == "k.kd";
        let modifier = MODS.iter().position(|&k| k == code);
        let physical = modifier.map_or(code, |i| {
            let target = usize::from(self.modifier_map[i]);
            if (1..=MODS.len()).contains(&target) {
                MODS[target - 1]
            } else if swap && i < 4 {
                MODS[i ^ 2]
            } else {
                code
            }
        });
        let mut commands = Vec::with_capacity(2);
        let plain = self.plain.get(code);
        let typing = self.input_source && down && !self.shortcut() && plain.is_some();
        if typing && self.can_select {
            let lang = language(&event["im"]);
            if lang != self.selected.as_deref() {
                commands.push(match lang {
                    Some(lang) => json!({"cmd":"selectInput", "lang":lang}),
                    None => json!({"cmd":"selectInput", "restore":true}),
                });
                self.selected = lang.map(str::to_owned);
            }
        }
        let text = event["tx"].as_str().filter(|_| typing && self.can_type);
        let mapped = if !down {
            self.held
                .remove(code)
                .unwrap_or_else(|| Some(physical.to_owned()))
        } else if let Some(held) = self.held.get(code) {
            held.clone()
        } else {
            ensure!(self.held.len() < 128, "同时按下的按键过多");
            let mapped = if let (Some(tx), Some(ch)) = (text, plain)
                && self.text(code, ch) != tx
            {
                None
            } else if self.modifiers[..4].contains(&true)
                && plain.is_some()
                && let Some(target) = event["ch"].as_str().and_then(|ch| self.by_letter.get(ch))
            {
                Some(target.clone())
            } else {
                Some(physical.to_owned())
            };
            self.held.insert(code.to_owned(), mapped.clone());
            mapped
        };
        if let Some(code) = mapped {
            if let Some(i) = MODS.iter().position(|&k| k == code) {
                // Several source keys can map to the same modifier. Release
                // only when the last physical key targeting it comes up.
                if !down && self.held.values().any(|held| held.as_ref() == Some(&code)) {
                    return Ok(commands);
                }
                if self.modifiers[i] == down {
                    return Ok(commands);
                }
                self.modifiers[i] = down;
            }
            commands.push(json!({"cmd":"inject", "ev":{"t":event["t"], "code":code}}));
        } else if let Some(text) = text {
            commands.push(json!({"cmd":"type", "text":text}));
        }
        Ok(commands)
    }

    pub fn restore(self) -> Option<Value> {
        self.selected
            .map(|_| json!({"cmd":"selectInput", "restore":true}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deliver(keys: &mut Keys, wire: Value) -> Vec<Value> {
        let event = keys.checked(&wire, false).unwrap();
        keys.receive(&event, true).unwrap()
    }

    #[test]
    fn explicit_mapping_wins_over_swap_and_shared_targets_release_once() {
        let mut k = Keys::default();
        k.modifier_map[0] = 5; // left Ctrl -> left Alt, not Meta
        let press = |code| json!({"t":"k.kd","code":code});
        let release = |code| json!({"t":"k.ku","code":code});
        assert_eq!(
            deliver(&mut k, press("ControlLeft"))[0]["ev"],
            press("AltLeft")
        );
        assert!(deliver(&mut k, press("AltLeft")).is_empty());
        assert!(deliver(&mut k, release("ControlLeft")).is_empty());
        assert!(k.shortcut());
        assert_eq!(
            deliver(&mut k, release("AltLeft"))[0]["ev"],
            release("AltLeft")
        );
        assert!(!k.shortcut());
        k.modifier_map[1] = u8::MAX;
        assert_eq!(
            deliver(&mut k, press("ControlRight"))[0]["ev"],
            press("MetaRight")
        );
    }

    #[test]
    fn shortcuts_pin_repeats_and_release_across_modifier_and_layout_changes() {
        let mut k = Keys::default();
        k.set_layout(&json!({"layout":{"KeyY":"y","KeyZ":"z","BracketLeft":"z"}}));
        let cmd = deliver(&mut k, json!({"t":"k.kd","code":"MetaRight"}));
        assert_eq!(cmd[0]["ev"]["code"], "ControlRight");
        let down = json!({"t":"k.kd","code":"KeyY","ch":"z"});
        assert_eq!(deliver(&mut k, down.clone())[0]["ev"]["code"], "KeyZ");
        deliver(&mut k, json!({"t":"k.ku","code":"MetaRight"}));
        k.set_layout(&json!({"layout":{"KeyY":"z","KeyZ":"y"}}));
        assert_eq!(deliver(&mut k, down.clone())[0]["ev"]["code"], "KeyZ");
        let up = json!({"t":"k.ku","code":"KeyY"});
        assert_eq!(deliver(&mut k, up)[0]["ev"]["code"], "KeyZ");
        assert!(!k.busy());
        assert_eq!(deliver(&mut k, down)[0]["ev"]["code"], "KeyY");
    }

    #[test]
    fn im_selects_in_order_only_when_authorized_and_restores_on_handoff() {
        let mut k = Keys::default();
        k.set_layout(&json!({"layout":{"KeyA":"a"},"im":"zh-Hans","selectInput":true,"type":true}));
        let down = json!({"t":"k.kd","code":"KeyA"});
        let up = json!({"t":"k.ku","code":"KeyA"});
        let tagged = json!({"t":"k.kd","code":"KeyA","im":"zh-Hans","ch":"a"});
        assert!(k.checked(&down, true).unwrap().get("im").is_none());
        assert_eq!(
            deliver(&mut k, tagged.clone()),
            [json!({"cmd":"inject","ev":down})]
        );
        deliver(&mut k, up.clone());
        k.input_source = true;
        assert_eq!(k.checked(&down, true).unwrap(), tagged);
        assert!(k.checked(&up, true).unwrap().get("im").is_none());
        assert_eq!(
            deliver(&mut k, tagged.clone()),
            [
                json!({"cmd":"selectInput","lang":"zh-Hans"}),
                json!({"cmd":"inject","ev":down})
            ]
        );
        assert_eq!(deliver(&mut k, tagged.clone()).len(), 1);
        deliver(&mut k, up.clone());
        deliver(&mut k, json!({"t":"k.kd","code":"ControlLeft"}));
        assert_eq!(deliver(&mut k, down.clone()).len(), 1);
        deliver(&mut k, up.clone());
        deliver(&mut k, json!({"t":"k.ku","code":"ControlLeft"}));
        let restore = json!({"cmd":"selectInput","restore":true});
        assert_eq!(deliver(&mut k, down)[0], restore);
        deliver(&mut k, up);
        deliver(&mut k, tagged);
        assert_eq!(k.restore(), Some(restore));
    }

    #[test]
    fn shift_text_repeats_without_extra_key_up_or_helper_metadata() {
        let mut src = Keys {
            input_source: true,
            ..Keys::default()
        };
        src.set_layout(&json!({"layout":{"KeyU":"ක","Digit1":"1"},"shift":{"KeyU":"ඛ"}}));
        src.checked(&json!({"t":"k.kd","code":"ShiftLeft"}), true);
        let tagged = src
            .checked(&json!({"t":"k.kd","code":"KeyU"}), true)
            .unwrap();
        assert_eq!(tagged["tx"], "ඛ");
        let mut dst = Keys {
            input_source: true,
            ..Keys::default()
        };
        dst.set_layout(&json!({"layout":{"KeyU":"u"},"type":true,"selectInput":true}));
        for _ in 0..2 {
            assert_eq!(
                deliver(&mut dst, tagged.clone()),
                [json!({"cmd":"type","text":"ඛ"})]
            );
        }
        assert!(deliver(&mut dst, json!({"t":"k.ku","code":"KeyU"})).is_empty());
        let bad = json!({"t":"k.kd","code":"KeyU","tx":"bad\n","im":"en-123456789","cmd":"type","text":"other"});
        assert_eq!(
            deliver(&mut dst, bad),
            [json!({"cmd":"inject","ev":{"t":"k.kd","code":"KeyU"}})]
        );
    }
}
