//! OLE WaitingStream reads a growing file by name. It polls until it exists,
//! and withholds its last byte until dragFile reports a verified checksum.
use crate::{
    Ports,
    manifest::{MAX_MESSAGE, Manifest},
};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use twindesk_core::transfer::Frame;

pub fn private_dir(parent: &Path) -> Result<TempDir> {
    tempfile::Builder::new()
        .prefix("twindesk-drag-")
        .tempdir_in(parent)
        .context("无法创建拖放暂存目录")
}

fn temp(root: &Path, index: usize) -> PathBuf {
    root.join(format!("{index}.part"))
}

pub struct Native {
    dirs: usize,
    pub receiving: Option<usize>,
    pub done: bool,
}

impl Native {
    pub fn new(_root: &Path, manifest: &Manifest) -> Result<Self> {
        Ok(Self {
            dirs: manifest.dirs.len(),
            receiving: None,
            done: false,
        })
    }

    pub fn start(&self, tag: &str, manifest: &Manifest, root: &Path) -> Result<Value> {
        let mut entries: Vec<_> = manifest
            .dirs
            .iter()
            .map(|d| json!({"rel":d, "dir":true, "size":0}))
            .collect();
        for (i, file) in manifest.list.iter().enumerate() {
            let path = temp(root, i);
            let path = path.to_str().context("无法识别拖放暂存目录")?;
            entries.push(json!({"rel":file.rel, "size":file.size, "temp":path}));
        }
        let names: Vec<_> = manifest
            .items
            .iter()
            .take(50)
            .map(|item| format!("{}{}", item.name, if item.dir { "/" } else { "" }))
            .collect();
        let message = json!({"cmd":"dragStart", "drag":tag, "names":names, "entries":entries});
        ensure!(
            serde_json::to_vec(&message)?.len() <= MAX_MESSAGE,
            "虚拟文件清单过大"
        );
        Ok(message)
    }

    pub fn writer(root: &Path, m: &Manifest, i: usize, id: String) -> Result<Writer> {
        Ok(Writer {
            id,
            file: File::create_new(temp(root, i)).context("无法创建虚拟文件")?,
            remaining: m.list[i].size,
            seq: 0,
            hash: Sha256::new(),
        })
    }

    pub fn verified(&mut self, i: usize, tag: &str, ports: &Ports) -> Result<()> {
        ports.helper(json!({"cmd":"dragFile", "drag":tag, "index":self.dirs+i, "state":"ok"}))?;
        self.receiving = None;
        Ok(())
    }

    pub fn delivered(&self, _file: usize) -> bool {
        // OLE reports only one result for the entire operation.
        false
    }

    pub fn abort(&self, tag: &str, ports: &Ports) {
        // dragCancel wakes the entire session, including async copies.
        // Mark the stream which failed verification or I/O too.
        if let Some(i) = self.receiving {
            let _ = ports.helper(json!({
                "cmd":"dragFile", "drag":tag, "index":self.dirs+i, "state":"failed"
            }));
        }
    }
}

// transfer::Incoming keeps its temporary filename private until End.
// WaitingStream times out after 120 s without visible progress, so Windows
// needs a named, append-only sink implementing the same Frame checks.
pub struct Writer {
    file: File,
    id: String,
    remaining: u64,
    seq: u64,
    hash: Sha256,
}

impl Writer {
    pub fn receive(mut self, frame: Frame) -> Result<Option<Self>> {
        const CHUNK: usize = 64 * 1024;
        match frame {
            Frame::Chunk { id, seq, data } => {
                ensure!(
                    id == self.id && seq == self.seq && data.len() <= CHUNK.div_ceil(3) * 4,
                    "虚拟文件分块顺序或大小无效"
                );
                let bytes = STANDARD.decode(data).context("虚拟文件编码无效")?;
                ensure!(
                    !bytes.is_empty()
                        && bytes.len() <= CHUNK
                        && bytes.len() as u64 <= self.remaining,
                    "虚拟文件分块长度无效"
                );
                self.file.write_all(&bytes).context("写入虚拟文件失败")?;
                self.hash.update(&bytes);
                self.seq += 1;
                self.remaining -= bytes.len() as u64;
                Ok(Some(self))
            }
            Frame::End { id, sha256 } => {
                ensure!(
                    id == self.id
                        && self.remaining == 0
                        && sha256 == format!("{:x}", self.hash.finalize()),
                    "虚拟文件校验失败"
                );
                self.file.sync_all().context("保存虚拟文件失败")?;
                Ok(None)
            }
        }
    }
}
