use super::*;
use std::{fs, thread};
use tempfile::tempdir;

struct Pair {
    a: Sender<Command>,
    b: Sender<Command>,
    ax: Receiver<Value>,
    bx: Receiver<Value>,
    av: Receiver<View>,
    bv: Receiver<View>,
    jobs: Vec<thread::JoinHandle<Result<()>>>,
    gets: usize,
    chunks: usize,
    reused: usize,
    legacy: bool,
    merge_only: bool,
    corrupt_ref: bool,
}

impl Pair {
    fn start(left: &Settings, right: &Settings) -> Self {
        let (a, ac) = flume::bounded(8);
        let (b, bc) = flume::bounded(8);
        let (at, ax) = flume::bounded(4);
        let (bt, bx) = flume::bounded(4);
        let (ae, av) = flume::bounded(8);
        let (be, bv) = flume::bounded(8);
        let (l, r) = (left.effective(true, true), right.effective(true, true));
        let jobs = vec![
            thread::spawn(move || run(l, "right".into(), ac, ae, at)),
            thread::spawn(move || run(r, "left".into(), bc, be, bt)),
        ];
        Self {
            a,
            b,
            ax,
            bx,
            av,
            bv,
            jobs,
            gets: 0,
            chunks: 0,
            reused: 0,
            legacy: false,
            merge_only: false,
            corrupt_ref: false,
        }
    }

