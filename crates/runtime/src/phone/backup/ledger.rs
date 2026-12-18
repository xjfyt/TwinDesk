// Only verified file-worker receipts are written, never remote paths.
use super::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    time::SystemTime,
};

const BOOK: &str = "photo-import-v1.json";
const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_RECORDS: usize = 8192;

pub(in crate::phone) fn forget(dir: &Path) -> Result<()> {
    match fs::remove_file(dir.join(BOOK)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

#[derive(Serialize, Deserialize)]
struct Saved {
    source: Source,
    file: String,
    bytes: u64,
    modified: SystemTime,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Ledger {
    binding: [u8; 32],
    directory: PathBuf,
    saved: BTreeMap<String, Saved>,
}

fn stamp(file: &Path, bytes: u64) -> Result<SystemTime> {
    let meta = file.symlink_metadata()?;
    ensure!(meta.is_file() && meta.len() == bytes && bytes > 0);
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(meta.file_attributes() & 0x400 == 0);
    }
    Ok(meta.modified()?)
}

impl Ledger {
    pub(super) fn load(dir: &Path, binding: [u8; 32], destination: &Path) -> Result<Self> {
        ensure!(destination.is_absolute());
        fs::create_dir_all(destination)?;
        ensure!(destination.symlink_metadata()?.is_dir());
        let directory = destination.canonicalize()?;
        let path = dir.join(BOOK);
        if path.try_exists()? {
            ensure!(path.symlink_metadata()?.is_file());
            let mut data = Vec::new();
            fs::File::open(path)?
                .take(MAX_BYTES + 1)
                .read_to_end(&mut data)?;
            ensure!(data.len() as u64 <= MAX_BYTES);
            let book: Self = serde_json::from_slice(&data)?;
            if book.binding == binding && book.directory == directory {
                return Ok(book);
            }
        }
        Ok(Self {
            binding,
            directory,
            saved: BTreeMap::new(),
        })
    }

    pub(super) fn contains(&self, item: &Asset) -> bool {
        self.saved.get(&item.key).is_some_and(|r| {
            r.source == item.source
                && Path::new(&r.file).file_name() == Some(r.file.as_ref())
                && !r.file.contains(['/', '\\', ':'])
                && stamp(&self.directory.join(&r.file), r.bytes).ok() == Some(r.modified)
        })
    }

    pub(super) fn available(&self, item: &Asset) -> bool {
        self.saved.len() < MAX_RECORDS || self.saved.contains_key(&item.key)
    }

    pub(super) fn record(
        &mut self,
        dir: &Path,
        item: Asset,
        target: &Path,
        bytes: u64,
    ) -> Result<()> {
        ensure!(target.parent() == Some(&self.directory) && self.available(&item));
        let modified = stamp(target, bytes)?;
        let file = target
            .file_name()
            .and_then(|n| n.to_str())
            .context("文件名无效")?
            .to_owned();
        self.saved.insert(
            item.key,
            Saved {
                source: item.source,
                file,
                bytes,
                modified,
            },
        );
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        {
            let mut writer = std::io::BufWriter::new(&mut tmp);
            serde_json::to_writer(&mut writer, self)?;
            writer.flush()?;
        }
        ensure!(tmp.as_file().metadata()?.len() <= MAX_BYTES);
        tmp.as_file().sync_all()?;
        tmp.persist(dir.join(BOOK))?;
        Ok(())
    }
}
