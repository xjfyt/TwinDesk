use crate::MAX_FILES;
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};
use twindesk_core::transfer::drag_path;
use uuid::Uuid;

pub fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Includes junctions and other reparse points.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn device(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

fn forbidden(c: char) -> bool {
    c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

pub fn relative(rel: &str) -> Option<PathBuf> {
    if rel.len() > 16_000
        || rel
            .split('/')
            .any(|s| s.ends_with([' ', '.']) || s.chars().any(forbidden) || device(s))
    {
        return None;
    }
    drag_path(rel).ok()
}

fn numbered(name: &str, n: usize) -> String {
    if n == 1 {
        return name.to_owned();
    }
    let split = name.rfind('.').filter(|i| *i > 0).unwrap_or(name.len());
    format!("{} {n}{}", &name[..split], &name[split..])
}

// Make local names portable before offering them. Resolve collisions within
// each sibling set, including distinct picked paths with the same basename.
pub fn portable(path: &Path, used: &mut HashMap<String, usize>) -> Option<String> {
    let raw = path.file_name()?.to_str()?;
    let mut name = raw
        .replace(forbidden, "_")
        .trim()
        .trim_end_matches(['.', ' '])
        .to_owned();
    if name.is_empty() || device(&name) {
        name.insert(0, '_');
    }
    // Remember the next suffix per basename. A large selection containing
    // the same name in many folders otherwise rescans all earlier siblings.
    let (key, next) = match used.entry(name.to_lowercase()) {
        Entry::Vacant(slot) => {
            slot.insert(2);
            return Some(name);
        }
        Entry::Occupied(slot) => (slot.key().clone(), *slot.get()),
    };
    for n in next..=MAX_FILES + 1 {
        let candidate = numbered(&name, n);
        if let Entry::Vacant(slot) = used.entry(candidate.to_lowercase()) {
            slot.insert(2);
            used.insert(key, n + 1);
            return Some(candidate);
        }
    }
    None
}

#[test]
fn repeated_basenames_respect_existing_numbered_selections() {
    let mut used = HashMap::new();
    for (raw, expected) in [
        ("a.txt", "a.txt"),
        ("A 2.txt", "A 2.txt"),
        ("A.txt", "A 3.txt"),
        ("a 3.txt", "a 3 2.txt"),
        ("a.txt", "a 4.txt"),
    ] {
        assert_eq!(portable(Path::new(raw), &mut used).unwrap(), expected);
    }
    for n in 5..=1_000 {
        assert_eq!(
            portable(Path::new("A.txt"), &mut used).unwrap(),
            format!("A {n}.txt")
        );
    }
}

pub fn open_source(path: &Path, size: u64) -> io::Result<File> {
    open_checked(path, size, false)
}

// Only for a verified live-journal staging file. Never truncate at open:
// identity and link count are checked by the caller before unlinking.
pub fn open_staging(path: &Path, size: u64) -> io::Result<File> {
    open_checked(path, size, true)
}

fn open_checked(path: &Path, size: u64, writable: bool) -> io::Result<File> {
    // The walk stored the canonical path. Check it again after file.accept;
    // a directory could have been replaced by a link while waiting.
    if linked(&path.symlink_metadata()?) || path.canonicalize()? != path {
        return Err(io::Error::other("源路径已更改"));
    }
    let mut options = OpenOptions::new();
    options.read(true).write(writable);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if linked(&meta) || !meta.is_file() || meta.len() != size {
        return Err(io::Error::other("源文件已更改"));
    }
    Ok(file)
}

fn directory(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() || linked(&meta) {
        return Err(io::Error::other("接收路径不是普通目录"));
    }
    Ok(())
}

pub fn root(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::Error::other("未设置接收目录"));
    }
    fs::create_dir_all(path)?;
    directory(path)?;
    path.canonicalize()
}

// A frontmost folder must still exist. Do not manufacture it after a stale
// selection, or accept a link/reparse point in place of that folder.
pub fn paste_root(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute()
        || path
            .components()
            .any(|p| p == std::path::Component::ParentDir)
    {
        return Err(io::Error::other("无效的粘贴目录"));
    }
    directory(path)?;
    path.canonicalize()
}

pub fn check_root(path: &Path) -> io::Result<()> {
    directory(path)?;
    if path.canonicalize()? != path {
        return Err(io::Error::other("接收目录已更改"));
    }
    Ok(())
}