    fn until(&mut self, done: impl Fn(&View, &View) -> bool) {
        let start = Instant::now();
        let (mut left, mut right) = (View::default(), View::default());
        loop {
            for (rx, tx) in [(&self.ax, &self.b), (&self.bx, &self.a)] {
                for mut frame in rx.drain() {
                    assert!(serde_json::to_vec(&frame).unwrap().len() <= 128 * 1024);
                    self.gets += usize::from(frame["t"] == "folder.get");
                    self.chunks += usize::from(frame["t"] == "folder.chunk");
                    self.reused += usize::from(frame["t"] == "folder.reuse");
                    if self.legacy && frame["t"] == "folder.hello" {
                        for field in [
                            "block_bytes",
                            "max_sync",
                            "empty_dirs",
                            "dir_removals",
                            "sync_events",
                        ] {
                            frame.as_object_mut().unwrap().remove(field);
                        }
                    }
                    if self.merge_only && frame["t"] == "folder.hello" {
                        frame.as_object_mut().unwrap().remove("dir_removals");
                    }
                    if self.corrupt_ref && frame["t"] == "folder.reuse" {
                        frame["seq"] = serde_json::json!(444);
                        self.corrupt_ref = false;
                    }
                    tx.send_timeout(Command::Wire(frame), Duration::from_secs(1))
                        .unwrap();
                }
            }
            for v in self.av.drain() {
                left = v;
            }
            for v in self.bv.drain() {
                right = v;
            }
            if done(&left, &right) {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(6),
                "timeout: {left:?} / {right:?}"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn stop(self) {
        drop((self.a, self.b));
        for job in self.jobs {
            job.join().unwrap().unwrap();
        }
    }
}

#[test]
fn empty_directories_are_negotiated_paged_and_never_replace_files() {
    let (left, right) = (tempdir().unwrap(), tempdir().unwrap());
    let (l, r) = (left.path(), right.path());
    let (a, b) = (grant("right", l, true), grant("left", r, true));
    fs::create_dir_all(l.join("资料/空层级/收件箱")).unwrap();
    fs::create_dir_all(r.join("from-right")).unwrap();
    for n in 0..PAGE + 2 {
        fs::create_dir_all(l.join(format!("many/{n}"))).unwrap();
    }
    let mut old = Pair::start(&a, &b);
    old.legacy = true;
    old.until(|l, r| {
        l.sync_status.contains("完成")
            && r.sync_status.contains("完成")
            && !l.empty_dirs
            && !l.watching
            && !r.watching
            && r.sync_limit == MAX_ENTRIES
    });
    old.stop();
    assert!(!l.join("from-right").exists());
    assert!(!r.join("资料").exists());
    fs::create_dir_all(l.join("same")).unwrap();
    fs::write(r.join("same"), "keep").unwrap();
    let mut pair = Pair::start(&a, &b);
    pair.until(|lv, rv| {
        lv.empty_dirs
            && rv.sync_limit == MAX_SYNC
            && l.join("from-right").is_dir()
            && r.join("资料/空层级/收件箱").is_dir()
            && fs::read_dir(r.join("many")).is_ok_and(|it| it.count() == PAGE + 2)
    });
    assert_eq!(pair.gets, 0);
    pair.stop();
    assert!(l.join("same").is_dir());
    assert_eq!(fs::read(r.join("same")).unwrap(), b"keep");
    assert!(disk::ensure_folder(l, "../outside").is_err());
}

#[test]
fn directory_rename_and_delete_require_matching_persisted_baselines() {
    let (left, right) = (tempdir().unwrap(), tempdir().unwrap());
    let (l, r) = (left.path(), right.path());
    let (mut a, mut b) = (grant("right", l, true), grant("left", r, true));
    a.follow_removals = true;
    b.follow_removals = true;
    for root in [l, r] {
        for name in ["rename", "gone", "both"] {
            fs::create_dir_all(root.join(name)).unwrap();
        }
    }
    let mut pair = Pair::start(&a, &b);
    pair.until(|x, y| {
        [x, y]
            .iter()
            .all(|v| v.follow_dir_removals && v.sync_status.contains("完成"))
    });
    pair.stop();
    fs::rename(l.join("rename"), l.join("new")).unwrap();
    fs::remove_dir(r.join("gone")).unwrap();
    for root in [l, r] {
        fs::remove_dir(root.join("both")).unwrap();
    }
    let mut pair = Pair::start(&a, &b);
    pair.until(|x, y| [x, y].iter().all(|v| v.sync_status.contains("完成")));
    assert_eq!(pair.gets, 0);
    pair.stop();
    for root in [l, r] {
        assert!(root.join("new").is_dir());
        for name in ["rename", "gone", "both"] {
            assert!(!root.join(name).exists(), "{}", root.join(name).display());
        }
    }
    // New directories copied in the last round have not yet appeared in
    // both inventories. A one-sided deletion at this point is reversible.
    fs::remove_dir(l.join("new")).unwrap();
    let mut pair = Pair::start(&a, &b);
    pair.until(|x, y| [x, y].iter().all(|v| v.sync_status.contains("完成")));
    pair.stop();
    assert!(l.join("new").is_dir() && r.join("new").is_dir());
}

#[test]
fn empty_directory_removal_does_not_cross_downgrades_or_one_sided_opt_out() {
    let (left, right) = (tempdir().unwrap(), tempdir().unwrap());
    let (l, r) = (left.path(), right.path());
    let (mut a, mut b) = (grant("right", l, true), grant("left", r, true));
    a.follow_removals = true;
    for root in [l, r] {
        fs::create_dir(root.join("keep")).unwrap();
    }
    for old in [true, false] {
        b.follow_removals = true;
        let mut pair = Pair::start(&a, &b);
        pair.until(|x, y| {
            [x, y]
                .iter()
                .all(|v| v.follow_dir_removals && v.sync_status.contains("完成"))
        });
        pair.stop();
        fs::remove_dir(l.join("keep")).unwrap();
        b.follow_removals = old;
        let mut pair = Pair::start(&a, &b);
        pair.merge_only = old;
        pair.until(|x, y| {
            [x, y]
                .iter()
                .all(|v| !v.follow_dir_removals && v.empty_dirs && v.sync_status.contains("完成"))
        });
        pair.stop();
        assert!(l.join("keep").is_dir() && r.join("keep").is_dir());
    }
}

#[test]
fn directory_removal_preserves_changed_nonempty_and_conflicting_targets() {
    let (left, right) = (tempdir().unwrap(), tempdir().unwrap());
    let (l, r) = (left.path(), right.path());
    let (mut a, mut b) = (grant("right", l, true), grant("left", r, true));
    a.follow_removals = true;
    b.follow_removals = true;
    for root in [l, r] {
        for name in ["hidden", "replaced", "old"] {
            fs::create_dir(root.join(name)).unwrap();
        }
    }
    let mut pair = Pair::start(&a, &b);
    pair.until(|x, y| [x, y].iter().all(|v| v.sync_status.contains("完成")));
    pair.stop();
    fs::remove_dir(l.join("hidden")).unwrap();
    fs::write(r.join("hidden/.private"), "keep").unwrap();
    fs::remove_dir(l.join("replaced")).unwrap();
    fs::rename(r.join("replaced"), r.join(".saved")).unwrap();
    fs::create_dir(r.join("replaced")).unwrap();
    fs::rename(l.join("old"), l.join("new")).unwrap();
    fs::write(r.join("new"), "keep").unwrap();
    let mut pair = Pair::start(&a, &b);
    pair.until(|x, y| [x, y].iter().all(|v| v.sync_status.contains("未同步")));
    pair.stop();
    assert!(l.join("replaced").is_dir() && r.join("replaced").is_dir());
    assert_eq!(fs::read(r.join("hidden/.private")).unwrap(), b"keep");
    assert!(r.join("old").is_dir());
    assert_eq!(fs::read(r.join("new")).unwrap(), b"keep");
}

#[test]
fn replacing_the_root_never_proposes_mass_deletion() {
    let tmp = tempdir().unwrap();
    let parent = tmp.path().canonicalize().unwrap();
    let root = parent.join("sync");
    fs::create_dir(&root).unwrap();
    let mut index = Index::open(&root, &token(), &token()).unwrap();
    index.record(&Entry {
        path: "file".into(),
        dir: false,
        size: 1,
        hash: "f".repeat(64),
        changed: false,
        removed: false,
    });
    assert_eq!(index.removals(&Catalog::new(), MAX_SYNC).len(), 1);
    fs::rename(&root, parent.join("original")).unwrap();
    assert!(index.removals(&Catalog::new(), MAX_SYNC).is_empty());
    fs::create_dir(&root).unwrap();
    assert!(index.removals(&Catalog::new(), MAX_SYNC).is_empty());
    assert!(index.flush().is_err());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
}

#[test]
fn directory_proposal_checks_both_tokens_and_revalidates_before_removal() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let target = root.join("leaf");
    fs::create_dir(&target).unwrap();
    let mut index = Index::open(&root, &token(), &token()).unwrap();
    let caps = SyncCaps {
        empty_dirs: true,
        dir_removals: true,
        ..Default::default()
    };
    let scan = Scan::start(root.clone(), Some(caps), None, false).unwrap();
    let mut items = loop {
        if let Some(result) = scan.poll() {
            break result.unwrap().0;
        }
        thread::yield_now();
    };
    index.prepare_dirs(&mut items, true);
    let item = &items["leaf"];
    let mut peer = item.entry.clone();
    peer.hash = token();
    index.record_dir(item, &peer);
    let mut proposal = peer.clone();
    proposal.removed = true;
    assert!(!disk::valid_entry(&proposal, true));
    proposal.hash = format!("{}:{}", token(), item.entry.hash);
    assert!(!index.confirmed_dir(item, &proposal));
    proposal.hash = format!("{}:{}", peer.hash, item.entry.hash);
    assert!(index.confirmed_dir(item, &proposal));
    assert!(!disk::valid_entry(&proposal, false));
    let mut child = peer.clone();
    child.path = "leaf/nested".into();
    let conflicting = BTreeMap::from([
        (child.path.clone(), child),
        (proposal.path.clone(), proposal),
    ]);
    assert!(disk::validate_tree(&conflicting, MAX_SYNC).is_err());
    fs::write(target.join(".private"), "keep").unwrap();
    assert!(item.remove_empty(&root).is_err());
    fs::rename(&target, root.join(".original")).unwrap();
    fs::create_dir(&target).unwrap();
    assert!(item.remove_empty(&root).is_err());
    assert!(target.is_dir());
    #[cfg(unix)]
    {
        let outside = tempdir().unwrap();
        fs::remove_dir(&target).unwrap();
        std::os::unix::fs::symlink(outside.path(), &target).unwrap();
        assert!(item.remove_empty(&root).is_err());
        assert!(outside.path().is_dir() && target.is_symlink());
    }
}

#[test]
fn negotiated_inventory_accepts_8192_entries_and_rejects_overflow_and_legacy_dirs() {
    let root = tempdir().unwrap();
    let mut session = Session {
        settings: grant("right", root.path(), true).effective(true, true),
        view: View {
            peer_id: "right".into(),
            ..Default::default()
        },
        remote: token(),
        remote_sync: Some(token()),
        ..Default::default()
    };
    let page = |offset: usize, len: usize, last: bool, epoch: &str| Message::Page {
        epoch: epoch.to_owned(),
        sync: true,
        offset,
        last,
        entries: (offset..offset + len)
            .map(|n| Entry {
                path: format!("parent/empty-{n}"),
                dir: true,
                size: 0,
                changed: false,
                removed: false,
                hash: String::new(),
            })
            .collect(),
    };
    let epoch = session.remote.clone();
    assert!(session.receive(page(0, 1, true, &epoch)).is_err());
    session.caps = SyncCaps {
        empty_dirs: true,
        large: true,
        ..Default::default()
    };
    for offset in (0..MAX_SYNC).step_by(PAGE) {
        let len = PAGE.min(MAX_SYNC - offset);
        if len < PAGE {
            assert!(
                session
                    .receive(page(offset, len + 1, true, &epoch))
                    .is_err()
            );
        }
        session
            .receive(page(offset, len, offset + len == MAX_SYNC, &epoch))
            .unwrap();
        session.wire.clear();
    }
    assert_eq!(session.snapshot.unwrap().len(), MAX_SYNC);
}

#[test]
fn block_digests_follow_negotiation_and_preserve_the_whole_file_digest() {
    use sha2::{Digest, Sha256};
    use transfer::REGION;
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let mut data = vec![0x41; REGION];
    fs::write(root.join("one"), &data).unwrap();
    data.extend_from_slice(&[0x42; 17]);
    fs::write(root.join("tail"), &data).unwrap();
    let block: [u8; 32] = Sha256::digest(&data[..REGION]).into();
    for delta in [false, true] {
        let caps = SyncCaps {
            delta,
            ..Default::default()
        };
        let scan = Scan::start(root.clone(), Some(caps), None, false).unwrap();
        let items = loop {
            if let Some(result) = scan.poll() {
                break result.unwrap().0;
            }
            thread::yield_now();
        };
        let expected = if delta {
            std::slice::from_ref(&block)
        } else {
            &[]
        };
        for (name, bytes) in [("one", &data[..REGION]), ("tail", data.as_slice())] {
            let item = &items[name];
            assert_eq!(item.entry.hash, format!("{:x}", Sha256::digest(bytes)));
            assert_eq!(item.blocks.as_slice(), expected);
        }
    }
}

#[test]
fn index_combines_small_updates_and_keeps_final_digest() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (local, remote) = (token(), token());
    let mut index = Index::open(&root, &local, &remote).unwrap();
    let mut entry = Entry {
        path: "note.txt".into(),
        dir: false,
        size: 1,
        hash: String::new(),
        changed: true,
        removed: false,
    };
    for n in 0..32 {
        entry.hash = format!("{n:064x}");
        index.record(&entry);
        index.flush_due().unwrap();
        assert_eq!(
            root.join(format!(".twindesk-{local}.json")).exists(),
            n == 31
        );
    }
    assert!(Index::open(&root, &local, &remote).unwrap().matches(&entry));
}

#[test]
fn incremental_sync_preserves_versions_and_falls_back_without_overwriting() {
    use super::transfer::REGION;
    let (left, right) = (tempdir().unwrap(), tempdir().unwrap());
    let (mut a, mut b) = (
        grant("right", left.path(), true),
        grant("left", right.path(), true),
    );
    a.keep_versions = true;
    b.keep_versions = true;
    let lhs = left.path().join("report.bin");
    let rhs = right.path().join("report.bin");
    let original = vec![0x41; 3 * REGION + 11];
    fs::write(&lhs, &original).unwrap();
    fs::write(&rhs, &original).unwrap();
    let mut pair = Pair::start(&a, &b);
    pair.until(|l, r| l.sync_status.contains("完成") && r.sync_status.contains("完成"));
    pair.stop();

    let mut data = original.clone();
    for pass in 0..3 {
        data[REGION + 123] += 1;
        fs::write(&lhs, &data).unwrap();
        let mut pair = Pair::start(&a, &b);
        pair.corrupt_ref = pass == 1;
        pair.legacy = pass == 2;
        pair.until(|_, r| {
            !r.busy && r.sync_status.contains("完成") && fs::read(&rhs).unwrap() == data
        });
        match pass {
            0 => {
                assert_eq!(pair.reused, 2);
                assert_eq!(pair.chunks, 9);
            }
            1 => assert_eq!(pair.gets, 2),
            _ => {
                assert_eq!(pair.reused, 0);
                assert_eq!(pair.chunks, 25);
            }
        }
        pair.stop();
    }
    let versions = b.versions().unwrap();
    assert_eq!(versions.len(), 3);
    let mut restored = Vec::new();
    for version in versions {
        assert!(version.restore_copy(&a).is_err());
        let target = version.restore_copy(&b).unwrap();
        assert_ne!(target, rhs);
        restored.push(fs::read(target).unwrap()[REGION + 123]);
    }
    restored.sort();
    assert_eq!(restored, [0x41, 0x42, 0x43]);
    assert_eq!(fs::read(&rhs).unwrap(), data);
}

#[test]
fn incremental_fallback_ends_at_the_next_comparison_on_the_same_connection() {
    use super::transfer::REGION;
    let (left, right) = (tempdir().unwrap(), tempdir().unwrap());
    let (l, r) = (left.path(), right.path());
    let (a, b) = (grant("right", l, true), grant("left", r, true));
    let mut data = vec![0x41; REGION + 1];
    let files = ["a.bin", "b.bin"];
    for name in files {
        fs::write(l.join(name), &data).unwrap();
        fs::write(r.join(name), &data).unwrap();
    }
    let mut pair = Pair::start(&a, &b);
    pair.until(|x, y| x.sync_status.contains("完成") && y.sync_status.contains("完成"));

    // Only the first file offers reuse. Its retry and the second file must
    // both transfer in full, even though both have an unchanged first block.
    pair.corrupt_ref = true;
    data[REGION] += 1;
    for name in files {
        fs::write(l.join(name), &data).unwrap();
    }
    pair.a.send(Command::Act(Action::SyncNow)).unwrap();
    pair.b.send(Command::Act(Action::SyncNow)).unwrap();
    pair.until(|_, y| {
        !y.busy
            && y.sync_status.contains("完成")
            && files
                .iter()
                .all(|name| fs::read(r.join(name)).is_ok_and(|bytes| bytes == data))
    });
    assert_eq!((pair.gets, pair.reused), (3, 1));

    let chunks = pair.chunks;
    data[REGION] += 1;
    fs::write(l.join("a.bin"), &data).unwrap();
    pair.a.send(Command::Act(Action::SyncNow)).unwrap();
    pair.b.send(Command::Act(Action::SyncNow)).unwrap();
    pair.until(|_, y| {
        !y.busy
            && y.sync_status.contains("完成")
            && fs::read(r.join("a.bin")).is_ok_and(|bytes| bytes == data)
    });
    assert_eq!((pair.gets, pair.reused), (4, 2));
    assert_eq!(pair.chunks - chunks, 1);
    pair.stop();
}

fn grant(peer: &str, dir: &Path, sync: bool) -> Settings {
    let mut s = Settings::default();
    s.select(peer, sync, dir.to_owned()).unwrap();
    serde_json::from_value(serde_json::to_value(s).unwrap()).unwrap()
}

#[test]
fn browse_download_and_revoke() {
    let left = tempdir().unwrap();
    let right = tempdir().unwrap();
    let sub = left.path().join("资料");
    fs::create_dir(&sub).unwrap();
    for i in 0..PAGE {
        fs::write(sub.join(format!("{i}.txt")), []).unwrap();
    }
    fs::write(sub.join("test.txt"), vec![b'a'; 1_050_000]).unwrap();
    fs::write(sub.join(".secret"), b"hidden").unwrap();
    fs::write(right.path().join("test.txt"), b"mine").unwrap();
    let s = grant("right", left.path(), false);
    let mut pair = Pair::start(&s, &Settings::default());
    pair.until(|_, r| r.entries.len() == PAGE + 2 && r.entries[PAGE + 1].path == "资料/test.txt");
    pair.b
        .send(Command::Act(Action::Download {
            path: "资料/test.txt".into(),
            directory: right.path().to_owned(),
        }))
        .unwrap();
    pair.until(|_, r| r.notice.contains("已保存"));
    assert_eq!(fs::read(right.path().join("test.txt")).unwrap(), b"mine");
    assert_eq!(
        fs::read(right.path().join("test 2.txt")).unwrap(),
        vec![b'a'; 1_050_000]
    );
    pair.a
        .send(Command::Settings(s.effective(false, true)))
        .unwrap();
    pair.until(|_, r| r.supported && r.share.is_none() && r.entries.is_empty());
    pair.stop();
}

fn read_contents(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut values = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with('.') {
            values.push(fs::read_to_string(entry.path())?);
        }
    }
    values.sort();
    Ok(values)
}

