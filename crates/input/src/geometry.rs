use serde_json::{Value, json};
use twindesk_core::crossing::{Crossing, Display, Side};

#[derive(Clone, Copy)]
pub struct Layout {
    pub side: Side,
    pub along: i32,
}

impl Layout {
    pub fn reverse(self) -> Self {
        let side = match self.side {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
            Side::Top => Side::Bottom,
            Side::Bottom => Side::Top,
        };
        Self {
            side,
            along: self.along.saturating_neg(),
        }
    }

    pub fn from_wire(side: &Value, along: &Value) -> Option<Self> {
        let side = serde_json::from_value(side.clone()).ok()?;
        let along = along.as_i64().and_then(|n| n.try_into().ok()).unwrap_or(0);
        Some(Self { side, along })
    }
}

#[derive(Default)]
pub struct Monitors {
    local: Vec<Display>,
    remote: Vec<Display>,
    advertised: Value,
    // The driver's layout determines the return path. A remote message must
    // never overwrite the local preference for outbound crossings.
    pub incoming: Option<Layout>,
}

impl Monitors {
    pub fn clear_local(&mut self) {
        // The peer may stay enabled while our helper is stopped. Its last
        // display list remains valid until it announces a change.
        self.local.clear();
        self.advertised = Value::Null;
    }

    pub fn update_local(&mut self, displays: Value) -> Option<Value> {
        if self.advertised == displays {
            return None;
        }
        self.local = parse(&displays)?;
        self.advertised = displays;
        Some(json!({"t":"kvm.displays", "displays":self.advertised}))
    }

    pub fn update_remote(&mut self, displays: &Value) -> bool {
        let Some(next) = parse(displays) else {
            return false;
        };
        if next.len() == self.remote.len()
            && next
                .iter()
                .zip(&self.remote)
                .all(|(a, b)| (a.x, a.y, a.w, a.h) == (b.x, b.y, b.w, b.h))
        {
            return false;
        }
        self.remote = next;
        true
    }

    pub fn zones(&self, layout: Layout) -> Option<String> {
        Crossing::new(&self.local, &self.remote, layout.side, layout.along)
            .map(|crossing| crossing.helper_zones())
    }

    pub fn to_peer(&self, layout: Layout, offset: f64) -> f64 {
        Crossing::new(&self.local, &self.remote, layout.side, layout.along)
            .map_or(offset, |crossing| crossing.map_offset(offset))
    }

    pub fn land(&self, layout: Layout, offset: f64) -> f64 {
        // Already in our normalized coordinates. Project it onto the nearest
        // contact if monitors changed while the pointer was away.
        let reverse = layout.reverse();
        Crossing::new(&self.remote, &self.local, reverse.side, reverse.along)
            .map_or(offset, |back| back.map_offset(self.to_peer(layout, offset)))
    }
}

fn parse(list: &Value) -> Option<Vec<Display>> {
    let list = list.as_array()?;
    if list.len() > 32 {
        return None;
    }
    list.iter()
        .map(|item| {
            let display: Display = serde_json::from_value(item.clone()).ok()?;
            ((1..=131072).contains(&display.w) && (1..=131072).contains(&display.h))
                .then_some(display)
        })
        .collect()
}

// macshare-helper has no "displays" RPC. Use exactly the same coordinate
// system as its Screens.swift (Quartz points, excluding mirror followers).
#[cfg(target_os = "macos")]
pub fn local_displays() -> Option<Value> {
    use core_graphics::display::CGDisplay;
    let ids = CGDisplay::active_displays().ok()?;
    let mut displays = Vec::new();
    for id in ids {
        let display = CGDisplay::new(id);
        if display.mirrors_display() != 0 {
            continue;
        }
        let rect = display.bounds();
        displays.push(json!({
            "id":id.to_string(), "primary":display.is_main(),
            "x":rect.origin.x as i32, "y":rect.origin.y as i32,
            "w":rect.size.width as u32, "h":rect.size.height as u32
        }));
    }
    Some(Value::Array(displays))
}

// The C# helper both measures its edges and reports monitors in physical px.
pub fn helper_displays(list: &Value) -> Option<Value> {
    let displays = list.as_array()?;
    Some(Value::Array(
        displays
            .iter()
            .enumerate()
            .map(|(i, d)| {
                json!({
                    "id":i.to_string(), "x":d["x"], "y":d["y"],
                    "w":d.get("width").unwrap_or(&d["w"]),
                    "h":d.get("height").unwrap_or(&d["h"]),
                    "primary":d["x"] == 0 && d["y"] == 0
                })
            })
            .collect(),
    ))
}
