//! Local, explicit removal of an older archive. No session message can reach this.
use super::*;

impl Version {
    /// Listing is newest first. Equal creation times are ambiguous, so keep both.
    pub fn older_than(&self, newer: &Self) -> bool {
        self.single_path
            && newer.single_path
            && self.archived < newer.archived
            && self.item.entry.path == newer.item.entry.path
            && self.directory != newer.directory
            && self.grant == newer.grant
            && self.item.stamp.identifiable()
            && newer.item.stamp.identifiable()
    }

    /// The user confirmed these two exact records. Never rediscover targets
    /// from a filter or accept a caller-supplied filename for deletion.
    pub fn prune_older(&self, settings: &Settings, newer: &Self) -> Result<()> {
        ensure!(self.older_than(newer), "归档选择已过期");
        let root = self.checked_root(settings)?;
        newer.checked_root(settings)?;
        let _keep = newer.item.open(&newer.directory)?;
        let old = self.item.open(&self.directory)?;
        let slot = self
            .directory
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| valid_id(s))
            .ok_or_else(|| anyhow!("归档选择已过期"))?;
        let mut parent = self.directory.clone();
        // Each TwinDesk archive is one relative path under its own UUID.
        // A manually reorganized slot is never a cleanup target.
        for part in self.item.entry.path.split('/') {
            let mut entries = fs::read_dir(&parent)?;
            let only = entries.next().ok_or_else(|| anyhow!("归档文件已改变"))??;
            ensure!(
                only.file_name() == part && entries.next().is_none(),
                "归档文件已改变"
            );
            parent.push(part);
            ensure!(
                !paths::linked(&parent.symlink_metadata()?),
                "归档文件已改变"
            );
        }
        let mut rel = format!(".twindesk-recovery/{slot}/{}", self.item.entry.path);
        paths::check_parent(root, &root.join(&rel))?;
        remove_confirmed(root, &rel, &self.item.stamp, false)?;
        drop(old);

        // Tidy only empty directories within this one slot. A new child,
        // replaced ancestor, or permission failure ends this best-effort step.
        while let Some(end) = rel.rfind('/') {
            rel.truncate(end);
            if rel == ".twindesk-recovery" || tidy(root, &rel).is_err() {
                break;
            }
        }
        Ok(())
    }
}

fn tidy(root: &Path, rel: &str) -> Result<()> {
    let path = root.join(rel);
    paths::check_parent(root, &path)?;
    paths::check_root(&path)?;
    #[cfg(unix)]
    let stamp = Stamp::of(&path.symlink_metadata()?)?;
    #[cfg(windows)]
    let stamp = directory_handle(&path, false)?.1;
    ensure!(stamp.identifiable());
    remove_confirmed(root, rel, &stamp, true)
}
