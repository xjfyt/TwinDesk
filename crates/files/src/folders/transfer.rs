use super::*;
use base64_simd::STANDARD;
use disk::Item;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
};
use tempfile::NamedTempFile;

const BLOCK: usize = 64 * 1024;
// 1 GiB / 512 KiB * 32 bytes, base64-encoded, fits in a single GET.
pub(super) const REGION: usize = 512 * 1024;
const MAX_DIGESTS: usize = (MAX_FILE as usize / REGION) * 32;

pub(super) struct Upload {
    pub id: String,
    pub entry: Entry,
    pub sync: bool,
    pub sent: bool,
    pub at: Instant,
    file: File,
    seq: u64,
    acked: u64,
    same: Vec<bool>,
    scratch: Vec<u8>,
    hash: Sha256,
    remaining: u64,
}

impl Upload {
    pub fn new(id: String, root: &Path, item: &Item, sync: bool) -> Result<Self> {
        Ok(Self {
            id,
            entry: item.entry.clone(),
            sync,
            sent: false,
            at: Instant::now(),
            file: item.open(root)?,
            seq: 0,
            acked: 0,
            same: Vec::new(),
            scratch: Vec::new(),
            hash: Sha256::new(),
            remaining: item.entry.size,
        })
    }

    pub fn compare_blocks(&mut self, item: &Item, encoded: &str) {
        if !self.sync || encoded.is_empty() || encoded.len() > MAX_DIGESTS.div_ceil(3) * 4 {
            return;
        }
        let Ok(raw) = STANDARD.decode_to_vec(encoded) else {
            return;
        };
        if raw.len() > MAX_DIGESTS || !raw.len().is_multiple_of(32) {
            return;
        }
        self.same = item
            .blocks
            .iter()
            .zip(raw.as_chunks::<32>().0)
            .map(|(a, b)| a == b)
            .collect();
    }

    pub fn credit(&mut self, received: u64) {
        if received > self.acked && received <= self.seq {
            self.acked = received;
        }
    }

    pub fn writable(&self) -> bool {
        !self.sent && self.seq - self.acked < 8
    }

    pub fn next(&mut self) -> Result<Message> {
        self.at = Instant::now();
        let id = self.id.clone();
        if self.remaining == 0 {
            ensure!(self.file.read(&mut [0])? == 0, "文件大小已变化");
            let sha256 = format!("{:x}", self.hash.clone().finalize());
            ensure!(!self.sync || sha256 == self.entry.hash, "同步源文件已变化");
            self.sent = true;
            return Ok(Message::End { id, sha256 });
        }
        let seq = self.seq;
        let offset = self.entry.size - self.remaining;
        let same = offset.is_multiple_of(REGION as u64)
            && self.remaining >= REGION as u64
            && self.same.get(offset as usize / REGION) == Some(&true);
        let len = if same { REGION } else { BLOCK };
        let n = self.remaining.min(len as u64) as usize;
        // Grow at most to one reuse region, even if the peer alternates
        // ordinary chunks and references. Never send an old buffer tail.
        if self.scratch.len() < n {
            self.scratch.resize(n, 0);
        }
        let buf = &mut self.scratch[..n];
        self.file.read_exact(buf)?;
        self.hash.update(&*buf);
        self.seq += 1;
        self.remaining -= n as u64;
        if same {
            return Ok(Message::Reuse { id, seq });
        }
        Ok(Message::Chunk {
            id,
            seq,
            data: STANDARD.encode_to_string(buf),
        })
    }
}

pub(super) struct Download {
    pub id: String,
    pub entry: Entry,
    pub sync: bool,
    pub at: Instant,
    root: PathBuf,
    local: Option<Item>,
    temp: NamedTempFile,
    seq: u64,
    hash: Sha256,
    remaining: u64,
    finished: bool,
    check: Option<(File, u64, Sha256)>,
    basis: Option<File>,
    pub reused: u64,
    pub keep_versions: bool,
    backup: Option<NamedTempFile>,
    scratch: Vec<u8>,
}

impl Download {
    pub fn new(root: PathBuf, entry: Entry, local: Option<&Item>, sync: bool) -> Result<Self> {
        ensure!(!entry.dir && disk::valid_entry(&entry, sync), "无效文件");
        paths::check_root(&root)?;
        Ok(Self {
            id: token(),
            at: Instant::now(),
            temp: NamedTempFile::new_in(&root)?,
            local: local.cloned().map(|mut old| {
                // Different files both claimed as unchanged have no reliable
                // common base. Preserve both just like concurrent edits.
                old.entry.changed |= !entry.changed;
                old
            }),
            root,
            seq: 0,
            hash: Sha256::new(),
            remaining: entry.size,
            entry,
            sync,
            finished: false,
            check: None,
            basis: None,
            reused: 0,
            keep_versions: false,
            backup: None,
            scratch: Vec::new(),
        })
    }

    pub fn signatures(&mut self) -> Option<String> {
        let old = self.local.as_ref()?;
        let count = old.blocks.len().min(self.entry.size as usize / REGION);
        if !self.sync || count == 0 {
            return None;
        }
        self.basis = Some(old.open(&self.root).ok()?);
        Some(STANDARD.encode_to_string(old.blocks[..count].as_flattened()))
    }

    pub fn incremental(&self) -> bool {
        self.basis.is_some()
    }

