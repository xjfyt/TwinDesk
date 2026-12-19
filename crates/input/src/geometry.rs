use serde_json::{Value, json};
use twindesk_core::crossing::{Crossing, Display, Side};

// Wayland's helper cannot query the compositor. Keep a single local copy
// across worker handoffs. The X11 helper uses its own XRandR measurements.
static WAYLAND: std::sync::Mutex<Option<(String, Value)>> = std::sync::Mutex::new(None);

pub fn publish_wayland_displays(screens: Vec<Display>) {
    let backend = std::env::var("MACSHARE_HELPER_BACKEND").unwrap_or_default();
    if cfg!(target_os = "linux")
        && (backend == "uinput"
            || (backend != "x11" && std::env::var("XDG_SESSION_TYPE").as_deref() == Ok("wayland")))
        && let Some(next) = wayland_layout(screens)
    {
        *WAYLAND.lock().unwrap() = Some(next);
    }
}

pub(super) fn changed_wayland(previous: &Value) -> Option<(String, Value)> {
    WAYLAND
        .lock()
        .unwrap()
        .as_ref()
        .filter(|(_, d)| d != previous)
        .cloned()
}

fn wayland_layout(mut screens: Vec<Display>) -> Option<(String, Value)> {
    // The pinned screens.c has a fixed sixteen-monitor table. Do not
    // publish incomplete or transient zero-sized geometry during hotplug.
    if !(1..=16).contains(&screens.len())
        || screens.iter().any(|s| {
            !(1..=131072).contains(&s.w)
                || !(1..=131072).contains(&s.h)
                || s.x.unsigned_abs() > 2_097_152
                || s.y.unsigned_abs() > 2_097_152
        })
    {
        return None;
    }
    screens.sort_unstable_by_key(|d| (d.x, d.y, d.w, d.h));
    screens.dedup_by_key(|d| (d.x, d.y, d.w, d.h));
    // GPUI's Wayland platform has no primary-display designation.
    let main = screens
        .iter()
        .position(|d| d.x == 0 && d.y == 0)
        .unwrap_or(0);
    let mut parts = Vec::with_capacity(screens.len());
    let mut advertised = Vec::with_capacity(screens.len());
    for (idx, d) in screens.iter().enumerate() {
        let primary = idx == main;
        parts.push(format!(
            "{},{},{},{},{}",
            d.x,
            d.y,
            d.w,
            d.h,
            u8::from(primary)
        ));
        advertised
            .push(json!({"x":d.x,"y":d.y,"w":d.w,"h":d.h,"id":idx.to_string(),"primary":primary}));
    }
    Some((parts.join(";"), Value::Array(advertised)))
}

#[test]
fn wayland_layout_is_stable_bounded_and_uses_logical_origins() {
    let left = Display {
        x: -1280,
        y: -60,
        w: 1280,
        h: 720,
    };
    let main = Display {
        x: 0,
        y: 0,
        w: 2560,
        h: 1440,
    };
    let (list, advertised) = wayland_layout(vec![main, left, main]).unwrap();
    assert_eq!(list, "-1280,-60,1280,720,0;0,0,2560,1440,1");
    assert_eq!(advertised[1]["primary"], true);
    assert_eq!(wayland_layout(vec![left, main]).unwrap().1, advertised);
    assert!(wayland_layout(vec![left; 17]).is_none());
    assert!(wayland_layout(vec![Display { w: 0, ..main }]).is_none());
}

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
    pub(super) advertised: Value,
    // The driver's layout determines the return path. A remote message must
    // never overwrite the local preference for outbound crossings.
    pub incoming: Option<Layout>,
}

/// A half-open stretch of one display, plus its position on the desktop.
#[derive(Debug)]
pub(super) struct OuterSpan {
    pub index: usize,
    pub from: f64,
    pub to: f64,
    origin: f64,
    scale: f64,
}

impl OuterSpan {
    pub fn desktop_offset(&self, offset: f64) -> Option<f64> {
        // Native portal events round monitor-relative coordinates to 6 places.
        (offset >= self.from - 0.0000005 && (offset < self.to || self.to == 1.0 && offset == 1.0))
            .then(|| (self.origin + self.scale * offset).clamp(0., 1.))
    }
}