fn contents(dir: &Path) -> Vec<String> {
    read_contents(dir).unwrap()
}

// A conflict moves the old name aside before publishing the new version.
// If a name vanished between listing and opening, retry the whole sample
// on the next bounded Pair::until iteration, never compare partial results.
fn sample(dir: &Path) -> Option<Vec<String>> {
    match read_contents(dir) {
        Ok(files) => Some(files),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => panic!("cannot read {dir:?}: {e}"),
    }
}

#[test]
fn offline_edits_conflict_and_delete_recovery() {
    let (l, r) = (tempdir().unwrap(), tempdir().unwrap());
    let (left, right) = (l.path(), r.path());
    let (a, b) = (grant("right", left, true), grant("left", right, true));
    fs::write(left.join("one"), "from-left").unwrap();
    fs::write(right.join("two"), "from-right").unwrap();
    let mut pair = Pair::start(&a, &b);
    pair.until(|_, _| contents(left).len() == 2 && contents(right).len() == 2);
    assert_eq!(pair.gets, 2);
    pair.stop();

    // A subsequent equal inventory must establish a persistent common base
    // even when there was no opportunity to deliver the previous ACKs.
    let mut pair = Pair::start(&a, &b);
    pair.until(|l, r| l.sync_status.contains("完成") && r.sync_status.contains("完成"));
    assert_eq!(pair.gets, 0);
    pair.stop();

    fs::write(left.join("one"), "edited").unwrap();
    fs::remove_file(left.join("two")).unwrap();
    let mut pair = Pair::start(&a, &b);
    pair.until(|_, _| {
        contents(left) == ["edited", "from-right"] && contents(right) == contents(left)
    });
    assert_eq!(pair.gets, 2);
    pair.stop();

    fs::write(left.join("two"), "version-A").unwrap();
    fs::write(right.join("two"), "version-B").unwrap();
    let mut pair = Pair::start(&a, &b);
    pair.until(|_, _| {
        [left, right]
            .iter()
            .any(|dir| sample(dir).is_some_and(|files| files.len() == 3))
    });
    pair.a.send(Command::Act(Action::Refresh)).unwrap();
    pair.b.send(Command::Act(Action::Refresh)).unwrap();
    let expected = ["edited", "version-A", "version-B"];
    pair.until(|_, _| {
        [left, right]
            .iter()
            .all(|dir| sample(dir).is_some_and(|files| files == expected))
    });
    pair.stop();
    assert_eq!(contents(left), expected);
    assert_eq!(contents(right), expected);
}

