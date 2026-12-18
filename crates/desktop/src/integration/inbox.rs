//! A single local handoff slot. No URL handler, listening port, or command
//! language. A live desktop owns the lock; never replay a previous run's slot.
use std::{
    env,
    fs::{self, File, TryLockError},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::Duration,
};

const MAX_BYTES: usize = 512 * 1024;
const SLOT: &str = "selection";
const LOCK: &str = "receiver.lock";

#[cfg(unix)]
fn private(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    meta.uid() == unsafe { geteuid() } && meta.mode() & 0o077 == 0
}

// Unlike Unix mode bits, a profile's inherited Windows ACL can be broadened.
// Also seal the handoff for this logon user, with purpose-specific entropy.
#[cfg(windows)]
fn protect(mut data: Vec<u8>, seal: bool) -> io::Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_mut_ptr(),
    };
    let mut purpose = *b"TwinDesk:LocalSelection:1";
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: purpose.len() as u32,
        pbData: purpose.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // DPAPI borrows both inputs synchronously and returns a LocalAlloc block.
    unsafe {
        let ok = if seal {
            CryptProtectData(
                &input,
                null(),
                &entropy,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                &entropy,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 || output.pbData.is_null() {
            return Err(io::Error::last_os_error());
        }
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(bytes)
    }
}

fn valid(path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    #[cfg(windows)]
    if !matches!(
        path.components().next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_))
    ) || text[2..].contains([':', '"'])
    {
        return false;
    }
    path.is_absolute()
        && path.file_name().is_some()
        && !path.components().any(|c| c == Component::ParentDir)
        && !text.starts_with("//")
        && !text.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

fn decode(data: &[u8]) -> Option<Vec<PathBuf>> {
    if data.len() > MAX_BYTES {
        return None;
    }
    let records = std::str::from_utf8(data).ok()?.strip_suffix('\0')?;
    let mut paths = Vec::new();
    for name in records.split('\0') {
        if paths.len() == 10_000 || !valid(Path::new(name)) {
            return None;
        }
        paths.push(PathBuf::from(name));
    }
    Some(paths)
}

pub(super) fn arguments() -> Option<Vec<u8>> {
    let mut args = env::args_os().skip(1);
    if args.next()? != "--send-files" {
        return None;
    }
    #[cfg(target_os = "linux")]
    let mut args = args.peekable();
    #[cfg(target_os = "linux")]
    if args.next_if(|arg| arg == "--from-folder").is_some() {
        // Nautilus supplies relative names. Resolve them in the launching
        // process before forwarding to an instance with a different cwd.
        return encode(args, Some(&env::current_dir().ok()?));
    }
    encode(args, None)
}

fn encode(paths: impl Iterator<Item = std::ffi::OsString>, base: Option<&Path>) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    for path in paths {
        if path.is_empty() {
            return None;
        }
        let path = match base {
            Some(dir) if Path::new(&path).is_relative() => {
                Path::new(&path).file_name()?;
                dir.join(path)
            }
            _ => PathBuf::from(path),
        };
        let bytes = path.to_str()?.as_bytes();
        if data.len() + bytes.len() >= MAX_BYTES {
            return None;
        }
        data.extend_from_slice(bytes);
        data.push(0);
    }
    decode(&data)?;
    Some(data)
}

fn directory() -> io::Result<PathBuf> {
    // Never use the (possibly shared or network-mounted) receive directory.
    let root = dirs::data_local_dir()
        .filter(|root| root.is_absolute())
        .ok_or_else(|| io::Error::other("未找到本机用户目录"))?;
    let dir = root.join("TwinDesk-Rust").join("shell");
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(&dir)?;
    let meta = dir.symlink_metadata()?;
    #[cfg(unix)]
    let private = private(&meta);
    #[cfg(windows)]
    let private = {
        use std::os::windows::fs::MetadataExt;
        // LocalAppData inherits the profile ACL; reject redirected junctions.
        valid(&dir) && meta.file_attributes() & 0x400 == 0
    };
    if !meta.is_dir() || !private {
        return Err(io::Error::other("本机分享目录权限异常"));
    }
    Ok(dir)
}