// Project onto the axis running along the edge. Larger depth faces outward.
fn project(d: &Display, side: Side) -> (i64, i64, i64) {
    let (x, y, w, h) = (
        i64::from(d.x),
        i64::from(d.y),
        i64::from(d.w),
        i64::from(d.h),
    );
    match side {
        Side::Left => (y, y + h, -x),
        Side::Right => (y, y + h, x + w),
        Side::Top => (x, x + w, -y),
        Side::Bottom => (x, x + w, y + h),
    }
}

fn parse_zone(zone: &str) -> Option<(f64, f64)> {
    let (lo, hi) = zone.split_once('-')?;
    Some((lo.parse().ok()?, hi.parse().ok()?))
}

impl Monitors {
    /// At most 2n-1 runs for n <= 32 displays. Keep only the furthest
    /// display in each strip, even if there is a gap before the next one.
    pub(super) fn outer_spans(&self, side: Side, corners: u8, split: bool) -> Vec<OuterSpan> {
        let screens: Vec<_> = self.local.iter().map(|d| project(d, side)).collect();
        let mut cuts: Vec<_> = screens.iter().flat_map(|&(a, b, _)| [a, b]).collect();
        cuts.sort_unstable();
        cuts.dedup();
        if cuts.len() < 2 {
            return Vec::new();
        }
        let lo = cuts[0];
        let total = (cuts[cuts.len() - 1] - lo) as f64;
        let margin = total * f64::from(corners.min(20)) / 100.;
        // Split the entire desktop before projecting onto each monitor. A
        // seam or gap need not line up with the middle of any one screen.
        let lower = if split { total / 2. } else { margin };
        let mut spans: Vec<OuterSpan> = Vec::new();
        for pair in cuts.windows(2) {
            let Some((index, &(start, end, _))) = screens
                .iter()
                .enumerate()
                .filter(|(_, (a, b, _))| *a <= pair[0] && *b >= pair[1])
                .max_by_key(|(_, (_, _, depth))| *depth)
            else {
                continue;
            };
            let width = (end - start) as f64;
            let base = (start - lo) as f64;
            let from = (((pair[0] - lo) as f64).max(lower) - base) / width;
            let to = (((pair[1] - lo) as f64).min(total - margin) - base) / width;
            if from >= to {
                continue;
            }
            if let Some(last) = spans.last_mut()
                && last.index == index
                && last.to == from
            {
                last.to = to;
            } else {
                spans.push(OuterSpan {
                    index,
                    from,
                    to,
                    origin: base / total,
                    scale: width / total,
                });
            }
        }
        spans
    }

    /// Align the touched position proportionally on the other desktop. The
    /// route retains the shift for its return, leaving user settings unchanged.
    pub(super) fn visit_shift(&self, side: Side, offset: f64) -> i32 {
        let extent = |screens: &[Display]| {
            let (a, b) = screens
                .iter()
                .map(|d| project(d, side))
                .map(|(a, b, _)| (a, b))
                .reduce(|(a, b), (c, d)| (a.min(c), b.max(d)))?;
            Some(b - a)
        };
        match (extent(&self.local), extent(&self.remote)) {
            (Some(a), Some(b)) => ((a - b) as f64 * offset).round() as i32,
            _ => 0,
        }
    }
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
    pub fn outbound(&self, layout: Layout, corners: u8, split: bool) -> Option<String> {
        let zones = self.zones(layout);
        if corners == 0 && !split {
            return zones;
        }
        let margin = f64::from(corners) / 100.;
        let upper = if split { 0.5 } else { 1. - margin };
        let trimmed = zones
            .as_deref()
            .unwrap_or("0-1")
            .split(',')
            .filter_map(parse_zone)
            .filter_map(|(lo, hi)| {
                let lo = lo.max(margin);
                let hi = hi.min(upper);
                (lo < hi).then(|| format!("{lo:.4}-{hi:.4}"))
            })
            .collect::<Vec<_>>();
        Some(if trimmed.is_empty() {
            "none".into()
        } else {
            trimmed.join(",")
        })
    }