    /// A reference always means exactly the next aligned block. A peer
    /// cannot supply a local offset, a length, or another file's path.
    pub fn reuse(&mut self, seq: u64) -> Result<()> {
        let offset = self.entry.size - self.remaining;
        ensure!(
            !self.finished
                && self.seq == seq
                && offset.is_multiple_of(REGION as u64)
                && self.remaining >= REGION as u64
        );
        let old = self
            .local
            .as_ref()
            .ok_or_else(|| anyhow!("缺少本机基准文件"))?;
        let expected = old
            .blocks
            .get(offset as usize / REGION)
            .ok_or_else(|| anyhow!("块偏移无效"))?;
        let basis = self
            .basis
            .as_mut()
            .ok_or_else(|| anyhow!("未协商增量同步"))?;
        let mut buf = std::mem::take(&mut self.scratch);
        buf.resize(REGION, 0);
        basis.seek(SeekFrom::Start(offset))?;
        basis.read_exact(&mut buf)?;
        let actual: [u8; 32] = Sha256::digest(&buf).into();
        ensure!(actual == *expected, "本机基准文件已改变");
        self.append(&buf)?;
        self.scratch = buf;
        self.reused += REGION as u64;
        Ok(())
    }

    pub fn write(&mut self, seq: u64, data: String) -> Result<()> {
        ensure!(!self.finished && self.seq == seq && data.len() <= BLOCK.div_ceil(3) * 4);
        let mut encoded = data.into_bytes();
        let bytes = STANDARD.decode_inplace(&mut encoded)?;
        ensure!(!bytes.is_empty() && bytes.len() == self.remaining.min(BLOCK as u64) as usize);
        self.append(bytes)
    }

    fn append(&mut self, bytes: &[u8]) -> Result<()> {
        self.temp.write_all(bytes)?;
        self.hash.update(bytes);
        self.seq += 1;
        self.remaining -= bytes.len() as u64;
        self.at = Instant::now();
        Ok(())
    }

    pub fn finish(&mut self, sha256: String) -> Result<()> {
        ensure!(
            !self.finished
                && self.remaining == 0
                && (!self.sync || self.entry.hash == sha256)
                && sha256 == format!("{:x}", self.hash.clone().finalize())
        );
        self.temp.as_file().sync_all()?;
        // Windows may deny atomic replacement while our basis handle is
        // open. Reopen via Item::open for the final independent check.
        self.basis = None;
        self.finished = true;
        // Check the actual current content, not just mtime, before replacing
        // any version previously observed as a common ancestor.
        if let Some(old) = &self.local
            && !old.entry.changed
        {
            self.check = Some((old.open(&self.root)?, old.entry.size, Sha256::new()));
            if self.keep_versions {
                self.backup = Some(NamedTempFile::new_in(&self.root)?);
            }
        }
        Ok(())
    }

    pub fn into_verified_file(self) -> Result<File> {
        ensure!(self.finished && !self.sync && self.check.is_none());
        let (file, path) = self.temp.into_parts();
        path.close()?;
        Ok(file)
    }

    pub fn checking(&self) -> bool {
        self.check.is_some()
    }

    pub fn ready(&mut self) -> bool {
        if let Some((file, remaining, hash)) = &mut self.check {
            let n = (*remaining).min(256 * 1024) as usize;
            self.scratch.resize(n, 0);
            let buf = &mut self.scratch;
            if file.read_exact(buf).is_err()
                || self
                    .backup
                    .as_mut()
                    .is_some_and(|backup| backup.write_all(buf).is_err())
            {
                self.local.as_mut().unwrap().entry.changed = true;
                self.check = None;
                return true;
            }
            hash.update(buf);
            *remaining -= n as u64;
            self.at = Instant::now();
            if *remaining != 0 {
                return false;
            }
            let old = self.local.as_mut().unwrap();
            old.entry.changed = old.entry.hash != format!("{:x}", hash.clone().finalize());
            self.check = None;
        }
        self.finished
    }

    pub fn publish(self) -> Result<(PathBuf, bool)> {
        ensure!(self.finished && self.check.is_none(), "文件尚未校验");
        paths::check_root(&self.root)?;
        let rel = paths::relative(&self.entry.path).ok_or_else(|| anyhow!("无效文件名"))?;
        let name = rel.file_name().unwrap().to_str().unwrap();
        if !self.sync {
            let target =
                paths::Tree::default().target(&self.root, Path::new(name), &Default::default())?;
            self.temp.persist_noclobber(&target)?;
            return Ok((target, false));
        }
        let mut parent = self.root.clone();
        for part in rel.parent().unwrap() {
            parent.push(part);
            paths::check_parent(&self.root, &parent)?;
            match fs::create_dir(&parent) {
                Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e.into()),
                _ => {}
            }
            paths::check_parent(&self.root, &parent.join("child"))?;
            ensure!(parent.canonicalize()? == parent, "目录别名冲突");
        }
        let target = parent.join(name);
        paths::check_parent(&self.root, &target)?;
        if let Some(old) = self.local {
            old.open(&self.root)?;
            if old.entry.changed {
                let suffix = format!(" (冲突-{})", &token()[..12]);
                let split = name.rfind('.').unwrap_or(name.len());
                let mut conflict = format!("{}{}{}", &name[..split], suffix, &name[split..]);
                if conflict.len() > 255 {
                    conflict = format!("冲突-{}", token());
                }
                let copy = parent.join(conflict);
                ensure!(
                    matches!(copy.symlink_metadata(), Err(e) if e.kind() == ErrorKind::NotFound)
                );
                fs::rename(&target, &copy)?;
                // Even if publication now fails, the original still exists
                // under a visible name and is picked up on the next scan.
                self.temp.persist_noclobber(&target)?;
                return Ok((target, true));
            }
            if let Some(backup) = self.backup {
                backup.as_file().sync_all()?;
                backup.persist_noclobber(old.archive_target(&self.root)?)?;
                old.open(&self.root)?;
            }
            self.temp.persist(&target)?;
        } else {
            // Includes equivalent case/normalization names on macOS/Windows.
            self.temp.persist_noclobber(&target)?;
        }
        Ok((target, false))
    }
}
