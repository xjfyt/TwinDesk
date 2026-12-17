use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use twindesk_core::transfer::drag_path;

pub const MAX_ENTRIES: usize = 10_000;
pub const MAX_BYTES: u64 = 16 * 1024_u64.pow(4);
pub const MAX_MESSAGE: usize = 2_000_000;

#[derive(Deserialize, Serialize)]
pub struct Item {
    pub name: String,
    pub dir: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

#[derive(Deserialize, Serialize)]
pub struct Entry {
    pub rel: String,
    pub size: u64,
}

#[derive(Default, Deserialize, Serialize)]
pub struct Manifest {
    pub items: Vec<Item>,
    #[serde(default)]
    pub dirs: Vec<String>,
    pub list: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
}

fn reserved(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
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

pub fn check_path(rel: &str) -> Result<()> {
    drag_path(rel).context("拖放路径无效")?;
    // FILEDESCRIPTORW has a fixed WCHAR[260]. Truncation can alias two
    // entries or even turn a filename into a path ending in "." or "..".
    ensure!(rel.encode_utf16().count() < 260, "拖放路径过长");
    for part in rel.split('/') {
        ensure!(
            !part.ends_with(['.', ' '])
                && !part.contains(['<', '>', '"', '|', '?', '*'])
                && !reserved(part),
            "拖放名称不兼容 Windows"
        );
    }
    Ok(())
}

impl Manifest {
    /// Both native views must describe the same closed tree. Require exact
    /// parent spelling, even when the destination happens to ignore case.
    pub fn validate(&mut self) -> Result<()> {
        ensure!(
            !self.items.is_empty()
                && self.items.len() <= MAX_ENTRIES
                && self.list.len() + self.dirs.len() <= MAX_ENTRIES,
            "拖放项目数量无效"
        );
        self.dirs.sort_unstable(); // Every prefix sorts before its children.
        let mut seen = HashSet::new();
        let mut dirs = HashSet::new();
        let mut roots = HashMap::new();
        let mut total = 0;
        let tree = self
            .dirs
            .iter()
            .map(|d| (d, true, 0))
            .chain(self.list.iter().map(|e| (&e.rel, false, e.size)));
        for (rel, dir, size) in tree {
            check_path(rel)?;
            ensure!(seen.insert(rel.to_uppercase()), "拖放路径重复");
            if let Some((parent, _)) = rel.rsplit_once('/') {
                ensure!(dirs.contains(parent), "拖放清单缺少父文件夹");
            }
            if dir {
                dirs.insert(rel.as_str());
            }
            ensure!(size <= MAX_BYTES - total, "拖放文件过大");
            total += size;
            let top = rel.split('/').next().unwrap_or_default();
            roots.entry(top).or_insert((dir, 0u64)).1 += size;
        }
        for item in &self.items {
            let (dir, size) = roots
                .remove(item.name.as_str())
                .context("拖放项目与清单不符")?;
            ensure!(
                item.dir == dir && item.size.is_none_or(|s| s == size),
                "拖放项目类型或大小不符"
            );
        }
        ensure!(
            roots.is_empty()
                && self.files.is_none_or(|n| n == self.list.len())
                && self.bytes.is_none_or(|n| n == total),
            "拖放清单不完整"
        );
        self.files = Some(self.list.len());
        self.bytes = Some(total);
        ensure!(
            serde_json::to_vec(self)?.len() + 128 <= MAX_MESSAGE,
            "拖放清单过大"
        );
        Ok(())
    }
}
