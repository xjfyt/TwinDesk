//! The temporary file and its replacement both contain ciphertext only.
use super::{
    FILE,
    history::{BUDGET, MAX_IMAGES, MAX_PINS, Record},
    remove_saved,
};
use crate::{MAX_TEXT, picture};
use anyhow::{Result, ensure};
use std::{
    fs::File,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

const MAGIC: &[u8] = b"TDRecent\x01";
const MAX_FILE: usize = BUDGET + 64 * 1024;

pub(super) struct Store {
    profile: PathBuf,
    key: native::Key,
}

impl Store {
    pub(super) fn open(profile: &Path, id: &str) -> Result<(Self, Vec<Record>)> {
        ensure!(profile.is_absolute() && profile.is_dir());
        let mut data = Vec::new();
        let path = profile.join(FILE);
        let existing = match path.symlink_metadata() {
            Ok(meta) => {
                ensure!(meta.is_file() && meta.len() > 0 && meta.len() <= MAX_FILE as u64);
                let file = File::open(path)?;
                file.take((MAX_FILE + 1) as u64).read_to_end(&mut data)?;
                ensure!(!data.is_empty() && data.len() <= MAX_FILE);
                true
            }
            Err(e) if e.kind() == ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        let key = native::Key::open(id, !existing)?;
        let records = if existing {
            decode(&key.decrypt(data)?)?
        } else {
            Vec::new()
        };
        Ok((
            Self {
                profile: profile.to_owned(),
                key,
            },
            records,
        ))
    }

    pub(super) fn save(&self, records: &[Record]) -> Result<()> {
        if records.is_empty() {
            return Ok(remove_saved(&self.profile)?);
        }
        let encrypted = self.key.encrypt(encode(records))?;
        ensure!(encrypted.len() <= MAX_FILE);
        let mut file = tempfile::NamedTempFile::new_in(&self.profile)?;
        file.write_all(&encrypted)?;
        file.as_file().sync_all()?;
        file.persist(self.profile.join(FILE))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> native::Key {
        #[cfg(target_os = "macos")]
        return native::Key::from_bytes(&[0x42; 32]).unwrap();
        #[cfg(windows)]
        return native::Key::open("test-profile", true).unwrap();
    }

    #[test]
    fn authenticated_atomic_snapshot_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store {
            profile: dir.path().to_owned(),
            key: key(),
        };
        let mut text = Record::text("test-recent-payload", true, 2);
        text.entry.pinned = true;
        let old_id = text.entry.id;
        let pixels = image::RgbaImage::new(12, 6);
        let png = picture::for_system(&pixels).unwrap();
        let image = Record::image(&pixels, png.clone(), false, 1).unwrap();
        let records = [text, image];
        store.save(&records).unwrap();
        let path = dir.path().join(FILE);
        let mut encrypted = std::fs::read(&path).unwrap();
        assert!(!encrypted.windows(19).any(|w| w == b"test-recent-payload"));
        let data = store.key.decrypt(encrypted.clone()).unwrap();
        let restored = decode(&data).unwrap();
        assert_eq!(restored.len(), 2);
        assert!(restored[0].entry.pinned && restored[0].entry.received);
        assert_ne!(restored[0].entry.id, old_id);
        assert!(restored[0].entry.matches("payload"));
        assert_eq!(restored[1].png.as_ref(), Some(&png));
        assert!(decode(&data[..data.len() - 1]).is_err());
        store.save(&records).unwrap();
        assert_ne!(std::fs::read(&path).unwrap(), encrypted);
        let mid = encrypted.len() / 2;
        encrypted[mid] ^= 1;
        assert!(store.key.decrypt(encrypted).is_err());
        store.save(&[]).unwrap();
        assert!(!path.exists());
    }
}

// A fixed-size header followed by bounded raw UTF-8 or PNG avoids JSON
// escaping/base64 expansion. IDs and thumbnails are generated afresh.
fn encode(records: &[Record]) -> Vec<u8> {
    let mut bytes =
        Vec::with_capacity(MAGIC.len() + records.iter().map(|r| r.entry.bytes + 13).sum::<usize>());
    bytes.extend(MAGIC);
    for r in records {
        let e = &r.entry;
        bytes.push(u8::from(e.received) | u8::from(e.pinned) << 1 | u8::from(r.png.is_some()) << 2);
        bytes.extend(e.at_ms.to_le_bytes());
        bytes.extend((e.bytes as u32).to_le_bytes());
        if let Some(png) = &r.png {
            bytes.extend(png);
        } else if let Some(text) = &e.text {
            bytes.extend(text.as_bytes());
        }
    }
    bytes
}

fn decode(data: &[u8]) -> Result<Vec<Record>> {
    let Some(mut data) = data.strip_prefix(MAGIC) else {
        anyhow::bail!("版本无效")
    };
    let mut records = Vec::new();
    let (mut images, mut pins, mut total) = (0, 0, 0);
    while !data.is_empty() {
        ensure!(data.len() >= 13 && records.len() < 100 + MAX_PINS);
        let flags = data[0];
        let received = flags & 1 != 0;
        let pinned = flags & 2 != 0;
        let at = u64::from_le_bytes(data[1..9].try_into()?);
        let len = u32::from_le_bytes(data[9..13].try_into()?) as usize;
        data = &data[13..];
        ensure!(flags < 8 && len != 0 && len <= data.len());
        pins += usize::from(pinned);
        total += len;
        ensure!(pins <= MAX_PINS && total <= BUDGET);
        let payload = &data[..len];
        let mut record = if flags & 4 == 0 {
            ensure!(len <= MAX_TEXT && !payload.contains(&0));
            Record::text(std::str::from_utf8(payload)?, received, at)
        } else {
            images += 1;
            ensure!(images <= MAX_IMAGES && len <= picture::MAX_PNG);
            let pixels = picture::decode(payload).map_err(anyhow::Error::msg)?;
            Record::image(&pixels, payload.to_vec(), received, at).map_err(anyhow::Error::msg)?
        };
        record.entry.pinned = pinned;
        records.push(record);
        data = &data[len..];
    }
    Ok(records)
}

#[cfg(target_os = "macos")]
mod native {
    use anyhow::{Result, anyhow};
    use ring::{
        aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
        rand::{SecureRandom, SystemRandom},
    };
    use security_framework::os::macos::keychain::SecKeychain;
    use zeroize::Zeroizing;

    const SERVICE: &str = "TwinDesk-Rust.ClipboardRecent.v1";
    pub(super) struct Key(LessSafeKey);

    impl Key {
        pub(super) fn open(id: &str, create: bool) -> Result<Self> {
            let chain = SecKeychain::default()?;
            match chain.find_generic_password(SERVICE, id) {
                Ok((secret, _)) => Self::from_bytes(secret.as_ref()),
                // errSecItemNotFound. Never replace a missing key for an existing file.
                Err(e) if e.code() == -25300 && create => {
                    let mut secret = Zeroizing::new([0; 32]);
                    SystemRandom::new()
                        .fill(&mut *secret)
                        .map_err(|_| anyhow!("无法生成密钥"))?;
                    chain.add_generic_password(SERVICE, id, &*secret)?;
                    Self::from_bytes(&*secret)
                }
                Err(e) => Err(e.into()),
            }
        }

        pub(super) fn from_bytes(bytes: &[u8]) -> Result<Self> {
            let key = UnboundKey::new(&AES_256_GCM, bytes).map_err(|_| anyhow!("无效的密钥"))?;
            Ok(Self(LessSafeKey::new(key)))
        }

        pub(super) fn encrypt(&self, mut data: Vec<u8>) -> Result<Vec<u8>> {
            let mut nonce = [0; 12];
            SystemRandom::new()
                .fill(&mut nonce)
                .map_err(|_| anyhow!("无法生成随机数"))?;
            self.0
                .seal_in_place_append_tag(
                    Nonce::assume_unique_for_key(nonce),
                    Aad::from(SERVICE),
                    &mut data,
                )
                .map_err(|_| anyhow!("加密失败"))?;
            data.extend(nonce);
            Ok(data)
        }

        pub(super) fn decrypt(&self, mut data: Vec<u8>) -> Result<Vec<u8>> {
            let len = data
                .len()
                .checked_sub(12)
                .ok_or_else(|| anyhow!("长度无效"))?;
            let nonce =
                Nonce::try_assume_unique_for_key(&data[len..]).map_err(|_| anyhow!("长度无效"))?;
            data.truncate(len);
            let len = self
                .0
                .open_in_place(nonce, Aad::from(SERVICE), &mut data)
                .map_err(|_| anyhow!("验证失败"))?
                .len();
            data.truncate(len);
            Ok(data)
        }
    }
}

#[cfg(windows)]
mod native {
    use anyhow::{Result, ensure};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };

    // DPAPI uses the current user's key. The local device ID is additional
    // entropy for profile separation, not a secret or a substitute for DPAPI.
    pub(super) struct Key(Vec<u8>);

    impl Key {
        pub(super) fn open(id: &str, _: bool) -> Result<Self> {
            Ok(Self(
                format!("TwinDesk-Rust.ClipboardRecent.v1:{id}").into_bytes(),
            ))
        }

        pub(super) fn encrypt(&self, data: Vec<u8>) -> Result<Vec<u8>> {
            self.crypt(data, true)
        }

        pub(super) fn decrypt(&self, data: Vec<u8>) -> Result<Vec<u8>> {
            self.crypt(data, false)
        }

        fn crypt(&self, data: Vec<u8>, encrypt: bool) -> Result<Vec<u8>> {
            let blob = |bytes: &[u8]| CRYPT_INTEGER_BLOB {
                cbData: bytes.len() as u32,
                pbData: bytes.as_ptr().cast_mut(),
            };
            let mut out = CRYPT_INTEGER_BLOB::default();
            // SAFETY: DPAPI reads the bounded input and entropy for this call
            // only. On success we copy and release its LocalAlloc buffer once.
            unsafe {
                let ok = if encrypt {
                    CryptProtectData(
                        &blob(&data),
                        null(),
                        &blob(&self.0),
                        null(),
                        null(),
                        CRYPTPROTECT_UI_FORBIDDEN,
                        &mut out,
                    )
                } else {
                    CryptUnprotectData(
                        &blob(&data),
                        null_mut(),
                        &blob(&self.0),
                        null(),
                        null(),
                        CRYPTPROTECT_UI_FORBIDDEN,
                        &mut out,
                    )
                };
                ensure!(ok != 0 && !out.pbData.is_null());
                let result = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
                LocalFree(out.pbData.cast());
                Ok(result)
            }
        }
    }
}
