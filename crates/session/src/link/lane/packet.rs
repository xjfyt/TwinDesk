//! shared/inputlane.js: role-separated keys, little-endian nonce and AAD.
use aws_lc_rs::{
    aead::{self, Aad, LessSafeKey, Nonce, UnboundKey},
    hkdf::{HKDF_SHA256, Salt},
};

pub(super) const MAX: usize = 1200;
pub(super) const ROOM: usize = MAX - 12 - 16;

pub(super) struct Codec {
    tx: LessSafeKey,
    rx: LessSafeKey,
    serial: u64,
    highest: u64,
    seen: u64,
}

fn nonce(seq: u64) -> Nonce {
    let mut n = [0; 12];
    n[4..].copy_from_slice(&seq.to_le_bytes());
    Nonce::assume_unique_for_key(n)
}

impl Codec {
    pub(super) fn new(secret: &[u8; 32], host: bool) -> Option<Self> {
        let prk = Salt::new(HKDF_SHA256, &[]).extract(secret);
        let derive = |host| {
            let role: &[u8] = if host { b"host" } else { b"guest" };
            let mut key = [0; 32];
            prk.expand(&[b"twindesk-il-v1 ", role], HKDF_SHA256)
                .ok()?
                .fill(&mut key)
                .ok()?;
            Some(LessSafeKey::new(
                UnboundKey::new(&aead::AES_256_GCM, &key).ok()?,
            ))
        };
        Some(Self {
            tx: derive(host)?,
            rx: derive(!host)?,
            serial: 0,
            highest: 0,
            seen: 0,
        })
    }

    pub(super) fn seal(&mut self, ty: u8, body: &[u8], out: &mut [u8; MAX]) -> Option<usize> {
        if body.len() > ROOM {
            return None;
        }
        self.serial = self.serial.checked_add(1)?;
        let (head, buf) = out.split_at_mut(12);
        head[..4].copy_from_slice(&[b'T', b'L', 1, ty]);
        head[4..].copy_from_slice(&self.serial.to_le_bytes());
        let (data, tag) = buf.split_at_mut(body.len());
        data.copy_from_slice(body);
        let mac = self
            .tx
            .seal_in_place_separate_tag(nonce(self.serial), Aad::from(head), data)
            .ok()?;
        tag[..16].copy_from_slice(mac.as_ref());
        Some(28 + body.len())
    }

    pub(super) fn open<'a>(&mut self, bytes: &'a mut [u8]) -> Option<(u8, &'a [u8])> {
        if !(28..=MAX).contains(&bytes.len()) || !bytes.starts_with(b"TL\x01") {
            return None;
        }
        let (head, buf) = bytes.split_at_mut(12);
        let seq = u64::from_le_bytes(head[4..].try_into().ok()?);
        let age = self.highest.saturating_sub(seq);
        if seq == 0 || age >= 64 || (seq <= self.highest && self.seen & (1 << age) != 0) {
            return None;
        }
        let body = self
            .rx
            .open_in_place(nonce(seq), Aad::from(&*head), buf)
            .ok()?;
        if seq > self.highest {
            let shift = seq - self.highest;
            self.seen = if shift < 64 { self.seen << shift } else { 0 };
            self.highest = seq;
        }
        self.seen |= 1 << age;
        Some((head[3], body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputlane_golden_packets_and_replay() {
        let key = hex::decode("00112233445566778899aabbccddeeff".repeat(2))
            .unwrap()
            .try_into()
            .unwrap();
        let mut host = Codec::new(&key, true).unwrap();
        let mut guest = Codec::new(&key, false).unwrap();
        let mut buf = [0; MAX];
        let len = host.seal(1, &123456_u64.to_le_bytes(), &mut buf).unwrap();
        assert_eq!(
            hex::encode(&buf[..len]),
            "544c01010100000000000000bbcab2beb85a9a90b40784b89eef0214a732570a1b808ab2"
        );
        assert!(host.open(&mut buf[..len]).is_none());
        let mut pkt = hex::decode("544c0103030000000000000014f9172aec61af847a2bd95e4cf7687c485680b995dfbcc6508a450351abee0973db49cba5899e3694159495").unwrap();
        let mut bad = pkt.clone();
        bad[3] = 4;
        assert!(host.open(&mut bad).is_none());
        let mut copy = pkt.clone();
        let (_, body) = host.open(&mut copy).unwrap();
        assert_eq!(
            hex::encode(body),
            "040000000900000001000000000000000000294000000000000008c0"
        );
        assert!(host.open(&mut pkt).is_none());
        for (seq, accept) in [
            (67, true),
            (4, true),
            (3, false),
            (4, false),
            (1 << 32, true),
            (68, false),
        ] {
            guest.serial = seq - 1;
            let len = guest.seal(2, &[0; 8], &mut buf).unwrap();
            assert_eq!(host.open(&mut buf[..len]).is_some(), accept);
        }
    }
}
