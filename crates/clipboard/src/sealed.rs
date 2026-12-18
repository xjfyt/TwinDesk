//! Local encrypted records. The outbox uses a different keychain account
//! or DPAPI entropy from the clipboard history for the same local identity.
use anyhow::Result;

pub struct OutboxKey(native::Key);
impl OutboxKey {
    pub fn open(local_id: &str, create: bool) -> Result<Self> {
        native::Key::open(&format!("outbox.v1:{local_id}"), create).map(Self)
    }

    pub fn encrypt(&self, data: Vec<u8>) -> Result<Vec<u8>> {
        self.0.encrypt(data)
    }

    pub fn decrypt(&self, data: Vec<u8>) -> Result<Vec<u8>> {
        self.0.decrypt(data)
    }
}

#[cfg(target_os = "macos")]
pub(crate) mod native {
    use anyhow::{Result, anyhow};
    use ring::{
        aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
        rand::{SecureRandom, SystemRandom},
    };
    use security_framework::os::macos::keychain::SecKeychain;
    use zeroize::Zeroizing;

    const SERVICE: &str = "TwinDesk-Rust.ClipboardRecent.v1";
    pub(crate) struct Key(LessSafeKey);

    impl Key {
        pub(crate) fn open(id: &str, create: bool) -> Result<Self> {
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

        pub(crate) fn from_bytes(bytes: &[u8]) -> Result<Self> {
            let key = UnboundKey::new(&AES_256_GCM, bytes).map_err(|_| anyhow!("无效的密钥"))?;
            Ok(Self(LessSafeKey::new(key)))
        }

        pub(crate) fn encrypt(&self, mut data: Vec<u8>) -> Result<Vec<u8>> {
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

        pub(crate) fn decrypt(&self, mut data: Vec<u8>) -> Result<Vec<u8>> {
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
pub(crate) mod native {
    use anyhow::Result;
    use twindesk_core::dpapi;

    // DPAPI uses the current user's key. The local device ID is additional
    // entropy for profile separation, not a secret or a substitute for DPAPI.
    pub(crate) struct Key(Vec<u8>);

    impl Key {
        pub(crate) fn open(id: &str, _: bool) -> Result<Self> {
            Ok(Self(
                format!("TwinDesk-Rust.ClipboardRecent.v1:{id}").into_bytes(),
            ))
        }

        pub(crate) fn encrypt(&self, data: Vec<u8>) -> Result<Vec<u8>> {
            Ok(dpapi::protect(&data, &self.0)?)
        }

        pub(crate) fn decrypt(&self, data: Vec<u8>) -> Result<Vec<u8>> {
            Ok(dpapi::unprotect(&data, &self.0)?)
        }
    }
}
