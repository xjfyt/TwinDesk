//! One clock for text, image and file copies. See shared/clipsync.js.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct Stamp {
    pub ts: u64,
    pub o: String,
}

impl Stamp {
    fn valid(&self) -> bool {
        (1..1 << 53).contains(&self.ts) && (1..=128).contains(&self.o.encode_utf16().count())
    }

    fn newer_than(&self, old: &Stamp) -> bool {
        // JS compares strings by UTF-16 code unit.
        self.ts > old.ts
            || (self.ts == old.ts && self.o.encode_utf16().cmp(old.o.encode_utf16()).is_gt())
    }
}

#[derive(Clone)]
pub struct Latest {
    id: String,
    clock: u64,
    current: Option<Stamp>,
    untimed: bool,
}

impl Latest {
    pub fn new(id: String) -> Self {
        Self {
            id,
            clock: 0,
            current: None,
            untimed: false,
        }
    }

    fn tick(&mut self, now_ms: u64) -> u64 {
        self.clock = now_ms.max(self.clock.saturating_add(1));
        self.clock
    }

    pub fn copied(&mut self, now_ms: u64) -> Stamp {
        let stamp = Stamp {
            ts: self.tick(now_ms),
            o: self.id.clone(),
        };
        self.current = Some(stamp.clone());
        self.untimed = false;
        stamp
    }

    /// Returns whether an incoming copy should replace the system clipboard.
    pub fn accept(&mut self, now_ms: u64, message: Option<Stamp>, from: Option<&str>) -> bool {
        let (stamp, untimed) = match message.filter(Stamp::valid) {
            Some(mut stamp) => {
                stamp.ts = stamp.ts.min(now_ms.saturating_add(600_000));
                self.clock = self.clock.max(stamp.ts);
                (stamp, false)
            }
            None => (
                Stamp {
                    ts: self.tick(now_ms),
                    o: from.unwrap_or("~peer").to_owned(),
                },
                true,
            ),
        };
        if stamp.o == self.id {
            return false;
        }
        if let Some(old) = &self.current {
            let after_legacy = self.untimed && !untimed && stamp.ts >= old.ts.saturating_sub(5000);
            if !stamp.newer_than(old) && !after_legacy {
                return false;
            }
        }
        self.current = Some(stamp);
        self.untimed = untimed;
        true
    }
}