#[test]
fn follow_removals_requires_both_grants_and_preserves_old_names_and_edits() {
    let (left, right) = (tempdir().unwrap(), tempdir().unwrap());
    let (l, r) = (left.path(), right.path());
    let (mut a, mut b) = (grant("right", l, true), grant("left", r, true));
    a.follow_removals = true;
    for dir in [l, r] {
        for name in ["old", "gone", "edited"] {
            fs::write(dir.join(name), name).unwrap();
        }
    }
    let mut pair = Pair::start(&a, &b);
    pair.until(|l, r| {
        !r.follow_removals && l.sync_status.contains("完成") && r.sync_status.contains("完成")
    });
    pair.stop();
    fs::rename(l.join("old"), l.join("new")).unwrap();
    fs::remove_file(l.join("gone")).unwrap();
    fs::remove_file(l.join("edited")).unwrap();
    fs::write(r.join("edited"), "survives").unwrap();
    b.follow_removals = true;
    let mut pair = Pair::start(&a, &b);
    pair.until(|_, _| {
        !r.join("old").exists() && !r.join("gone").exists() && l.join("edited").exists()
    });
    pair.stop();
    assert_eq!(contents(l), ["old", "survives"]);
    assert_eq!(contents(r), contents(l));
    let mut restored = Vec::new();
    for item in fs::read_dir(r.join(".twindesk-recovery")).unwrap() {
        restored.extend(contents(&item.unwrap().path()));
    }
    restored.sort();
    assert_eq!(restored, ["gone", "old"]);
}

