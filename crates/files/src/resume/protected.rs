//! Each record uses Windows user-scoped protection. Decrypt only on
//! demand in the restore worker, never materialize a second plaintext file.
use std::{
    fs::File,
    io::{self, Cursor, Read, Write},
};
use twindesk_core::{dpapi, transfer::Prefix};

const BLOCK: u64 = 1024 * 1024;
pub(super) const EXTRA: u64 = 4096;
pub(super) const OVERHEAD: u64 = super::MAX_PREFIX.div_ceil(BLOCK) * (4 + EXTRA);
pub(super) const HEADER: &[u8] = b"TwinDesk.Transfer.Cache.v1";
pub(super) const LIVE: &[u8] = b"TwinDesk.Transfer.Live.v1";

fn context(digest: &str, index: u64) -> String {
    format!("TwinDesk.Transfer.Block.v1:{digest}:{index}")
}

pub(super) fn write(prefix: Prefix, out: &mut File) -> io::Result<()> {
    let digest = prefix.digest().to_owned();
    let mut left = prefix.bytes();
    let mut input = prefix.into_reader();
    let mut buffer = vec![0; left.min(BLOCK) as usize];
    let mut index = 0;
    while left > 0 {
        let n = left.min(BLOCK);
        let data = &mut buffer[..n as usize];
        input.read_exact(data)?;
        let sealed = dpapi::protect(data, context(&digest, index).as_bytes())?;
        if sealed.len() as u64 > n + EXTRA {
            return Err(io::ErrorKind::InvalidData.into());
        }
        out.write_all(&(sealed.len() as u32).to_le_bytes())?;
        out.write_all(&sealed)?;
        left -= n;
        index += 1;
    }
    Ok(())
}

struct Reader {
    file: File,
    digest: String,
    index: u64,
    left: u64,
    plain: Cursor<Vec<u8>>,
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.plain.position() == self.plain.get_ref().len() as u64 && self.left > 0 {
            let expected = self.left.min(BLOCK);
            let mut size = [0; 4];
            self.file.read_exact(&mut size)?;
            let size = u32::from_le_bytes(size) as u64;
            if size == 0 || size > expected + EXTRA {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut block = vec![0; size as usize];
            self.file.read_exact(&mut block)?;
            let data = dpapi::unprotect(&block, context(&self.digest, self.index).as_bytes())?;
            if data.len() as u64 != expected
                || (expected == self.left && self.file.read(&mut [0])? != 0)
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            self.left -= expected;
            self.index += 1;
            self.plain = Cursor::new(data);
        }
        self.plain.read(buf)
    }
}

pub(crate) fn prefix(file: File, bytes: u64, digest: String) -> io::Result<Prefix> {
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let reader = Reader {
        file,
        digest: digest.clone(),
        index: 0,
        left: bytes,
        plain: Cursor::default(),
    };
    Prefix::from_reader(reader, bytes, digest)
}

#[test]
fn protected_prefix_is_streamed_and_rejects_damage() {
    use std::io::{Seek, SeekFrom};
    let bytes = BLOCK + 37;
    let digest = "ab".repeat(32);
    let data = vec![0x55; bytes as usize];
    let raw = Prefix::from_reader(Cursor::new(data.clone()), bytes, digest.clone()).unwrap();
    let mut file = tempfile::tempfile().unwrap();
    write(raw, &mut file).unwrap();
    file.rewind().unwrap();
    let mut encrypted = Vec::new();
    file.read_to_end(&mut encrypted).unwrap();
    assert!(!encrypted.windows(32).any(|s| s == &data[..32]));
    file.rewind().unwrap();
    let mut decoded = Vec::new();
    prefix(file.try_clone().unwrap(), bytes, digest.clone())
        .unwrap()
        .into_reader()
        .read_to_end(&mut decoded)
        .unwrap();
    assert_eq!(decoded, data);
    file.seek(SeekFrom::Start(60)).unwrap();
    file.write_all(&[encrypted[60] ^ 1]).unwrap();
    file.rewind().unwrap();
    assert!(
        prefix(file, bytes, digest)
            .unwrap()
            .into_reader()
            .read_exact(&mut [0])
            .is_err()
    );
}
