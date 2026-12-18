//! X11 supplies source URIs, but has no file promises. An opted-in receiver
//! publishes the batch to its own inbox only after release and verification.
use crate::manifest::Manifest;
use anyhow::{Context, Result, ensure};
use rustix::fs::{Mode, OFlags, RenameFlags, mkdirat, openat, renameat_with};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, PermissionsExt},
    },
    path::{Component, Path, PathBuf},
};
use tempfile::TempDir;
pub use twindesk_core::transfer::Incoming as Writer;

struct Batch {
    // Cleanup uses /proc/self/fd, so drop the temporary tree before its parent.
    root: TempDir,
    parent: File,
    original: fs::Metadata,
}

pub struct Native {
    directory: PathBuf,
    batch: Option<Batch>,
}

fn inbox(directory: &Path, create: bool) -> Result<File> {
    ensure!(
        directory.is_absolute() && directory.file_name().is_some(),
        "请选择接收目录"
    );
    let mut parent = File::open("/")?;
    let flags = OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::RDONLY;
    for component in directory.components().skip(1) {
        let Component::Normal(name) = component else {
            anyhow::bail!("接收目录无效")
        };
        let open = || openat(&parent, name, flags, Mode::empty());
        parent = match open() {
            Err(rustix::io::Errno::NOENT) if create => {
                match mkdirat(&parent, name, Mode::RWXU) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(e) => return Err(e.into()),
                }
                open()?
            }
            result => result?,
        }
        .into();
    }
    Ok(parent)
}

fn same_dir(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.is_dir() && b.is_dir() && a.dev() == b.dev() && a.ino() == b.ino()
}

impl Native {
    pub fn new(directory: &Path) -> Self {
        Self {
            directory: directory.to_owned(),
            batch: None,
        }
    }

    pub fn start(&mut self, tag: &str, manifest: &Manifest) -> Result<Value> {
        let parent =
            inbox(&self.directory, true).context("无法打开接收目录，请检查权限和符号链接")?;
        let root = tempfile::Builder::new()
            .prefix(".twindesk-drag-")
            .rand_bytes(24)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(format!("/proc/self/fd/{}", parent.as_raw_fd()))
            .context("无法创建拖放暂存目录")?;
        let original = root.path().symlink_metadata()?;
        for dir in &manifest.dirs {
            fs::create_dir(root.path().join(dir)).context("无法创建拖放文件夹")?;
        }
        self.batch = Some(Batch {
            root,
            parent,
            original,
        });
        Ok(json!({"cmd":"dragStart","drag":tag}))
    }

    pub fn writer(&self, m: &Manifest, i: usize, id: String) -> Result<Writer> {
        let root = &self.batch.as_ref().context("拖放尚未启动")?.root;
        let file = &m.list[i];
        Writer::start(id, file.size, root.path().join(&file.rel)).context("无法暂存拖放文件")
    }

    pub fn publish(&mut self) -> Result<()> {
        let batch = self.batch.take().context("拖放尚未启动")?;
        let parent = &batch.parent;
        let root = batch.root;
        ensure!(
            same_dir(
                &parent.metadata()?,
                &inbox(&self.directory, false)?.metadata()?
            ),
            "接收目录已改变"
        );
        if !same_dir(&batch.original, &root.path().symlink_metadata()?) {
            let _ = root.keep();
            anyhow::bail!("暂存目录已改变");
        }
        renameat_with(
            parent,
            root.path().file_name().context("缺少暂存目录")?,
            parent,
            format!("TwinDesk-Drag-{}", uuid::Uuid::new_v4()),
            RenameFlags::NOREPLACE,
        )
        .context("无法保存拖放文件")?;
        let _ = root.keep();
        Ok(())
    }

    pub fn delivered(&self, _index: usize) -> bool {
        // A failed batch never partially commits.
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Ports, receive::Receiving};
    use std::os::unix::fs::symlink;

    #[test]
    fn only_released_batches_appear_in_the_inbox() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("inbox");
        let (events, _events) = flume::bounded(8);
        let (outgoing, _outgoing) = flume::bounded(8);
        let ports = Ports { events, outgoing };
        for cancel in [true, false] {
            let mut rx = Receiving::new(
                "wire".into(),
                json!({
                    "items":[{"name":"folder","dir":true}], "dirs":["folder"], "list":[]
                }),
                &dir,
            )?;
            rx.arm("local".into(), 1, &ports)?;
            assert!(!rx.step(&ports)?);
            if cancel {
                drop(rx);
                assert_eq!(fs::read_dir(&dir)?.count(), 0);
            } else {
                rx.release();
                assert!(rx.step(&ports)?);
                let item = fs::read_dir(&dir)?.next().unwrap()?;
                assert!(
                    item.file_name()
                        .to_string_lossy()
                        .starts_with("TwinDesk-Drag-")
                );
                assert!(item.path().join("folder").is_dir());
            }
        }
        Ok(())
    }

    #[test]
    fn early_release_waits_for_the_hash_and_discards_a_bad_batch() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("inbox");
        let (events, _events) = flume::bounded(8);
        let (outgoing, _outgoing) = flume::bounded(8);
        let ports = Ports { events, outgoing };
        for corrupt in [true, false] {
            let mut rx = Receiving::new(
                "wire".into(),
                json!({
                    "items":[{"name":"a","dir":false}], "list":[{"rel":"a","size":3}]
                }),
                &dir,
            )?;
            rx.arm("local".into(), 1, &ports)?;
            rx.offer("file", &json!({"rel":"a","size":3}), &ports)?;
            rx.release();
            let mut frames = vec![];
            twindesk_core::transfer::stream(&b"abc"[..], "file", 3, |frame| {
                frames.push(serde_json::to_value(frame)?);
                Ok(())
            })?;
            let mut end = frames.pop().unwrap();
            for frame in frames {
                rx.frame(frame, &ports)?;
            }
            assert!(!rx.step(&ports)?);
            if corrupt {
                end["sha256"] = json!("0".repeat(64));
                assert!(rx.frame(end, &ports).is_err());
                rx.finish("failed", &ports);
                assert_eq!(fs::read_dir(&dir)?.count(), 0);
            } else {
                rx.frame(end, &ports)?;
                assert!(rx.step(&ports)?);
                let saved = fs::read_dir(&dir)?.next().unwrap()?.path();
                assert_eq!(fs::read(saved.join("a"))?, b"abc");
            }
        }
        Ok(())
    }

    #[test]
    fn symlink_and_replaced_inbox_abort_publication() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("inbox");
        let old = tmp.path().join("old");
        let mut native = Native::new(&dir);
        native.start("local", &Manifest::default())?;
        fs::rename(&dir, &old)?;
        fs::create_dir(&dir)?;
        assert!(native.publish().is_err());
        assert_eq!(fs::read_dir(&old)?.count(), 0);
        symlink(&dir, tmp.path().join("link"))?;
        assert!(inbox(&tmp.path().join("link/child"), true).is_err());
        assert_eq!(fs::read_dir(&dir)?.count(), 0);
        Ok(())
    }
}
