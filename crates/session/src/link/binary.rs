//! `rustBin:1` is an independent, opt-in WSS extension, not an il/fx version.
//! RB | version | opcode | u16 LE metadata length | JSON fields | raw chunk.
//! For moves, the payload is dx and dy as two little-endian f64s. Metadata
//! retains route, fences, sequence, offsets and future extension fields.
use super::wire::kind;
use anyhow::{Context, Result, ensure};
use base64_simd::STANDARD;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Format {
    Text,
    Basic,
    Bulk,
}

impl Format {
    pub fn negotiate(offer: &Value, desktop: bool) -> Self {
        if offer["rustBin"] != 1 {
            Self::Text
        } else if desktop && offer["rustBulk"] == 1 {
            Self::Bulk
        } else {
            Self::Basic
        }
    }
}

// The first nine opcodes are stable for rustBin:1. Additional opcodes
// require both authenticated desktops to negotiate rustBulk:1.
const TYPES: [&str; 13] = [
    "file.chunk",
    "k.mm",
    "k.md",
    "k.mu",
    "k.wh",
    "k.kd",
    "k.ku",
    "k.ge",
    "k.mod",
    "folder.chunk",
    "clip.image.part",
    "media.frame",
    "media.audio",
];
pub(super) const CHUNK: usize = 64 * 1024;
const META: usize = 16 * 1024 - 128;

fn payload_limit(op: usize) -> Option<usize> {
    match op {
        0 | 9 => Some(CHUNK),
        10 => Some(256 * 1024),
        11 => Some(360 * 1024),
        12 => Some(3840),
        _ => None,
    }
}

pub(super) fn encode(msg: &Value, format: Format) -> Option<Vec<u8>> {
    if format == Format::Text {
        return None;
    }
    let t = kind(msg);
    let op = TYPES.iter().position(|ty| *ty == t)?;
    if op >= 9 && format != Format::Bulk {
        return None;
    }
    let limit = payload_limit(op);
    let mut bytes = Vec::with_capacity(
        128 + limit.map_or(0, |max| {
            msg["data"]
                .as_str()
                .map_or(0, |v| (v.len() / 4 * 3).min(max))
        }),
    );
    bytes.extend([b'R', b'B', 1, op as u8, 0, 0]);
    // Stream borrowed fields directly, with no intermediate map or payload clone.
    let fields = msg.as_object()?.iter().filter(|(k, _)| match k.as_str() {
        "t" => false,
        "data" => limit.is_none(),
        "dx" | "dy" => op != 1,
        _ => true,
    });
    serde::Serializer::collect_map(&mut serde_json::Serializer::new(&mut bytes), fields).ok()?;
    let n = bytes.len() - 6;
    if n > META {
        return None;
    }
    bytes[4..6].copy_from_slice(&(n as u16).to_le_bytes());
    match op {
        _ if limit.is_some() => {
            let max = limit?;
            let data = msg["data"].as_str()?;
            if data.is_empty() || data.len() > max.div_ceil(3) * 4 {
                return None;
            }
            STANDARD.decode_append(data, &mut bytes).ok()?;
            if bytes.len() - 6 - n > max {
                return None;
            }
        }
        1 => {
            for key in ["dx", "dy"] {
                bytes.extend(msg[key].as_f64()?.to_le_bytes());
            }
        }
        _ => {}
    }
    Some(bytes)
}

