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
    pub(super) local: Vec<Display>,
    pub(super) remote: Vec<Display>,
    advertised: Value,
    // The driver's layout determines the return path. A remote message must
    // never overwrite the local preference for outbound crossings.
    pub incoming: Option<Layout>,
}

impl Monitors {
    /// Helpers use different identifiers. Never accept native coordinates,
    /// display IDs or a placement deadline from the network.
    pub fn portal(&self, index: usize, side: Side, margin: u8) -> Option<Value> {
        let screen = self.local.get(index)?;
        if screen.w < 5 || screen.h < 5 {
            return None;
        }
        let id = self.advertised[index]["id"].as_str()?;
        let center = |x: bool| {
            let axis = |d: &Display| {
                if x {
                    (f64::from(d.x), f64::from(d.w))
                } else {
                    (f64::from(d.y), f64::from(d.h))
                }
            };
            let (origin, length) = axis(screen);
            let (lo, hi) = self
                .local
                .iter()
                .map(axis)
                .fold((origin, origin + length), |(lo, hi), (p, len)| {
                    (lo.min(p), hi.max(p + len))
                });
            (origin + length / 2.0 - lo) / (hi - lo)
        };
        let from = f64::from(margin.min(20)) / 100.0;
        Some(
            json!({"side":side, "display":id, "cx":center(true), "cy":center(false), "from":from, "to":1.0-from}),
        )
    }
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

    pub fn update_remote(&mut self, displays: &Value) -> Option<bool> {
        let next = parse(displays)?;
        if next.len() == self.remote.len()
            && next
                .iter()
                .zip(&self.remote)
                .all(|(a, b)| (a.x, a.y, a.w, a.h) == (b.x, b.y, b.w, b.h))
        {
            return Some(false);
        }
        self.remote = next;
        Some(true)
    }

    pub fn zones(&self, layout: Layout) -> Option<String> {
        Crossing::new(&self.local, &self.remote, layout.side, layout.along)
            .map(|crossing| crossing.helper_zones())
    }

    // Trim the two outer corners of the desktop, not every monitor seam.
    // Keep the full contacts for landing and for returning home.
    pub fn outbound(&self, layout: Layout, corners: u8) -> Option<String> {
        let zones = self.zones(layout);
        if corners == 0 {
            return zones;
        }
        let margin = f64::from(corners) / 100.;
        let trimmed = zones
            .as_deref()
            .unwrap_or("0-1")
            .split(',')
            .filter_map(|zone| {
                let (lo, hi) = zone.split_once('-')?;
                let lo = lo.parse::<f64>().ok()?.max(margin);
                let hi = hi.parse::<f64>().ok()?.min(1. - margin);
                (lo < hi).then(|| format!("{lo:.4}-{hi:.4}"))
            })
            .collect::<Vec<_>>();
        Some(if trimmed.is_empty() {
            "none".into()
        } else {
            trimmed.join(",")
        })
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

#[test]
fn corners_intersect_contacts_but_leave_the_way_back_open() {
    let mut m = Monitors::default();
    let mut layout = Layout {
        side: Side::Top,
        along: 0,
    };
    assert_eq!(m.outbound(layout, 5).as_deref(), Some("0.0500-0.9500"));
    m.update_local(json!([{"x":0,"y":0,"w":1000,"h":600}]));
    m.update_remote(&json!([{"x":0,"y":0,"w":100,"h":600}]));
    assert_eq!(m.outbound(layout, 5).as_deref(), Some("0.0500-0.1000"));
    assert_eq!(m.zones(layout).as_deref(), Some("0.0000-0.1000"));
    layout.along = 960;
    assert_eq!(m.outbound(layout, 5).as_deref(), Some("none"));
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