// A private, freshly created folder for files that will be published on the
// local clipboard. The name never comes from the peer, and the result is
// rechecked before any file is written into it.
pub fn clipboard_root(base: &Path) -> io::Result<PathBuf> {
    let root = root(base)?;
    let builder = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    for _ in 0..8 {
        let path = root.join(format!("clipboard-{}", Uuid::new_v4()));
        match builder.create(&path) {
            Ok(()) => {
                check_root(&path)?;
                return Ok(path);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("无法创建剪贴板接收目录"))
}

/// Recheck the entire chain immediately before publishing or removing an
/// empty directory. Never follow a peer-named link, including dangling links.
pub fn check_parent(root: &Path, target: &Path) -> io::Result<()> {
    let parent = target
        .parent()
        .and_then(|p| p.strip_prefix(root).ok())
        .ok_or_else(|| io::Error::other("无效的接收路径"))?;
    let mut path = root.to_owned();
    check_root(&path)?;
    for part in parent {
        path.push(part);
        directory(&path)?;
    }
    Ok(())
}

// Only directories atomically created by this batch may be reused. Thus a
// pre-existing Photos (even a symlink) becomes Photos 2 for the entire tree.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Tree {
    dirs: HashMap<PathBuf, PathBuf>,
    #[serde(skip)]
    created: Vec<PathBuf>,
}

impl Tree {
    pub fn valid_cache(&self, root: &Path) -> bool {
        self.dirs.len() <= MAX_FILES
            && self.dirs.iter().all(|(key, path)| {
                let normal = |p: &Path| {
                    p.to_str().is_some_and(|rel| {
                        relative(&rel.replace(std::path::MAIN_SEPARATOR, "/")).as_deref() == Some(p)
                    })
                };
                normal(key)
                    && path.strip_prefix(root).is_ok_and(normal)
                    && key.parent().is_some_and(|parent| {
                        let expected = if parent.as_os_str().is_empty() {
                            Some(root)
                        } else {
                            self.dirs.get(parent).map(PathBuf::as_path)
                        };
                        expected.is_some() && expected == path.parent()
                    })
            })
    }

    pub fn target(
        &mut self,
        root: &Path,
        rel: &Path,
        reserved: &HashSet<PathBuf>,
    ) -> io::Result<PathBuf> {
        let mut parent = root.to_owned();
        let mut prefix = PathBuf::new();
        check_root(root)?;
        for part in rel.parent().unwrap() {
            prefix.push(part);
            if let Some(existing) = self.dirs.get(&prefix) {
                directory(existing)?;
                parent = existing.clone();
                continue;
            }
            if self.dirs.len() >= MAX_FILES {
                return Err(io::Error::other("目录数量过多"));
            }
            let path = unique(&parent, part.to_str().unwrap(), reserved, true)?;
            self.created.push(path.clone());
            self.dirs.insert(prefix.clone(), path.clone());
            parent = path;
        }
        unique(
            &parent,
            rel.file_name().unwrap().to_str().unwrap(),
            reserved,
            false,
        )
    }

    pub fn cleanup(&self, root: &Path) {
        for path in self.created.iter().rev() {
            if check_parent(root, path).is_ok() && directory(path).is_ok() {
                // Never recursively remove a tree or delete a completed file.
                let _ = fs::remove_dir(path);
            }
        }
    }

    // A v1 continuation may reuse only nonempty directories from this exact
    // batch. Do not recreate removed directories or later try to delete old ones.
    pub fn suspend(&mut self, root: &Path) {
        self.cleanup(root);
        self.created.clear();
        self.dirs
            .retain(|_, path| check_parent(root, path).is_ok() && directory(path).is_ok());
    }

    pub fn dir_count(&self) -> usize {
        self.dirs.len()
    }
}

pub fn available_sibling(
    root: &Path,
    target: &Path,
    original: &Path,
    reserved: &HashSet<PathBuf>,
) -> io::Result<PathBuf> {
    check_parent(root, target)?;
    let name = original
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::other("无效的接收文件名"))?;
    unique(target.parent().unwrap(), name, reserved, false)
}

fn unique(
    parent: &Path,
    name: &str,
    reserved: &HashSet<PathBuf>,
    dir: bool,
) -> io::Result<PathBuf> {
    for n in 1..=MAX_FILES + 1 {
        let candidate = parent.join(numbered(name, n));
        if reserved.contains(&candidate) {
            continue;
        }
        if dir {
            match fs::create_dir(&candidate) {
                Ok(()) => return Ok(candidate),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        match candidate.symlink_metadata() {
            Ok(_) => continue,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(candidate),
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("同名文件过多"))
}