pub(super) fn decode(bytes: &[u8], format: Format) -> Result<Value> {
    ensure!(
        bytes.len() >= 6 && bytes.starts_with(b"RB\x01"),
        "二进制消息头无效"
    );
    let op = bytes[3] as usize;
    ensure!(
        format != Format::Text && (op < 9 || format == Format::Bulk),
        "未协商二进制消息类型"
    );
    let t = TYPES.get(op).context("未知二进制消息类型")?;
    let n = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    ensure!(n <= META && n <= bytes.len() - 6, "二进制消息元数据过大");
    let (meta, body) = bytes[6..].split_at(n);
    let mut msg: Value = serde_json::from_slice(meta).context("二进制消息元数据无效")?;
    ensure!(
        msg.is_object() && msg.get("t").is_none(),
        "二进制消息类型冲突"
    );
    msg["t"] = (*t).into();
    match op {
        0 | 9..=12 => {
            let max = payload_limit(op).context("二进制分块类型无效")?;
            ensure!(
                (1..=max).contains(&body.len()) && msg.get("data").is_none(),
                "二进制分块无效"
            );
            msg["data"] = STANDARD.encode_to_string(body).into();
        }
        1 => {
            ensure!(body.len() == 16, "移动消息长度无效");
            for (key, bytes) in ["dx", "dy"].into_iter().zip(body.as_chunks::<8>().0) {
                let v = f64::from_le_bytes(*bytes);
                ensure!(v.is_finite() && msg.get(key).is_none(), "移动消息无效");
                msg[key] = v.into();
            }
        }
        _ => ensure!(body.is_empty(), "键鼠消息长度无效"),
    }
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD as REFERENCE};
    use serde_json::json;

    #[test]
    fn chunks_match_standard_base64_and_reject_bad_padding() {
        for n in [1, 2, 3, 31, 32, 33, 63, 64, 65, CHUNK - 1, CHUNK] {
            let bytes: Vec<u8> = (0..n).map(|i| i as u8).collect();
            let msg = json!({"t":"file.chunk","data":REFERENCE.encode(&bytes)});
            let raw = encode(&msg, Format::Basic).unwrap();
            assert!(raw.ends_with(&bytes));
            assert_eq!(decode(&raw, Format::Basic).unwrap(), msg);
        }
        for data in ["", "YQ", "YQ=", "YQ===", "YW=J", "YR==", " YQ==", "YQ==\n"] {
            assert!(
                encode(&json!({"t":"file.chunk","data":data}), Format::Basic).is_none(),
                "{data:?}"
            );
        }
    }
    #[test]
    fn bulk_needs_explicit_desktop_agreement_and_rejects_oversize() {
        assert_eq!(
            Format::negotiate(&json!({"rustBulk":1}), true),
            Format::Text
        );
        let hello = json!({"rustBulk":1,"rustBin":1});
        assert_eq!(Format::negotiate(&hello, false), Format::Basic);
        assert_eq!(Format::negotiate(&hello, true), Format::Bulk);
        assert_eq!(
            Format::negotiate(&json!({"rustBin":1}), true),
            Format::Basic
        );
        for (op, t) in TYPES.iter().enumerate().skip(9) {
            let n = payload_limit(op).unwrap();
            let msg = json!({"t":t,"id":"123456789abcdef0123456789abcdef0","seq":42,"data":STANDARD.encode_to_string(vec![0x55;n])});
            assert!(encode(&msg, Format::Basic).is_none());
            let mut raw = encode(&msg, Format::Bulk).unwrap();
            assert!(decode(&raw, Format::Basic).is_err());
            assert_eq!(decode(&raw, Format::Bulk).unwrap(), msg);
            let json_len = serde_json::to_vec(&msg).unwrap().len();
            eprintln!("{t} JSON {json_len} B, binary {} B", raw.len());
            assert!(raw.len() * 100 <= json_len * 76);
            raw.push(0);
            assert!(decode(&raw, Format::Bulk).is_err());
        }
    }
    // Compare the same business messages in memory. No sockets, TLS or
    // capture/decoding of images. Avoid timing assertions on shared CI hosts.
    #[test]
    #[ignore = "manual release-mode codec measurement"]
    fn measure_bulk_codec() {
        use std::{hint::black_box, time::Instant};
        for (ty, size) in [
            ("clip.image.part", 256 * 1024),
            ("media.frame", 128 * 1024),
            ("folder.chunk", 64 * 1024),
            ("media.audio", 3840),
        ] {
            let data = REFERENCE.encode(vec![0x55; size]);
            let msg = json!({"t":ty,"id":"123456789abcdef0123456789abcdef0","seq":42,"data":data});
            let count = 8 * 1024 * 1024 / size;
            let mut times = [[0.0; 8]; 2];
            for round in 0..=8 {
                // Warm up once and alternate which codec runs first.
                for method in [round % 2, 1 - round % 2] {
                    let start = Instant::now();
                    for _ in 0..count {
                        let decoded: Value = if method == 0 {
                            let text = serde_json::to_string(black_box(&msg)).unwrap();
                            serde_json::from_slice(text.as_bytes()).unwrap()
                        } else {
                            let raw = encode(black_box(&msg), Format::Bulk).unwrap();
                            decode(&raw, Format::Bulk).unwrap()
                        };
                        black_box(decoded);
                    }
                    if round > 0 {
                        times[method][round - 1] =
                            start.elapsed().as_secs_f64() * 1e6 / count as f64;
                    }
                }
            }
            let [json, bulk] = times.map(|mut batch| {
                batch.sort_by(f64::total_cmp);
                (batch[3] + batch[4]) / 2.0
            });
            eprintln!("{ty}: JSON {json:.2} us, binary {bulk:.2} us");
        }
    }

    #[test]
    fn preserve_offsets_fences_and_extensions() {
        for msg in [
            json!({"t":"file.chunk","id":"id","offset":65536,"seq":3,"data":STANDARD.encode_to_string([5;CHUNK]),"future":{"v":2}}),
            json!({"t":"k.mm","route":8,"dx":1.5,"dy":-2.0,"mn":11,"mc":[11,22]}),
            json!({"t":"k.kd","route":8,"es":1,"code":"KeyA","flags":2}),
        ] {
            let mut raw = encode(&msg, Format::Basic).unwrap();
            assert_eq!(decode(&raw, Format::Basic).unwrap(), msg);
            raw.push(0);
            assert!(decode(&raw, Format::Basic).is_err());
        }
        assert!(encode(&json!({"t":"file.end","sha256":"x"}), Format::Basic).is_none());
        assert!(decode(b"RB\x01\x05\x0b\x00{\"t\":\"bye\"}", Format::Basic).is_err());
    }
}
