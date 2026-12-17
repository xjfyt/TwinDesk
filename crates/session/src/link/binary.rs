//! `rustBin:1` is an independent, opt-in WSS extension, not an il/fx version.
//! RB | version | opcode | u16 LE metadata length | JSON fields | raw chunk.
//! For moves, the payload is dx and dy as two little-endian f64s. Metadata
//! retains route, fences, sequence, offsets and future extension fields.
use super::wire::kind;
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;

const TYPES: [&str; 9] = [
    "file.chunk",
    "k.mm",
    "k.md",
    "k.mu",
    "k.wh",
    "k.kd",
    "k.ku",
    "k.ge",
    "k.mod",
];
pub(super) const CHUNK: usize = 64 * 1024;
const META: usize = 16 * 1024 - 128;

pub(super) fn encode(msg: &Value) -> Option<Vec<u8>> {
    let op = TYPES.iter().position(|t| *t == kind(msg))?;
    let mut bytes = Vec::with_capacity(if op == 0 { CHUNK + 128 } else { 128 });
    bytes.extend([b'R', b'B', 1, op as u8, 0, 0]);
    let fields: std::collections::BTreeMap<_, _> = msg
        .as_object()?
        .iter()
        .filter(|(k, _)| !matches!((op, k.as_str()), (_, "t") | (0, "data") | (1, "dx" | "dy")))
        .collect();
    serde_json::to_writer(&mut bytes, &fields).ok()?;
    let n = bytes.len() - 6;
    if n > META {
        return None;
    }
    bytes[4..6].copy_from_slice(&(n as u16).to_le_bytes());
    match op {
        0 => {
            let data = msg["data"].as_str()?;
            if data.is_empty() || data.len() > CHUNK.div_ceil(3) * 4 {
                return None;
            }
            STANDARD.decode_vec(data, &mut bytes).ok()?;
            if bytes.len() - 6 - n > CHUNK {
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

pub(super) fn decode(bytes: &[u8]) -> Result<Value> {
    ensure!(
        bytes.len() >= 6 && bytes.starts_with(b"RB\x01"),
        "二进制消息头无效"
    );
    let op = bytes[3] as usize;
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
        0 => {
            ensure!(
                (1..=CHUNK).contains(&body.len()) && msg.get("data").is_none(),
                "文件分块无效"
            );
            msg["data"] = STANDARD.encode(body).into();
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
    use serde_json::json;
    #[test]
    fn preserve_offsets_fences_and_extensions() {
        for msg in [
            json!({"t":"file.chunk","id":"id","offset":65536,"seq":3,"data":STANDARD.encode([5;CHUNK]),"future":{"v":2}}),
            json!({"t":"k.mm","route":8,"dx":1.5,"dy":-2.0,"mn":11,"mc":[11,22]}),
            json!({"t":"k.kd","route":8,"es":1,"code":"KeyA","flags":2}),
        ] {
            let mut raw = encode(&msg).unwrap();
            assert_eq!(decode(&raw).unwrap(), msg);
            raw.push(0);
            assert!(decode(&raw).is_err());
        }
        assert!(encode(&json!({"t":"file.end","sha256":"x"})).is_none());
        assert!(decode(b"RB\x01\x05\x0b\x00{\"t\":\"bye\"}").is_err());
    }
}
