//! The key is specific to a canonical local profile. It is never derived
//! from the path or persisted with the transfer records.
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use sha2::{Digest, Sha256};
use std::{io, path::Path, sync::Arc};
use zeroize::Zeroizing;

const MAGIC: &[u8] = b"TDT2";
const NONCE: usize = 12;

#[derive(Clone)]
pub(crate) struct Key(Arc<LessSafeKey>);

impl Key {
    fn new(bytes: &[u8]) -> io::Result<Self> {
        let key = UnboundKey::new(&AES_256_GCM, bytes)
            .map_err(|_| io::Error::other("无效的传输缓存密钥"))?;
        Ok(Self(Arc::new(LessSafeKey::new(key))))
    }

    fn random() -> io::Result<Zeroizing<[u8; 32]>> {
        let mut secret = Zeroizing::new([0; 32]);
        SystemRandom::new()
            .fill(&mut *secret)
            .map_err(|_| io::Error::other("无法生成传输缓存密钥"))?;
        Ok(secret)
    }

    fn account(root: &Path) -> String {
        format!("{:x}", Sha256::digest(root.as_os_str().as_encoded_bytes()))
    }

    #[cfg(not(test))]
    fn find(root: &Path, create: bool) -> anyhow::Result<Option<Self>> {
        use std::{sync::LazyLock, thread, time::Duration};

        // A locked keychain may display an OS prompt. Bound that wait so
        // neither supervisor teardown nor a second profile can pile up.
        struct Request {
            account: String,
            create: bool,
            reply: flume::Sender<anyhow::Result<Option<Key>>>,
        }
        static WORKER: LazyLock<io::Result<flume::Sender<Request>>> = LazyLock::new(|| {
            let (tx, rx) = flume::bounded::<Request>(2);
            thread::Builder::new()
                .name("transfer-keychain".into())
                .spawn(move || {
                    while let Ok(request) = rx.recv() {
                        if !request.reply.is_disconnected() {
                            let _ = request
                                .reply
                                .send(Key::native(request.account, request.create));
                        }
                    }
                })?;
            Ok(tx)
        });
        let (reply, result) = flume::bounded(1);
        let worker = WORKER
            .as_ref()
            .map_err(|_| anyhow::anyhow!("无法启动钥匙串线程"))?;
        worker
            .try_send(Request {
                account: Self::account(root),
                create,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("系统钥匙串忙"))?;
        result.recv_timeout(Duration::from_secs(3))?
    }

    #[cfg(not(test))]
    fn native(account: String, create: bool) -> anyhow::Result<Option<Self>> {
        use security_framework::os::macos::keychain::SecKeychain;
        const SERVICE: &str = "TwinDesk-Rust.Transfer.v2";
        let chain = SecKeychain::default()?;
        match chain.find_generic_password(SERVICE, &account) {
            Ok((secret, _)) => Ok(Some(Self::new(secret.as_ref())?)),
            Err(e) if e.code() == -25300 => {
                if !create {
                    return Ok(None);
                }
                let secret = Self::random()?;
                chain.add_generic_password(SERVICE, &account, &*secret)?;
                Ok(Some(Self::new(&*secret)?))
            }
            Err(e) => Err(e.into()),
        }
    }

    // Tests use isolated in-process keys, never a person's login keychain.
    #[cfg(test)]
    fn find(root: &Path, create: bool) -> anyhow::Result<Option<Self>> {
        use std::{
            collections::HashMap,
            sync::{LazyLock, Mutex},
        };
        static KEYS: LazyLock<Mutex<HashMap<String, Key>>> = LazyLock::new(Default::default);
        let mut keys = KEYS.lock().unwrap();
        let account = Self::account(root);
        if create && !keys.contains_key(&account) {
            keys.insert(account.clone(), Self::new(&*Self::random()?)?);
        }
        Ok(keys.get(&account).cloned())
    }

    pub(super) fn writer(root: &Path) -> anyhow::Result<Self> {
        Self::find(root, true)?.ok_or_else(|| anyhow::anyhow!("无法打开传输缓存密钥"))
    }

    pub(super) fn header(
        root: &Path,
        data: Vec<u8>,
        context: &[u8],
    ) -> anyhow::Result<(Vec<u8>, Option<Self>)> {
        let key = Self::find(root, false)?;
        match key {
            Some(key) => Ok((key.unprotect(&data, context)?, Some(key))),
            // Old releases wrote JSON. The loader unlinks it before parsing.
            // Once a key exists this branch is permanently disabled.
            None if data.first() == Some(&b'{') => Ok((data, None)),
            None => anyhow::bail!("缺少传输缓存密钥"),
        }
    }

    pub(super) fn protect(&self, data: &[u8], context: &[u8]) -> io::Result<Vec<u8>> {
        let mut nonce = [0; NONCE];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| io::Error::other("无法生成随机数"))?;
        let mut output =
            Vec::with_capacity(MAGIC.len() + NONCE + data.len() + AES_256_GCM.tag_len());
        output.extend(MAGIC);
        output.extend(nonce);
        let start = output.len();
        output.extend(data);
        let tag = self
            .0
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(context),
                &mut output[start..],
            )
            .map_err(|_| io::Error::other("传输缓存加密失败"))?;
        output.extend(tag.as_ref());
        Ok(output)
    }

    pub(super) fn unprotect(&self, data: &[u8], context: &[u8]) -> io::Result<Vec<u8>> {
        let invalid = || io::Error::other("传输缓存认证失败");
        let body = data.strip_prefix(MAGIC).ok_or_else(invalid)?;
        let (nonce, ciphertext) = body.split_at_checked(NONCE).ok_or_else(invalid)?;
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| invalid())?;
        let mut plain = ciphertext.to_vec();
        let len = self
            .0
            .open_in_place(nonce, Aad::from(context), &mut plain)
            .map_err(|_| invalid())?
            .len();
        plain.truncate(len);
        Ok(plain)
    }
}

#[test]
fn authenticates_record_type_profile_and_migration() {
    let root = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let legacy = b"{\"peer\":\"test\"}".to_vec();
    let context = b"cache";
    assert!(
        Key::header(root.path(), legacy.clone(), context)
            .unwrap()
            .1
            .is_none()
    );
    let key = Key::writer(root.path()).unwrap();
    let sealed = key.protect(&legacy, context).unwrap();
    assert_ne!(sealed, key.protect(&legacy, context).unwrap());
    assert_eq!(
        Key::header(root.path(), sealed.clone(), context).unwrap().0,
        legacy
    );
    assert!(Key::header(root.path(), sealed.clone(), b"live").is_err());
    assert!(Key::header(root.path(), legacy, context).is_err());
    assert!(Key::header(other.path(), sealed.clone(), context).is_err());
    Key::writer(other.path()).unwrap();
    assert!(Key::header(other.path(), sealed, context).is_err());
}