#[test]
fn peer_gate_limits_and_no_unsolicited_writes() {
    let dir = tempdir().unwrap();
    let mut session = Session {
        settings: grant("someone-else", dir.path(), true).effective(true, true),
        view: View {
            peer_id: "right".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    session.advertise();
    assert!(matches!(
        session.wire.pop_front(),
        Some(Message::Hello {
            share: None,
            sync: None,
            ..
        })
    ));
    session.remote = token();
    session
        .receive(Message::Chunk {
            id: token(),
            seq: 0,
            data: "eA==".into(),
        })
        .unwrap();
    session
        .receive(Message::Get {
            epoch: session.epoch.clone(),
            sync: true,
            path: "../x".into(),
            id: token(),
            blocks: None,
        })
        .unwrap();
    assert!(session.up.is_none() && session.down.is_none() && contents(dir.path()).is_empty());
    for bad in [
        "..",
        "C:/a",
        "/tmp/x",
        "a/../../b",
        "a\\b",
        "file:stream",
        "con.txt",
        ".git/config",
        "x/.twindesk-state",
    ] {
        assert!(!disk::valid(bad), "{bad}");
    }
    let mut settings = grant("right", dir.path(), false);
    assert!(
        settings
            .select("right", true, dir.path().to_owned())
            .is_err()
    );
    assert!(settings.effective(false, true).directory(false).is_none());
}

#[test]
fn stopped_upload_withdraws_queued_chunks_reuse_and_end() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("file"), vec![1; transfer::REGION]).unwrap();
    let caps = SyncCaps {
        delta: true,
        ..Default::default()
    };
    let scan = Scan::start(root.clone(), Some(caps), None, false).unwrap();
    let items = loop {
        if let Some(result) = scan.poll() {
            break result.unwrap().0;
        }
        thread::yield_now();
    };
    let item = &items["file"];
    let mut session = Session {
        remote: token(),
        up: Some(Upload::new(token(), &root, item, true).unwrap()),
        ..Default::default()
    };
    session.step(Instant::now()).unwrap();
    assert!(matches!(session.wire.front(), Some(Message::Chunk { .. })));
    let id = session.up.as_ref().unwrap().id.clone();
    let other = token();
    session.wire.push_back(Message::Credit {
        id: other.clone(),
        received: 4,
    });
    session.wire.push_back(Message::List {
        epoch: session.remote.clone(),
    });
    session.receive(Message::Stop { id }).unwrap();
    assert!(session.up.is_none());
    assert!(matches!(session.wire.pop_front(), Some(Message::Credit { id, .. }) if id == other));
    assert!(matches!(
        session.wire.pop_front(),
        Some(Message::List { .. })
    ));
    assert!(session.wire.is_empty());

    let blocks = base64_simd::STANDARD.encode_to_string(item.blocks.as_flattened());
    let incremental = || {
        let mut up = Upload::new(token(), &root, item, true).unwrap();
        up.compare_blocks(item, &blocks);
        up
    };
    session.up = Some(incremental());
    session.step(Instant::now()).unwrap();
    assert!(matches!(session.wire.front(), Some(Message::Reuse { .. })));
    let deadline = session.up.as_ref().unwrap().at + TIMEOUT;
    let stopped = session.up.as_ref().unwrap().id.clone();
    session.step(deadline + Duration::from_millis(1)).unwrap();
    assert!(matches!(session.wire.pop_front(), Some(Message::Stop { id }) if id == stopped));
    assert!(session.up.is_none() && session.wire.is_empty());

    session.up = Some(incremental());
    session.step(Instant::now()).unwrap();
    assert!(matches!(
        session.wire.pop_front(),
        Some(Message::Reuse { .. })
    ));
    session.step(Instant::now()).unwrap();
    assert!(matches!(session.wire.front(), Some(Message::End { .. })));
    let id = session.up.as_ref().unwrap().id.clone();
    session.receive(Message::Stop { id }).unwrap();
    assert!(session.up.is_none() && session.wire.is_empty());

    // When End is still local the receiver would otherwise wait with an open
    // temporary file. Once it has left this queue, allow validation to finish.
    for handed_off in [false, true] {
        session.up = Some(incremental());
        session.step(Instant::now()).unwrap();
        assert!(matches!(
            session.wire.pop_front(),
            Some(Message::Reuse { .. })
        ));
        session.step(Instant::now()).unwrap();
        assert!(matches!(session.wire.front(), Some(Message::End { .. })));
        if handed_off {
            session.wire.pop_front();
        }
        let up = session.up.as_ref().unwrap();
        let stopped = up.id.clone();
        let expired = up.at + TIMEOUT + Duration::from_millis(1);
        session.step(expired).unwrap();
        session.step(expired).unwrap();
        if !handed_off {
            assert!(
                matches!(session.wire.pop_front(), Some(Message::Stop { id }) if id == stopped)
            );
        }
        assert!(session.up.is_none() && session.wire.is_empty());
    }
}

#[test]
fn stopped_download_withdraws_unsent_request_or_credit() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let entry = Entry {
        path: "file".into(),
        size: 5 * 64 * 1024,
        dir: false,
        hash: String::new(),
        changed: false,
        removed: false,
    };
    let mut session = Session {
        remote: token(),
        ..Default::default()
    };
    session.pull(entry.clone(), root.clone(), false).unwrap();
    let (reply, request) = flume::bounded(1);
    session.read = Some(reply);
    assert!(matches!(session.wire.front(), Some(Message::Get { .. })));
    session.action(Action::Mount(false)).unwrap();
    assert!(request.is_disconnected());
    assert!(!session.view.busy && session.down.is_none() && session.wire.is_empty());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);

    let data = base64_simd::STANDARD.encode_to_string(vec![1; 64 * 1024]);
    for peer_stopped in [true, false] {
        session.pull(entry.clone(), root.clone(), false).unwrap();
        let Some(Message::Get { id, .. }) = session.wire.pop_front() else {
            panic!("expected request");
        };
        for seq in 0..4 {
            session.block(id.clone(), seq, Some(data.clone())).unwrap();
        }
        assert!(matches!(
            session.wire.front(),
            Some(Message::Credit { received: 4, .. })
        ));
        let other = token();
        session.wire.push_back(Message::Done { id: other.clone() });
        if peer_stopped {
            session.receive(Message::Stop { id: id.clone() }).unwrap();
        } else {
            let deadline = session.down.as_ref().unwrap().at + TIMEOUT;
            session.step(deadline + Duration::from_millis(1)).unwrap();
        }
        assert!(!session.view.busy && session.down.is_none());
        assert!(matches!(session.wire.pop_front(), Some(Message::Done { id }) if id == other));
        if !peer_stopped {
            assert!(
                matches!(session.wire.pop_front(), Some(Message::Stop { id: stopped }) if stopped == id)
            );
        }
        assert!(session.wire.is_empty());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }
}

#[test]
fn invalid_digest_cancel_and_late_destination_never_clobber() {
    let d = tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let entry = Entry {
        path: "sub/file".into(),
        size: 1,
        dir: false,
        hash: String::new(),
        changed: false,
        removed: false,
    };
    let mut down = Download::new(root.clone(), entry.clone(), None, false).unwrap();
    down.write(0, "eA==".into()).unwrap();
    assert!(down.finish("bad".into()).is_err());
    drop(down);
    let mut s = Session {
        down: Some(Download::new(root.clone(), entry, None, false).unwrap()),
        ..Default::default()
    };
    s.action(Action::Pause(true)).unwrap();
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    let hash = "2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881".to_string();
    let entry = Entry {
        path: "late".into(),
        size: 1,
        dir: false,
        hash: hash.clone(),
        changed: true,
        removed: false,
    };
    let mut down = Download::new(root.clone(), entry, None, true).unwrap();
    down.write(0, "eA==".into()).unwrap();
    down.finish(hash).unwrap();
    fs::write(root.join("late"), "mine").unwrap();
    assert!(down.publish().is_err());
    assert_eq!(contents(&root), ["mine"]);
}