    pub(super) fn accepts_edge(&self, layout: Layout, offset: f64, split: bool) -> bool {
        // Helper zones include both endpoints, but the midpoint belongs to
        // the extra device. Also reject a stale hit in a gap between contacts.
        if split && offset >= 0.5 {
            return false;
        }
        match self.zones(layout).as_deref() {
            None => true,
            Some("none") => false,
            Some(zones) => {
                !split
                    || zones
                        .split(',')
                        .filter_map(parse_zone)
                        .any(|(lo, hi)| (lo..=hi).contains(&offset))
            }
        }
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
fn outer_spans_skip_seams_and_keep_exposed_shoulders() {
    let mut monitors = Monitors::default();
    monitors.update_local(json!([
        {"id":"left","x":-1000,"y":-250,"w":1000,"h":1000},
        {"id":"right","x":0,"y":0,"w":500,"h":500}
    ]));
    let spans = monitors.outer_spans(Side::Right, 5, false);
    assert_eq!(
        spans
            .iter()
            .map(|s| (s.index, s.from, s.to))
            .collect::<Vec<_>>(),
        [(0, 0.05, 0.25), (1, 0., 1.), (0, 0.75, 0.95)]
    );
    assert_eq!(spans[0].desktop_offset(0.25), None);
    assert_eq!(spans[1].desktop_offset(0.5), Some(0.5));
    let left = monitors.outer_spans(Side::Left, 0, false);
    assert_eq!(left.len(), 1);
    assert_eq!((left[0].index, left[0].from, left[0].to), (0, 0., 1.));
}

#[test]
fn vertical_edges_ignore_gaps_and_map_from_the_whole_desktop() {
    let mut m = Monitors::default();
    m.update_local(json!([
        {"id":"a","x":-600,"y":-600,"w":500,"h":600},
        {"id":"b","x":-600,"y":0,"w":500,"h":800},
        {"id":"c","x":100,"y":0,"w":500,"h":800}
    ]));
    let top = m.outer_spans(Side::Top, 0, false);
    assert_eq!(top.iter().map(|s| s.index).collect::<Vec<_>>(), [0, 2]);
    let bottom = m.outer_spans(Side::Bottom, 0, false);
    assert_eq!(bottom.iter().map(|s| s.index).collect::<Vec<_>>(), [1, 2]);
    let pos = bottom[1].desktop_offset(0.4).unwrap();
    assert!((pos - 0.75).abs() < 1e-9);
    m.update_remote(&json!([{"x":0,"y":0,"w":600,"h":800}]));
    let layout = Layout {
        side: Side::Bottom,
        along: m.visit_shift(Side::Bottom, pos),
    };
    assert_eq!(layout.along, 450);
    assert!((m.to_peer(layout, pos) - 0.75).abs() < 1e-9);
    assert!((m.land(layout, pos) - 0.75).abs() < 1e-9);
}

#[test]
fn corners_intersect_contacts_but_leave_the_way_back_open() {
    let mut m = Monitors::default();
    let mut layout = Layout {
        side: Side::Top,
        along: 0,
    };
    assert_eq!(
        m.outbound(layout, 5, false).as_deref(),
        Some("0.0500-0.9500")
    );
    m.update_local(json!([{"x":0,"y":0,"w":1000,"h":600}]));
    m.update_remote(&json!([{"x":0,"y":0,"w":100,"h":600}]));
    assert_eq!(
        m.outbound(layout, 5, false).as_deref(),
        Some("0.0500-0.1000")
    );
    assert_eq!(m.zones(layout).as_deref(), Some("0.0000-0.1000"));
    layout.along = 450;
    assert_eq!(
        m.outbound(layout, 0, true).as_deref(),
        Some("0.4500-0.5000")
    );
    assert!(!m.accepts_edge(layout, 0.4, true));
    assert!(m.accepts_edge(layout, 0.49, true));
    assert!(!m.accepts_edge(layout, 0.5, true));
    assert_eq!(m.zones(layout).as_deref(), Some("0.4500-0.5500"));
    layout.along = 600;
    assert_eq!(m.outbound(layout, 0, true).as_deref(), Some("none"));
    assert!(!m.accepts_edge(layout, 0.49, true));
    assert_eq!(m.zones(layout).as_deref(), Some("0.6000-0.7000"));
    layout.along = 960;
    assert_eq!(m.outbound(layout, 5, false).as_deref(), Some("none"));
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
