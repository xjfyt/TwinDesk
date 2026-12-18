//! Local selection, per-packet negotiation and audio payload accounting.
use super::{BLOCK, STANDARD, Value, ima};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub enum AudioCodec {
    #[default]
    Pcm,
    Ima,
}

impl AudioCodec {
    fn size(self) -> usize {
        match self {
            Self::Pcm => BLOCK,
            Self::Ima => ima::SIZE,
        }
    }

    pub(super) fn encode(self, pcm: &[u8], message: &mut Value) -> Option<()> {
        let data = match self {
            Self::Pcm if pcm.len() == BLOCK => STANDARD.encode_to_string(pcm),
            Self::Pcm => return None,
            Self::Ima => {
                let block = ima::encode(pcm)?;
                message["audioCodec"] = "ima1".into();
                STANDARD.encode_to_string(block.as_slice())
            }
        };
        message["data"] = data.into();
        Some(())
    }

    pub(super) fn decode(message: &mut Value, peer_ima: bool) -> Option<(Self, Vec<u8>)> {
        let codec = match message.get("audioCodec") {
            None => Self::Pcm,
            Some(Value::String(s)) if peer_ima && s == "ima1" => Self::Ima,
            _ => return None,
        };
        let Value::String(data) = message.get_mut("data")?.take() else {
            return None;
        };
        if data.len() != codec.size().div_ceil(3) * 4 {
            return None;
        }
        let mut bytes = data.into_bytes();
        let payload = STANDARD.decode_inplace(&mut bytes).ok()?;
        if payload.len() != codec.size() {
            return None;
        }
        let pcm = match codec {
            Self::Pcm => {
                bytes.truncate(BLOCK);
                bytes
            }
            Self::Ima => ima::decode(payload)?,
        };
        Some((codec, pcm))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioStats {
    pub codec: AudioCodec,
    pub kbps: u64,
    pub saved_percent: u8,
    pub skipped: u32,
}

pub(super) struct Meter {
    start: Instant,
    codec: AudioCodec,
    blocks: u64,
    bytes: u64,
    skipped: u32,
}

impl Meter {
    pub(super) fn new(start: Instant) -> Self {
        Self {
            start,
            codec: AudioCodec::Pcm,
            blocks: 0,
            bytes: 0,
            skipped: 0,
        }
    }

    pub(super) fn record(&mut self, codec: AudioCodec) {
        self.codec = codec;
        self.blocks += 1;
        self.bytes += codec.size() as u64;
    }

    pub(super) fn skip(&mut self) {
        self.skipped = self.skipped.saturating_add(1);
    }

    pub(super) fn update(&mut self, now: Instant) -> Option<AudioStats> {
        let elapsed = now.saturating_duration_since(self.start);
        if elapsed < Duration::from_secs(1) {
            return None;
        }
        // Count only actual payload. A dropped block never counts as a saving.
        let raw = self.blocks * BLOCK as u64;
        let ms = elapsed.as_millis() as u64;
        let stats = AudioStats {
            codec: self.codec,
            kbps: (self.bytes * 8 + ms / 2) / ms,
            saved_percent: (((raw - self.bytes) * 100 + raw / 2) / raw.max(1)) as u8,
            skipped: self.skipped,
        };
        self.start = now;
        self.blocks = 0;
        self.bytes = 0;
        self.skipped = 0;
        Some(stats)
    }
}