#[cfg(unix)]
#[test]
fn links_neither_advertised_nor_followed_at_publication() {
    use std::os::unix::fs::symlink;
    let d = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    fs::write(outside.path().join("secret"), "secret").unwrap();
    fs::hard_link(outside.path().join("secret"), root.join("hard")).unwrap();
    symlink(outside.path(), root.join("escape")).unwrap();
    let scan = Scan::start(root.clone(), None, None, false).unwrap();
    loop {
        if let Some(items) = scan.poll() {
            assert!(items.unwrap().0.is_empty());
            break;
        }
        thread::yield_now();
    }
    let hash = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".to_owned();
    let entry = Entry {
        path: "escape/new".into(),
        size: 0,
        dir: false,
        hash: hash.clone(),
        changed: true,
        removed: false,
    };
    let mut down = Download::new(root, entry, None, true).unwrap();
    down.finish(hash).unwrap();
    assert!(down.publish().is_err());
    assert!(!outside.path().join("new").exists());
}

#[test]
fn archived_copy_can_be_exported_without_publishing_or_overwriting() {
    let root = tempdir().unwrap();
    let sync = root.path().join("sync");
    let share = root.path().join("share");
    let local = root.path().join("local");
    let slot = sync.join(".twindesk-recovery").join(token());
    fs::create_dir_all(slot.join("nested")).unwrap();
    fs::create_dir(&share).unwrap();
    fs::create_dir(&local).unwrap();
    let file = slot.join("nested/report.txt");
    fs::write(&file, "archived").unwrap();
    let mut settings = grant("peer", &sync, true);
    settings.select("peer", false, share.clone()).unwrap();
    let version = settings.versions().unwrap().pop().unwrap();
    assert!(version.export_copy(&settings, &slot).is_err());
    assert!(version.export_copy(&settings, &share).is_err());
    let original = local.join("report.txt");
    fs::write(&original, "existing").unwrap();
    let exported = version.export_copy(&settings, &local).unwrap();
    assert_eq!(exported.parent().unwrap(), local.canonicalize().unwrap());
    assert_eq!(fs::read(&exported).unwrap(), b"archived");
    assert_eq!(fs::read(&original).unwrap(), b"existing");
    assert!(!sync.join("nested").exists());
    let restored = version.restore_copy(&settings).unwrap();
    assert_eq!(fs::read(restored).unwrap(), b"archived");
    assert_eq!(fs::read(&file).unwrap(), b"archived");
    settings.select("peer", true, sync).unwrap();
    assert!(version.export_copy(&settings, &local).is_err());
    assert_eq!(fs::read_dir(local).unwrap().count(), 2);
}

#[test]
fn idle_folder_worker_respects_deadlines_and_pending_work() {
    let mut session = Session::default();
    assert_eq!(session.wait(), Duration::from_secs(1));
    session.next_scan = Some(Instant::now() + Duration::from_millis(100));
    assert!(session.wait() <= Duration::from_millis(100));
    session.next_scan = Some(Instant::now());
    assert_eq!(session.wait(), Duration::ZERO);
    session.next_scan = None;
    session.sync.requested = true;
    session.snapshot = Some(BTreeMap::new());
    assert_eq!(session.wait(), Duration::ZERO);
}

fn populate_removals(session: &mut Session, count: usize) {
    for n in 0..count {
        let path = format!("item-{n}");
        session.sync.removed.insert(
            path.clone(),
            Entry {
                path,
                dir: false,
                size: 0,
                hash: "a".repeat(64),
                changed: false,
                removed: true,
            },
        );
    }
}

#[test]
fn pagination_defers_a_due_scan_only_while_the_peer_advances() {
    let now = Instant::now();
    let mut session = Session {
        epoch: token(),
        remote: token(),
        next_scan: Some(now),
        ..Default::default()
    };
    populate_removals(&mut session, 2 * PAGE + 1);
    let epoch = session.epoch.clone();
    let next = |offset| Message::Next {
        epoch: epoch.clone(),
        sync: true,
        offset,
    };
    session.send_page(true, 0);
    session.sync.next_page = Some((PAGE, now)); // simulate a stalled peer
    session.receive(next(PAGE + 1)).unwrap();
    assert_eq!(session.scan_deadline(), Some(now));
    session.receive(next(PAGE)).unwrap();
    assert!(session.scan_deadline().unwrap() >= now + TIMEOUT);
    assert_eq!(session.wait(), Duration::from_secs(1));
    session.receive(next(2 * PAGE)).unwrap();
    assert_eq!(session.scan_deadline(), Some(now));
    assert_eq!(session.wait(), Duration::ZERO);
}

#[test]
fn scheduled_checks_merge_events_without_losing_manual_refresh() {
    let now = Instant::now();
    let mut session = Session {
        last_scan: Some(now),
        next_scan: Some(now + WATCH_INTERVAL),
        ..Default::default()
    };
    session.scan_soon(now);
    session.scan_soon(now + Duration::from_secs(1));
    assert_eq!(session.next_scan, Some(now + MIN_INTERVAL));
    session.next_scan = Some(now);
    session.scan_soon(now + MIN_INTERVAL);
    assert_eq!(session.next_scan, Some(now));
}

#[test]
fn immediate_pause_checkpoints_both_peers_before_a_one_sided_deletion() {
    let (left, right) = (tempdir().unwrap(), tempdir().unwrap());
    let (l, r) = (left.path(), right.path());
    let (mut a, mut b) = (grant("right", l, true), grant("left", r, true));
    a.follow_removals = true;
    b.follow_removals = true;
    for dir in [l, r] {
        fs::write(dir.join("gone"), "original").unwrap();
        fs::write(dir.join("edited"), "original").unwrap();
    }
    let mut pair = Pair::start(&a, &b);
    pair.until(|x, y| {
        [x, y]
            .iter()
            .all(|v| v.follow_removals && v.sync_status.contains("完成"))
    });
    // No delay for the normal one-second batch. The left side resets on
    // Pause, the right side resets on the new Hello without a sync grant.
    pair.a.send(Command::Act(Action::Pause(true))).unwrap();
    pair.until(|x, y| x.paused && y.sync_status.contains("等待"));
    for (dir, id) in [(l, &a.sync_id), (r, &b.sync_id)] {
        assert!(dir.join(format!(".twindesk-{id}.json")).is_file());
    }
    fs::remove_file(l.join("gone")).unwrap();
    fs::write(l.join("edited"), "updated").unwrap();
    pair.a.send(Command::Act(Action::Pause(false))).unwrap();
    pair.until(|_, _| !r.join("gone").exists() || l.join("gone").exists());
    pair.stop();
    assert_eq!(contents(l), ["updated"]);
    assert_eq!(contents(r), ["updated"]);
}

