//! The v1 file.chunk fallback used after file.accept. The session owns
//! authorization and selects the destination; a wire ID is never a path.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read, Write},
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
    mut source: impl Read,
    id: &str,
    size: u64,
    mut emit: impl FnMut(Frame) -> io::Result<()>,
) -> io::Result<()> {
    if size > MAX_SIZE {
        return Err(invalid("file too large"));
    }
    let mut buf = vec![0; CHUNK];
    let mut hash = Sha256::new();
    let mut remaining = size;
    let mut seq = 0;
    while remaining > 0 {
        let n = remaining.min(CHUNK as u64) as usize;
        source.read_exact(&mut buf[..n])?;
        hash.update(&buf[..n]);
        emit(Frame::Chunk {
            id: id.to_owned(),
            seq,
            data: STANDARD.encode(&buf[..n]),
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
        let file =
            NamedTempFile::new_in(target.parent().ok_or_else(|| invalid("missing parent"))?)?;
        Ok(Self {
            id,
            remaining: size,
            seq: 0,
            hash: Sha256::new(),
            file,
            target,
        })
    }

    /// Some = awaiting another frame; None = verified and published.
    pub fn receive(mut self, frame: Frame) -> io::Result<Option<Self>> {
        match frame {
            Frame::Chunk { id, seq, data } => {
                if id != self.id || seq != self.seq || data.len() > CHUNK.div_ceil(3) * 4 {
                    return Err(invalid("unexpected chunk"));
                }
                let bytes = STANDARD
                    .decode(data)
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
                self.file
                    .persist_noclobber(self.target)
                    .map_err(|e| e.error)?;
                Ok(None)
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
