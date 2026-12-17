//! Identity and the two independent v1 credentials for a single peer.
use anyhow::{Context, Result, anyhow, ensure};
use aws_lc_rs::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use uuid::Uuid;

const MAX_PROFILE: u64 = 64 * 1024;

pub(super) fn sha256(bytes: &[u8]) -> [u8; 32] {
    digest(&SHA256, bytes).as_ref().try_into().expect("SHA-256")
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Pin {
    pub fp: [u8; 32],
    pub token: String,
    #[serde(default)]
    pub address: Option<std::net::SocketAddrV4>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Peer {
    pub id: String,
    #[serde(default)]
    pub name: String,
    // Dialling this peer requires its pinned certificate and the issued bearer token.
    pub pin: Option<Pin>,
    // Accepting this peer requires only the hash of the token we issued.
    pub token_hash: Option<[u8; 32]>,
}

#[derive(Serialize, Deserialize)]
struct Profile {
    id: String,
    cert: Vec<u8>,
    key: Vec<u8>,
    peer: Option<Peer>,
}

pub(super) struct Store {
    path: PathBuf,
    profile: Profile,
    pub fp: [u8; 32],
}

impl Store {
    pub fn open(base: &Path) -> Result<Self> {
        // Use a dedicated private directory: `base` may contain other app settings.
        let dir = base.join("session-v1");
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .recursive(true)
            .create(&dir)
            .context("无法创建会话目录")?;
        let meta = fs::symlink_metadata(&dir).context("无法读取会话目录")?;
        ensure!(meta.is_dir(), "会话目录无效");
        check_permissions(&meta)?;

        let path = dir.join("profile");
        let profile = match fs::symlink_metadata(&path) {
            Ok(meta) => {
                ensure!(meta.is_file(), "身份文件无效");
                check_permissions(&meta)?;
                let mut bytes = Vec::new();
                File::open(&path)
                    .context("无法打开身份文件")?
                    .take(MAX_PROFILE + 1)
                    .read_to_end(&mut bytes)
                    .context("无法读取身份文件")?;
                ensure!(bytes.len() as u64 <= MAX_PROFILE, "身份文件过大");
                #[cfg(windows)]
                let bytes = dpapi(bytes, false)?;
                // Never replace corrupt, inaccessible or undecryptable credentials.
                let p: Profile =
                    serde_json::from_slice(&bytes).map_err(|_| anyhow!("身份文件已损坏"))?;
                ensure!(Uuid::parse_str(&p.id).is_ok(), "本机身份无效");
                if let Some(peer) = &p.peer {
                    ensure!(!peer.id.is_empty() && peer.id != p.id, "配对身份无效");
                    if let Some(pin) = &peer.pin {
                        ensure!(
                            pin.token.len() == 64 && hex::decode(&pin.token).is_ok(),
                            "配对凭据无效"
                        );
                    }
                }
                p
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let identity = rcgen::generate_simple_self_signed(vec!["twindesk.local".into()])
                    .context("无法生成本机证书")?;
                let p = Profile {
                    id: Uuid::new_v4().to_string(),
                    cert: identity.cert.der().to_vec(),
                    key: identity.signing_key.serialize_der(),
                    peer: None,
                };
                p.write(&path, true).context("无法保存本机身份")?;
                p
            }
            Err(e) => return Err(e).context("无法访问身份文件"),
        };
        Ok(Self {
            path,
            fp: sha256(&profile.cert),
            profile,
        })
    }

    pub fn id(&self) -> &str {
        &self.profile.id
    }

    pub fn identity(&self) -> (&[u8], &[u8]) {
        (&self.profile.cert, &self.profile.key)
    }

    pub fn peer(&self) -> Option<&Peer> {
        self.profile.peer.as_ref()
    }

    pub fn remember(&mut self, id: &str, update: impl FnOnce(&mut Peer)) -> Result<()> {
        let mut peer = self.peer().cloned().unwrap_or_else(|| Peer {
            id: id.to_owned(),
            name: String::new(),
            pin: None,
            token_hash: None,
        });
        ensure!(
            peer.id == id && self.id() != id,
            "设备身份不符，请先忘记原配对"
        );
        update(&mut peer);
        let previous = self.profile.peer.replace(peer);
        if let Err(err) = self.profile.write(&self.path, false) {
            self.profile.peer = previous;
            return Err(err).context("无法保存配对信息");
        }
        Ok(())
    }

    pub fn forget(&mut self) -> Result<()> {
        // Revoke in memory even if the disk is full. A later Forget can retry the write.
        self.profile.peer = None;
        self.profile
            .write(&self.path, false)
            .context("未能从磁盘删除配对信息，请重试")
    }
}

impl Profile {
    fn write(&self, path: &Path, first: bool) -> Result<()> {
        let bytes = serde_json::to_vec(self)?;
        #[cfg(windows)]
        let bytes = dpapi(bytes, true)?;
        let mut tmp = NamedTempFile::new_in(path.parent().context("身份文件路径无效")?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tmp.as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        if first {
            tmp.persist_noclobber(path)?;
        } else {
            tmp.persist(path)?;
        }
        Ok(())
    }
}

#[cfg(unix)]
fn check_permissions(meta: &fs::Metadata) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid takes no arguments and has no preconditions.
    let owner = unsafe { libc::geteuid() };
    ensure!(
        meta.uid() == owner && meta.mode() & 0o077 == 0 && (!meta.is_file() || meta.nlink() == 1),
        "会话目录或身份文件权限不安全"
    );
    Ok(())
}

#[cfg(windows)]
fn check_permissions(meta: &fs::Metadata) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    ensure!(
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "身份路径不能是重解析点"
    );
    Ok(())
}

#[cfg(windows)]
fn dpapi(mut bytes: Vec<u8>, protect: bool) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input lives through the synchronous call; on success DPAPI returns
    // cbData bytes in a LocalAlloc buffer, which we copy before releasing it.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        ensure!(
            ok != 0 && !output.pbData.is_null(),
            "无法使用当前 Windows 账户保护或读取身份文件"
        );
        let copy = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(copy)
    }
}