// Occupy the index destination with a directory. This reliably fails the
// atomic persist, including on privileged test runners and Windows.
fn blocked_checkpoint(root: &Path) -> (Session, PathBuf) {
    let settings = grant("right", root, true).effective(true, true);
    let remote_sync = token();
    let mut index = Index::open(root, &settings.sync_id, &remote_sync).unwrap();
    let path = root.join(format!(".twindesk-{}.json", settings.sync_id));
    fs::create_dir(&path).unwrap();
    for n in 0..32 {
        index.record(&Entry {
            path: format!("note-{n}"),
            dir: false,
            size: 1,
            hash: format!("{n:064x}"),
            changed: false,
            removed: false,
        });
    }
    let session = Session {
        view: View {
            peer_id: "right".into(),
            ..View::default()
        },
        settings,
        epoch: token(),
        remote: token(),
        remote_sync: Some(remote_sync),
        index: Some(index),
        ..Default::default()
    };
    (session, path)
}

#[test]
fn checkpoint_failure_does_not_block_pause_or_follow_a_new_grant() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (mut s, target) = blocked_checkpoint(&root);
    s.action(Action::Pause(true)).unwrap();
    assert!(s.view.paused && s.root(true).is_none());
    assert_eq!(s.view.sync_status, INDEX_UNSAVED);
    assert!(s.index.as_ref().is_some_and(Index::pending));
    fs::remove_dir(&target).unwrap();
    // A new Hello while paused must not retry a failed checkpoint.
    s.start();
    s.save_index(Instant::now() + TIMEOUT);
    assert!(!target.exists());
    s.action(Action::Pause(false)).unwrap();
    s.save_index(Instant::now());
    assert!(target.is_file() && s.index_retry.is_none());
    assert!(s.next_scan.is_some());

    let (mut s, target) = blocked_checkpoint(&root);
    s.action(Action::Pause(true)).unwrap();
    fs::remove_dir(&target).unwrap();
    s.settings.revoke(true);
    s.start();
    assert!(s.index.is_none() && s.index_retry.is_none() && !target.exists());
    s.settings.select("right", true, root.clone()).unwrap();
    s.action(Action::Pause(false)).unwrap();
    assert!(s.index.is_none() && !target.exists());
    assert!(
        !root
            .join(format!(".twindesk-{}.json", s.settings.sync_id))
            .exists()
    );
}

#[test]
fn blocked_sync_releases_the_peers_pending_inventory_before_recovery() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (mut s, target) = blocked_checkpoint(&root);
    s.save_index(Instant::now());
    let retry = s.index_retry.unwrap();
    s.wire.clear();
    fs::remove_dir(&target).unwrap();
    s.start();
    assert!(!target.exists() && s.index_retry == Some(retry));
    let mut peer = Session {
        remote: s.epoch.clone(),
        epoch: s.remote.clone(),
        settings: grant("left", &root, true).effective(true, true),
        view: View {
            peer_id: "left".into(),
            ..Default::default()
        },
        remote_sync: Some(s.settings.sync_id.clone()),
        remote_events: true,
        ..Default::default()
    };
    peer.sync.requested = true;
    populate_removals(&mut peer, PAGE + 1);
    peer.send_page(true, 0);
    assert!(peer.sync.next_page.is_some());
    s.receive(peer.wire.pop_front().unwrap()).unwrap();
    peer.receive(s.wire.pop_front().unwrap()).unwrap();
    assert!(!peer.sync.requested && peer.sync.next_page.is_none());
    assert!(s.snapshot.is_none() && s.next_scan.is_none());
    s.action(Action::SyncNow).unwrap();
    s.save_index(Instant::now());
    assert!(target.is_file() && s.next_scan.is_some());
    s.send_page(true, 0);
    peer.receive(s.wire.pop_front().unwrap()).unwrap();
    assert!(peer.snapshot.is_some() && peer.next_scan.is_some());
}

#[test]
fn failed_index_write_backs_off_without_stalling_a_read_only_upload() {
    let (sync, share) = (tempdir().unwrap(), tempdir().unwrap());
    let root = share.path().canonicalize().unwrap();
    let (mut s, target) = blocked_checkpoint(&sync.path().canonicalize().unwrap());
    s.settings.select("right", false, root.clone()).unwrap();
    fs::write(root.join("file"), vec![1; transfer::REGION]).unwrap();
    let scan = Scan::start(root.clone(), None, None, false).unwrap();
    let items = loop {
        if let Some(result) = scan.poll() {
            break result.unwrap().0;
        }
        thread::yield_now();
    };
    let id = token();
    s.up = Some(Upload::new(id.clone(), &root, &items["file"], false).unwrap());
    let now = Instant::now();
    s.step(now).unwrap();
    assert_eq!(s.view.sync_status, INDEX_BLOCKED);
    assert!(s.snapshot_view().index_blocked);
    assert!(matches!(
        s.wire.pop_front(),
        Some(Message::Unavailable { sync: true, .. })
    ));
    assert!(
        matches!(s.wire.pop_front(), Some(Message::Chunk { id: sent, seq: 0, .. }) if sent == id)
    );
    let retry = s.index_retry.unwrap();
    s.dirty = false;
    s.step(retry).unwrap();
    assert!(!s.dirty && s.index_retry.unwrap() > retry);
    assert!(matches!(
        s.wire.pop_front(),
        Some(Message::Chunk { seq: 1, .. })
    ));
    fs::remove_dir(&target).unwrap();
    s.step(retry + Duration::from_millis(1)).unwrap();
    assert!(!target.exists());
    assert!(matches!(
        s.wire.pop_front(),
        Some(Message::Chunk { seq: 2, .. })
    ));
    s.step(s.index_retry.unwrap()).unwrap();
    assert!(target.is_file() && s.index_retry.is_none());
    assert!(!s.snapshot_view().index_blocked);
    assert!(s.next_scan.is_some() && s.last_full.is_none());
    assert!(matches!(
        s.wire.pop_front(),
        Some(Message::Chunk { seq: 3, .. })
    ));
}

