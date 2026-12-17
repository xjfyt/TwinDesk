//! Physical DOM codes ordinarily type according to the destination layout.
//! Ctrl/Cmd shortcuts follow their letter across differing Latin layouts.
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Default)]
pub struct Keys {
    letters: HashMap<String, char>,
    held: HashMap<String, String>,
    shortcut: [bool; 4],
}

fn letter(value: &Value) -> Option<char> {
    let text = value.as_str()?;
    text.chars()
        .next()
        .filter(|c| text.len() == 1 && c.is_ascii_lowercase())
}

impl Keys {
    pub fn set_layout(&mut self, layout: &Value) {
        if let Some(entries) = layout.as_object() {
            self.letters = entries
                .iter()
                .filter_map(|(code, value)| Some((code.clone(), letter(value)?)))
                .collect();
        }
    }

    pub fn event(&mut self, m: &Value, incoming: bool, swap: bool) -> Option<Value> {
        let code = m["code"].as_str()?;
        if code.is_empty() || code.len() > 32 || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        let mut event = json!({"t":m["t"], "code":code});
        if !incoming {
            if let Some(ch) = self.letters.get(code) {
                event["ch"] = json!(ch);
            }
            return Some(event);
        }
        let down = m["t"] == "k.kd";
        let modifiers = ["ControlLeft", "ControlRight", "MetaLeft", "MetaRight"];
        if let Some(index) = modifiers.iter().position(|&key| key == code) {
            self.shortcut[index] = down;
            if swap {
                event["code"] = json!(modifiers[index ^ 2]);
            }
        } else if let Some(mapped) = self.held.get(code) {
            // Repeats and up must use the original mapping even if the
            // modifier has since been released.
            event["code"] = json!(mapped);
            if !down {
                self.held.remove(code);
            }
        } else if down
            && self.shortcut.contains(&true)
            && self.held.len() < 128
            && let Some(ch) = letter(&m["ch"])
            && self.letters.contains_key(code)
            && let Some((mapped, _)) = self.letters.iter().find(|(_, c)| **c == ch)
        {
            self.held.insert(code.to_owned(), mapped.clone());
            event["code"] = json!(mapped);
        }
        Some(event)
    }
}
