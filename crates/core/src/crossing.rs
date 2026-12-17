//! Crossing zones and cursor landing offsets, in OS logical coordinates.
//! Mirrors shared/kvm-geom.js; machines can each have several displays.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Display {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

struct Extent {
    start: i64,
    end: i64,
    edge: i64,
}

fn project(displays: &[Display], side: Side, local: bool) -> Vec<Extent> {
    let far_edge = matches!(side, Side::Right | Side::Bottom) == local;
    displays
        .iter()
        .filter(|d| d.w != 0 && d.h != 0)
        .map(|d| {
            let (start, len, across, width) = match side {
                Side::Left | Side::Right => (d.y, d.h, d.x, d.w),
                Side::Top | Side::Bottom => (d.x, d.w, d.y, d.h),
            };
            Extent {
                start: start.into(),
                end: i64::from(start) + i64::from(len),
                edge: i64::from(across) + if far_edge { i64::from(width) } else { 0 },
            }
        })
        .collect()
}

pub struct Crossing {
    local_len: f64,
    remote_len: f64,
    along: f64,
    contacts: Vec<(i64, i64)>,
}

impl Crossing {
    /// None = no monitor information. An empty set of zones means no contact.
    pub fn new(local: &[Display], remote: &[Display], side: Side, along: i32) -> Option<Self> {
        let local = project(local, side, true);
        let remote = project(remote, side, false);
        let start = local.iter().map(|d| d.start).min()?;
        let other = remote.iter().map(|d| d.start).min()?;
        let shift = start + i64::from(along) - other;
        let local_len = (local.iter().map(|d| d.end).max()? - start) as f64;
        let remote_len = (remote.iter().map(|d| d.end).max()? - other) as f64;
        let mut contacts = Vec::new();
        let mut furthest = i64::MIN;
        for a in &local {
            for b in &remote {
                let lo = a.start.max(b.start + shift);
                let hi = a.end.min(b.end + shift);
                if hi <= lo {
                    continue;
                }
                // Slide the remote group in until its first monitor touches.
                let distance = match side {
                    Side::Right | Side::Bottom => a.edge - b.edge,
                    Side::Left | Side::Top => b.edge - a.edge,
                };
                if distance > furthest {
                    contacts.clear();
                    furthest = distance;
                }
                if distance == furthest {
                    contacts.push((lo - start, hi - start));
                }
            }
        }
        contacts.sort_unstable();
        Some(Self {
            local_len,
            remote_len,
            along: along.into(),
            contacts,
        })
    }

    pub fn helper_zones(&self) -> String {
        if self.contacts.is_empty() {
            return "none".into();
        }
        let mut zones: Vec<(f64, f64)> = Vec::new();
        for &(lo, hi) in &self.contacts {
            let (a, b) = (lo as f64 / self.local_len, hi as f64 / self.local_len);
            if let Some(last) = zones.last_mut()
                && a <= last.1 + 1e-6
            {
                last.1 = last.1.max(b);
            } else {
                zones.push((a, b));
            }
        }
        zones
            .iter()
            .map(|(a, b)| format!("{a:.4}-{b:.4}"))
            .collect::<Vec<_>>()
            .join(",")
    }

    pub fn map_offset(&self, offset: f64) -> f64 {
        // Compare distances in points, not fractions: a pointer exactly
        // between two edges must land on the first one, as in kvm-geom.js.
        let point = offset.clamp(0., 1.) * self.local_len;
        self.contacts
            .iter()
            .map(|&(a, b)| point.clamp(a as f64, b as f64))
            .min_by(|a, b| (point - a).abs().total_cmp(&(point - b).abs()))
            .map(|p| ((p - self.along) / self.remote_len).clamp(0., 1.))
            .unwrap_or(offset)
    }
}
