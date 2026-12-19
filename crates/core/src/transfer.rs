//! The v1 file.chunk fallback used after file.accept. The session owns
//! authorization and selects the destination; a wire ID is never a path.
use base64_simd::STANDARD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const CHUNK: usize = 64 * 1024;
const MAX_SIZE: u64 = 16 * 1024_u64.pow(4);

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum Frame {
    #[serde(rename = "file.chunk")]
    Chunk { id: String, seq: u64, data: String },
    #[serde(rename = "file.end")]
    End { id: String, sha256: String },
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

/// The writer provides backpressure and may cancel by returning an error.
pub fn stream(
    source: impl Read,
    id: &str,
    size: u64,
    emit: impl FnMut(Frame) -> io::Result<()>,
) -> io::Result<()> {
    stream_from(source, id, size, None, || true, emit)
}

/// Re-read the skipped prefix locally. Never emit a suffix for a mismatching
/// checkpoint. Sequence numbers are scoped to this offer, the SHA to the file.
pub fn stream_from(
    mut source: impl Read,
    id: &str,
    size: u64,
    prefix: Option<(u64, &str)>,
    active: impl Fn() -> bool,
    mut emit: impl FnMut(Frame) -> io::Result<()>,
) -> io::Result<()> {
    if size > MAX_SIZE {
        return Err(invalid("file too large"));
    }
    let mut buf = vec![0; CHUNK];
    let mut hash = Sha256::new();
    let mut remaining = size;
    if let Some((offset, digest)) = prefix {
        if offset == 0 || offset > size {
            return Err(invalid("invalid offset"));
        }
        read_prefix(&mut source, &mut io::sink(), offset, &mut hash, active)?;
        if digest != format!("{:x}", hash.clone().finalize()) {
            return Err(invalid("prefix mismatch"));
        }
        remaining -= offset;
    }
    let mut seq = 0;
    while remaining > 0 {
        let n = remaining.min(CHUNK as u64) as usize;
        source.read_exact(&mut buf[..n])?;
        hash.update(&buf[..n]);
        emit(Frame::Chunk {
            id: id.to_owned(),
            seq,
            data: STANDARD.encode_to_string(&buf[..n]),
        })?;
        seq += 1;
        remaining -= n as u64;
    }
    if source.read(&mut buf[..1])? != 0 {
        return Err(invalid("file grew"));
    }
    emit(Frame::End {
        id: id.to_owned(),
        sha256: format!("{:x}", hash.finalize()),
    })
}

fn read_prefix(
    source: &mut impl Read,
    target: &mut impl Write,
    mut bytes: u64,
    hash: &mut Sha256,
    active: impl Fn() -> bool,
) -> io::Result<()> {
    let mut buf = vec![0; CHUNK];
    while bytes > 0 {
        if !active() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = bytes.min(CHUNK as u64) as usize;
        source.read_exact(&mut buf[..n])?;
        target.write_all(&buf[..n])?;
        hash.update(&buf[..n]);
        bytes -= n as u64;
    }
    Ok(())
}

/// No reusable staging pathname or final name is retained. Restore always
/// rehashes the prefix, including imports from the local restart cache.
pub struct Prefix {
    file: Box<dyn Read + Send>,
    bytes: u64,
    digest: String,
}

impl Prefix {
    /// A live journal may predate the last complete write. Admit only the
    /// checkpointed bytes, which are rehashed during restoration.
    pub fn interrupted(file: File, bytes: u64, digest: String) -> io::Result<Self> {
        if bytes == 0 || bytes > MAX_SIZE || file.metadata()?.len() < bytes {
            return Err(invalid("invalid interrupted checkpoint"));
        }
        Ok(Self {
            file: Box::new(file),
            bytes,
            digest,
        })
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub fn from_reader(
        file: impl Read + Send + 'static,
        bytes: u64,
        digest: String,
    ) -> io::Result<Self> {
        if bytes == 0 || bytes > MAX_SIZE {
            return Err(invalid("invalid checkpoint"));
        }
        Ok(Self {
            file: Box::new(file),
            bytes,
            digest,
        })
    }

    pub fn into_reader(self) -> impl Read {
        self.file.take(self.bytes)
    }

    pub fn write_to(self, target: &mut File) -> io::Result<()> {
        if io::copy(&mut self.file.take(self.bytes), target)? != self.bytes {
            return Err(invalid("incomplete checkpoint"));
        }
        Ok(())
    }

    /// The handle is positioned at the start of the binary payload.
    pub fn from_cache(mut file: File, bytes: u64, digest: String) -> io::Result<Self> {
        if bytes == 0
            || bytes > MAX_SIZE
            || file.metadata()?.len().checked_sub(file.stream_position()?) != Some(bytes)
        {
            return Err(invalid("invalid checkpoint"));
        }
        Ok(Self {
            file: Box::new(file),
            bytes,
            digest,
        })
    }
}

/// Temporary file in the target directory. On cancellation or any error the
/// temporary file is dropped; publish only a complete, verified file.
pub struct Incoming {
    id: String,
    remaining: u64,
    seq: u64,
    hash: Sha256,
    file: NamedTempFile,
    target: PathBuf,
}

impl Incoming {
    pub fn start(id: String, size: u64, target: PathBuf) -> io::Result<Self> {
        if size > MAX_SIZE {
            return Err(invalid("file too large"));
        }
        let file = tempfile::Builder::new()
            .prefix(".twindesk-receive-")
            .rand_bytes(24)
            .tempfile_in(target.parent().ok_or_else(|| invalid("missing parent"))?)?;
        Ok(Self {
            id,
            remaining: size,
            seq: 0,
            hash: Sha256::new(),
            file,
            target,
        })
    }

    /// The supervisor records the identity and digest, never a reusable
    /// final destination or a writable handle.
    pub fn interrupted(&self) -> (&Path, &File, String) {
        (
            self.file.path(),
            self.file.as_file(),
            format!("{:x}", self.hash.clone().finalize()),
        )
    }

    pub fn checkpoint(self) -> io::Result<Prefix> {
        let (mut file, path) = self.file.into_parts();
        path.close()?;
        let bytes = file.stream_position()?;
        file.rewind()?;
        Ok(Prefix {
            file: Box::new(file),
            bytes,
            digest: format!("{:x}", self.hash.finalize()),
        })
    }

    /// Rebuild in a fresh destination-local temp file. Check the actual
    /// cached bytes against the hash computed as they arrived on the wire.
    pub fn restore(
        mut self,
        mut prefix: Prefix,
        active: impl Fn() -> bool,
    ) -> io::Result<(Self, String)> {
        if self.seq != 0 || prefix.bytes == 0 || prefix.bytes > self.remaining {
            return Err(invalid("invalid checkpoint"));
        }
        read_prefix(
            &mut prefix.file,
            &mut self.file,
            prefix.bytes,
            &mut self.hash,
            active,
        )?;
        if prefix.digest != format!("{:x}", self.hash.clone().finalize()) {
            return Err(invalid("cache mismatch"));
        }
        self.remaining -= prefix.bytes;
        Ok((self, prefix.digest))
    }

    /// Some = awaiting another frame; None = verified and published.
    pub fn receive(self, frame: Frame) -> io::Result<Option<Self>> {
        self.receive_resolving(frame, || Ok(None))
    }

    /// Another session may publish the same name while this file is in flight.
    /// Keep the verified temp file and only accept a sibling from local policy.
    pub fn receive_resolving(
        self,
        frame: Frame,
        next_name: impl FnMut() -> io::Result<Option<PathBuf>>,
    ) -> io::Result<Option<Self>> {
        self.receive_with_receipt(frame, next_name, |_, _| ())
    }

    /// Bind local actions to the actual published handle, even if another
    /// process replaces the name immediately after publication.
    pub fn receive_with_receipt(
        mut self,
        frame: Frame,
        mut next_name: impl FnMut() -> io::Result<Option<PathBuf>>,
        saved: impl FnOnce(&Path, &File),
    ) -> io::Result<Option<Self>> {
        match frame {
            Frame::Chunk { id, seq, data } => {
                if id != self.id || seq != self.seq || data.len() > CHUNK.div_ceil(3) * 4 {
                    return Err(invalid("unexpected chunk"));
                }
                let bytes = STANDARD
                    .decode_to_vec(data)
                    .map_err(|_| invalid("invalid base64"))?;
                if bytes.is_empty() || bytes.len() > CHUNK || bytes.len() as u64 > self.remaining {
                    return Err(invalid("invalid chunk size"));
                }
                self.file.write_all(&bytes)?;
                self.hash.update(&bytes);
                self.seq += 1;
                self.remaining -= bytes.len() as u64;
                Ok(Some(self))
            }
            Frame::End { id, sha256 } => {
                if id != self.id
                    || self.remaining != 0
                    || sha256 != format!("{:x}", self.hash.finalize())
                {
                    return Err(invalid("file verification failed"));
                }
                self.file.as_file().sync_all()?;
                let mut retries = 0;
                loop {
                    let e = match self.file.persist_noclobber(&self.target) {
                        Ok(file) => {
                            saved(&self.target, &file);
                            return Ok(None);
                        }
                        Err(e) => e,
                    };
                    if e.error.kind() != io::ErrorKind::AlreadyExists || retries >= 4 {
                        return Err(e.error);
                    }
                    let Some(next) = next_name()? else {
                        return Err(e.error);
                    };
                    if next.parent() != self.target.parent() || next.file_name().is_none() {
                        return Err(invalid("destination directory changed"));
                    }
                    self.file = e.file;
                    self.target = next;
                    retries += 1;
                }
            }
        }
    }
}

/// Validate a drag manifest path before creating entries in a private staging
/// directory. Destination-specific renaming belongs to the platform adapter.
pub fn drag_path(relative: &str) -> io::Result<PathBuf> {
    if relative.encode_utf16().count() > 4000 {
        return Err(invalid("path too long"));
    }
    let mut path = PathBuf::new();
    for (depth, part) in relative.split('/').enumerate() {
        if depth >= 32
            || matches!(part, "" | "." | "..")
            || part.encode_utf16().count() > 255
            || part.contains(['\\', ':'])
            || part.chars().any(char::is_control)
            || Path::new(part).file_name() != Some(part.as_ref())
        {
            return Err(invalid("invalid drag path"));
        }
        path.push(part);
    }
    Ok(path)
}