#[test]
fn sync_now_and_resume_rediscover_local_changes() {
    let (left, right) = (tempdir().unwrap(), tempdir().unwrap());
    let (l, r) = (left.path(), right.path());
    let (a, b) = (grant("right", l, true), grant("left", r, true));
    let mut pair = Pair::start(&a, &b);
    pair.until(|x, y| [x, y].iter().all(|v| v.sync_status.contains("完成")));
    fs::write(l.join("restored"), "one").unwrap();
    pair.a.send(Command::Act(Action::SyncNow)).unwrap();
    pair.until(|_, _| r.join("restored").is_file());
    pair.a.send(Command::Act(Action::Pause(true))).unwrap();
    pair.until(|x, y| x.paused && !x.watching && y.sync_status.contains("等待"));
    fs::write(l.join("changed"), "two").unwrap();
    pair.a.send(Command::Act(Action::Pause(false))).unwrap();
    pair.until(|_, _| r.join("changed").is_file());
    pair.stop();
    assert_eq!(fs::read(r.join("restored")).unwrap(), b"one");
    assert_eq!(fs::read(r.join("changed")).unwrap(), b"two");
}

#[test]
fn watched_nested_changes_trigger_inventory_before_periodic_check() {
    let (left, right) = (tempdir().unwrap(), tempdir().unwrap());
    let (l, r) = (left.path(), right.path());
    fs::create_dir(l.join("nested")).unwrap();
    fs::create_dir(r.join("nested")).unwrap();
    let (a, b) = (grant("right", l, true), grant("left", r, true));
    let mut pair = Pair::start(&a, &b);
    pair.until(|x, y| [x, y].iter().all(|v| v.sync_status.contains("完成")));
    fs::write(l.join("nested/report"), "updated").unwrap();
    pair.until(|_, _| r.join("nested/report").is_file());
    pair.stop();
    assert_eq!(fs::read(r.join("nested/report")).unwrap(), b"updated");
}

#[test]
fn refresh_during_scan_keeps_a_full_check_pending_without_refreshing_share() {
    let root = tempdir().unwrap();
    let mut session = Session {
        settings: grant("right", root.path(), true).effective(true, true),
        view: View {
            peer_id: "right".into(),
            ..Default::default()
        },
        remote_sync: Some(token()),
        ..Default::default()
    };
    session.start();
    session.step(Instant::now()).unwrap();
    assert!(session.sync.scan.is_some());
    session.view.share = Some("shared".into());
    session.action(Action::SyncNow).unwrap();
    assert!(!session.share.requested);
    let start = Instant::now();
    while session.sync.scan.is_some() {
        assert!(start.elapsed() < Duration::from_secs(3));
        session.poll_scan(true).unwrap();
        thread::yield_now();
    }
    assert!(session.last_full.is_none());
    assert!(session.next_scan.is_some_and(|at| at <= Instant::now()));
    assert!(!session.view.watching);
    session.wire.clear();
    assert!(session.sync.requested);
    let now = Instant::now();
    session.sync.next_page = Some((PAGE, now));
    session.step(Instant::now()).unwrap();
    assert!(session.sync.scan.is_some());
    assert!(session.sync.next_page.is_none());
    assert!(!session.sync.requested);
    session.snapshot = Some(BTreeMap::new());
    assert!(!session.wait().is_zero());
    while session.sync.scan.is_some() {
        assert!(start.elapsed() < Duration::from_secs(3));
        session.poll_scan(true).unwrap();
        thread::yield_now();
    }
    assert!(session.sync.requested);
    assert_eq!(session.wait(), Duration::ZERO);
    assert_eq!(session.next_scan, session.last_full.map(|t| t + INTERVAL));
}

#[test]
fn cleanup_preserves_the_latest_archive_and_live_files() {
    let root = tempdir().unwrap();
    let settings = grant("peer", root.path(), true);
    let recovery = root.path().join(".twindesk-recovery");
    let first = recovery.join(token());
    let latest = recovery.join(token());
    let relative = "docs/report";
    for (base, contents) in [
        (root.path(), "live"),
        (first.as_path(), "old"),
        (latest.as_path(), "newer"),
    ] {
        fs::create_dir_all(base.join("docs")).unwrap();
        fs::write(base.join(relative), contents).unwrap();
    }
    let mut versions = settings.versions().unwrap();
    versions.sort_by_key(|v| v.bytes);
    let mut old = versions.remove(0);
    let keep = versions.remove(0);
    old.archived = std::time::UNIX_EPOCH;
    assert!(keep.prune_older(&settings, &old).is_err());
    assert!(
        old.prune_older(&grant("peer", root.path(), true), &keep)
            .is_err()
    );
    fs::write(first.join("note"), "manual").unwrap();
    assert!(old.prune_older(&settings, &keep).is_err());
    fs::remove_file(first.join("note")).unwrap();
    old.prune_older(&settings, &keep).unwrap();
    assert!(!first.exists());
    assert_eq!(fs::read(latest.join(relative)).unwrap(), b"newer");
    assert_eq!(fs::read(root.path().join(relative)).unwrap(), b"live");
    assert!(old.prune_older(&settings, &keep).is_err());
}

#[test]
fn cleanup_rejects_stale_candidates_and_missing_keepers() {
    let root = tempdir().unwrap();
    let settings = grant("peer", root.path(), true);
    let recovery = root.path().join(".twindesk-recovery");
    let first = recovery.join(token());
    let last = recovery.join(token());
    for (slot, data) in [(&first, "old"), (&last, "latest")] {
        fs::create_dir_all(slot.join("docs")).unwrap();
        fs::write(slot.join("docs/file"), data).unwrap();
    }
    let mut versions = settings.versions().unwrap();
    versions.sort_by_key(|v| v.bytes);
    let mut old = versions.remove(0);
    let keep = versions.remove(0);
    old.archived = std::time::UNIX_EPOCH;
    fs::rename(last.join("docs/file"), last.join("docs/stashed")).unwrap();
    assert!(old.prune_older(&settings, &keep).is_err());
    assert!(first.join("docs/file").is_file());
    fs::rename(last.join("docs/stashed"), last.join("docs/file")).unwrap();
    let keep = settings
        .versions()
        .unwrap()
        .into_iter()
        .find(|v| v.bytes == 6)
        .unwrap();
    fs::remove_file(first.join("docs/file")).unwrap();
    fs::write(first.join("docs/file"), "new").unwrap();
    assert!(old.prune_older(&settings, &keep).is_err());
    assert_eq!(fs::read(first.join("docs/file")).unwrap(), b"new");
    #[cfg(unix)]
    {
        let outside = tempdir().unwrap();
        fs::write(outside.path().join("file"), "outside").unwrap();
        fs::remove_file(first.join("docs/file")).unwrap();
        fs::remove_dir(first.join("docs")).unwrap();
        std::os::unix::fs::symlink(outside.path(), first.join("docs")).unwrap();
        assert!(old.prune_older(&settings, &keep).is_err());
        assert_eq!(fs::read(outside.path().join("file")).unwrap(), b"outside");
        assert_eq!(settings.versions().unwrap().len(), 1);
    }
}