fn lock(dir: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(LOCK))
}

pub(super) fn forward(data: &[u8]) -> io::Result<bool> {
    post(&directory()?, data)
}

fn post(dir: &Path, data: &[u8]) -> io::Result<bool> {
    let owner = lock(dir)?;
    match owner.try_lock() {
        Ok(()) => return Ok(false), // cold start: keep argv in this process
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(error)) => return Err(error),
    }
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(windows)]
    let data = &protect(data.to_vec(), true)?;
    tmp.write_all(data)?;
    tmp.persist_noclobber(dir.join(SLOT)).map_err(|e| e.error)?;
    Ok(true)
}

pub(super) struct Inbox {
    _owner: File,
    slot: PathBuf,
}

impl Inbox {
    pub(super) fn open() -> io::Result<Self> {
        Self::at(&directory()?)
    }

    fn at(dir: &Path) -> io::Result<Self> {
        let owner = lock(dir)?;
        owner.try_lock()?;
        let slot = dir.join(SLOT);
        match fs::remove_file(&slot) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        Ok(Self {
            _owner: owner,
            slot,
        })
    }

    pub(super) fn take(&self) -> Option<Vec<PathBuf>> {
        let meta = self.slot.symlink_metadata().ok()?;
        let read = || {
            #[cfg(unix)]
            if !private(&meta) {
                return None;
            }
            if !meta.is_file() || meta.modified().ok()?.elapsed().ok()? > Duration::from_secs(10) {
                return None;
            }
            let mut data = Vec::new();
            let limit = MAX_BYTES + 4096; // space for the DPAPI envelope
            File::open(&self.slot)
                .ok()?
                .take(limit as u64 + 1)
                .read_to_end(&mut data)
                .ok()?;
            if data.len() > limit {
                return None;
            }
            #[cfg(windows)]
            let data = protect(data, false).ok()?;
            decode(&data)
        };
        let result = read();
        fs::remove_file(&self.slot).ok()?;
        result
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.slot);
    }
}

pub(super) fn initial() -> Option<Vec<PathBuf>> {
    decode(&arguments()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn resolve_only_explicit_file_manager_selections() {
        let folder = Path::new("/home/test");
        let names = || ["-a ' b", "/other"].into_iter().map(Into::into);
        assert!(encode(names(), None).is_none());
        assert_eq!(
            decode(&encode(names(), Some(folder)).unwrap()).unwrap(),
            [folder.join("-a ' b"), PathBuf::from("/other")]
        );
        for name in ["../bad", ".", "", "//remote/share", "a\nb"] {
            assert!(encode(std::iter::once(name.into()), Some(folder)).is_none());
        }
    }

    #[test]
    fn cold_start_replay_and_busy_slot() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let name = dir.join("中文 ' $a & b");
        let data = format!("{}\0", name.display());
        assert!(!post(dir, data.as_bytes()).unwrap());
        fs::write(dir.join(SLOT), &data).unwrap();
        let inbox = Inbox::at(dir).unwrap();
        assert!(inbox.take().is_none());
        assert!(Inbox::at(dir).is_err());
        assert!(post(dir, data.as_bytes()).unwrap());
        assert!(post(dir, b"garbage").is_err());
        assert_eq!(inbox.take(), Some(vec![name]));
        assert!(inbox.take().is_none());
    }

    #[test]
    fn never_accept_a_partial_or_ambiguous_selection() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path().display();
        for bad in [
            "",
            "--login",
            "relative",
            "//host/share",
            "a\nb",
            "a\u{202e}exe",
            "../key",
        ] {
            let path = if matches!(bad, "a\nb" | "a\u{202e}exe" | "../key") {
                format!("{prefix}/{bad}")
            } else {
                bad.to_owned()
            };
            assert!(decode(format!("{prefix}\0{path}\0").as_bytes()).is_none());
        }
        assert!(decode(format!("{prefix}").as_bytes()).is_none());
        assert!(decode(format!("{prefix}\0").repeat(10_001).as_bytes()).is_none());
    }
}
