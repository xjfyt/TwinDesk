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
    // Old profiles elected by ID when both credentials existed. Remember
    // the actual dialler only after a successful authenticated login.
    #[serde(default)]
    pub last_guest: Option<bool>,
    // An explicit serial session never arms a network dial on restart.
    #[serde(default)]
    pub last_usb: bool,
}

impl Peer {
    pub(super) fn binding(&self) -> [u8; 32] {
        // Addresses, role and display name can change without a new pairing.
        let mut data = b"TwinDesk.local-pair.v1".to_vec();
        data.extend(self.token_hash.unwrap_or_default());
        data.extend(
            self.pin
                .as_ref()
                .map(|p| sha256(p.token.as_bytes()))
                .unwrap_or_default(),
        );
        data.extend(self.id.as_bytes());
        sha256(&data)
    }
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
    machine: bool,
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
            machine: false,
        })
    }

    pub fn is_machine(&self) -> bool {
        self.machine
    }

    #[cfg(windows)]
    pub fn machine(base: &Path) -> Result<Self> {
        // Only the service-created snapshot. Never generate an identity, use
        // a user profile or accept pairing at the sign-in screen.
        let path = base.join("identity").join("session.bin");
        for p in [base, path.parent().unwrap(), &path] {
            check_permissions(&fs::symlink_metadata(p)?)?;
        }
        let mut bytes = Vec::new();
        File::open(&path)?
            .take(MAX_PROFILE + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= MAX_PROFILE, "机器授权过大");
        let mut data = dpapi(bytes, false)?;
        let profile = serde_json::from_slice::<Profile>(&data);
        data.fill(0);
        let profile = profile?;
        let peer = profile.peer.as_ref().context("需要先配对设备")?;
        ensure!(
            Uuid::parse_str(&profile.id).is_ok()
                && crate::valid_id(&peer.id)
                && peer.id != profile.id
                && (peer.token_hash.is_some() || peer.pin.is_some()),
            "机器授权无效"
        );
        Ok(Self {
            path,
            fp: sha256(&profile.cert),
            profile,
            machine: true,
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
        if self.machine {
            ensure!(self.peer().is_some_and(|p| p.id == id), "设备身份不符");
            return Ok(());
        }
        let mut peer = self.peer().cloned().unwrap_or_else(|| Peer {
            id: id.to_owned(),
            name: String::new(),
            pin: None,
            token_hash: None,
            last_guest: None,
            last_usb: false,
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
        ensure!(!self.machine, "只能在本机桌面撤销机器授权");
        // Revoke in memory even if the disk is full. A later Forget can retry the write.
        self.profile.peer = None;
        self.profile
            .write(&self.path, false)
            .context("未能从磁盘删除配对信息，请重试")
    }
}

/// The Windows manager opens the one-use request under the same account.
/// Neither the request nor the desktop handles a Windows password.
#[cfg(windows)]
pub fn stage_enrollment(dir: &Path, request: &[u8]) -> Result<tempfile::TempPath> {
    ensure!(request.len() <= 4096, "登记请求过大");
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(&dpapi(request.to_vec(), true)?)?;
    file.as_file().sync_all()?;
    Ok(file.into_temp_path())
}

/// Called only from the local administration flow. The manager copies the
/// `identity` directory to its ACL-protected machine directory after approval.
#[cfg(windows)]
pub fn stage_machine(dir: &Path) -> Result<tempfile::TempDir> {
    let store = Store::open(dir)?;
    let peer = store.peer().context("启用登录屏幕前请先配对设备")?;
    ensure!(
        peer.token_hash.is_some() || peer.pin.is_some(),
        "需要有效配对"
    );
    let stage = tempfile::Builder::new().prefix("login-").tempdir_in(dir)?;
    let identity = stage.path().join("identity");
    fs::create_dir(&identity)?;
    let sealed = protect(serde_json::to_vec(&store.profile)?, true, true)?;
    let mut file = File::create_new(identity.join("session.bin"))?;
    file.write_all(&sealed)?;
    file.sync_all()?;
    Ok(stage)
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
fn dpapi(bytes: Vec<u8>, seal: bool) -> Result<Vec<u8>> {
    protect(bytes, seal, false)
}

#[cfg(windows)]
fn protect(mut bytes: Vec<u8>, seal: bool, machine: bool) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN,
            CryptProtectData, CryptUnprotectData,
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
        let ok = if seal {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN
                    | if machine {
                        CRYPTPROTECT_LOCAL_MACHINE
                    } else {
                        0
                    },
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
        bytes.fill(0);
        ensure!(
            ok != 0 && !output.pbData.is_null(),
            "无法使用当前 Windows 账户保护或读取身份文件"
        );
        let returned = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let copy = returned.to_vec();
        returned.fill(0);
        LocalFree(output.pbData.cast());
        Ok(copy)
    }
}

#[test]
fn machine_snapshot_never_arms_the_desktop_dialler() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    store
        .remember("peer", |p| {
            p.pin = Some(Pin {
                fp: [0; 32],
                token: "ab".repeat(32),
                address: Some("10.0.0.2:47800".parse().unwrap()),
            });
        })
        .unwrap();
    assert!(super::Recovery::new(&store, true).deadline().is_some());
    store.machine = true;
    let mut r = super::Recovery::new(&store, true);
    r.enable(true);
    assert!(r.deadline().is_none());
}

#[test]
fn same_machine_new_pairing_does_not_inherit_the_outbox() {
    let mut peer = Peer {
        id: "test-peer".into(),
        name: String::new(),
        pin: None,
        token_hash: Some([1; 32]),
        last_guest: None,
        last_usb: false,
    };
    let original = peer.binding();
    peer.name = "renamed".into();
    peer.last_guest = Some(true);
    assert_eq!(peer.binding(), original);
    peer.token_hash = Some([2; 32]);
    assert_ne!(peer.binding(), original);
    peer.pin = Some(Pin {
        fp: [0; 32],
        token: "ab".repeat(32),
        address: None,
    });
    let guest = peer.binding();
    let pin = peer.pin.as_mut().unwrap();
    pin.address = Some("10.0.0.2:47800".parse().unwrap());
    assert_eq!(peer.binding(), guest);
    peer.pin.as_mut().unwrap().token = "cd".repeat(32);
    assert_ne!(peer.binding(), guest);
}
