//! File clipboard: publish metadata for an explicit local copy, then transfer
//! the enumerated files only when the peer consumes this one-shot offer.
use crate::{Event, IDLE, MAX_FILES, MAX_SIZE, Output, Settings, identifier, paths, send};
use flume::{Receiver, RecvError};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub type Prepared = Result<Selection, &'static str>;
pub struct Selection {
    id: String,
    plan: send::Plan,
    offer: Value,
    auto: bool,
}

// Check the encoded size without buffering a second copy of the manifest.
struct Budget(usize);

impl io::Write for Budget {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(buf.len())
            .ok_or(io::ErrorKind::FileTooLarge)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn prepare(paths: Vec<PathBuf>, auto: bool, tx: &flume::Sender<Prepared>) -> Prepared {
    let plan = send::Plan::build(paths, tx)?;
    let id = Uuid::new_v4().to_string();
    let offer = plan.manifest(&id, auto, tx)?;
    serde_json::to_writer(Budget(2_000_000), &offer).map_err(|_| "文件清单过大，请分批复制")?;
    Ok(Selection {
        id,
        plan,
        offer,
        auto,
    })
}

const LIFETIME: Duration = Duration::from_secs(30 * 60);
const MAX_GRANTS: usize = 8;

#[test]
fn replacing_an_unsent_offer_keeps_only_the_latest_manifest() {
    let root = tempfile::tempdir().unwrap();
    let mut clipboard = Clipboard::default();
    let mut output = Output::new(flume::bounded(16).0);
    for name in ["first.txt", "新文件.txt"] {
        let path = root.path().join(name);
        fs::write(&path, b"abc").unwrap();
        clipboard.copy(vec![path], true, &mut output);
        let result = clipboard.preparing.as_ref().unwrap().recv();
        clipboard.prepared(result, &mut output);
        assert_eq!(output.wire.len(), 1);
        let offer = &output.wire[0];
        assert_eq!(offer["items"][0]["name"], name);
        assert_eq!(offer["list"][0]["rel"], name);
        assert!(Manifest::automatic(offer).is_some());
        let len = serde_json::to_vec(offer).unwrap().len();
        assert!(serde_json::to_writer(Budget(len), offer).is_ok());
        assert!(serde_json::to_writer(Budget(len - 1), offer).is_err());
    }
    let sent = output.wire.pop_front().unwrap();
    clipboard.cancel(&mut output);
    assert_eq!(
        output.wire.pop_front().unwrap(),
        json!({"t":"fclip.gone","id":sent["id"]})
    );
}

#[test]
fn flat_summary_never_substitutes_for_a_directory_or_automatic_grant() {
    let item = json!({"t":"fclip.offer","id":"phone","items":[
        {"name":"item","dir":false,"size":3}
    ],"files":1,"bytes":3});
    let manifest = Manifest::parse(&item).unwrap();
    assert!(
        !manifest.matches(&json!({"batch":"phone","count":1,"index":0,"rel":"other","size":3}))
    );
    for patch in [
        json!({"auto":true}),
        json!({"list":null}),
        json!({"dirs":["sub"]}),
        json!({"files":2}),
        json!({"bytes":99}),
        json!({"items":[{"name":"dir","dir":true,"size":3}]}),
        json!({"items":[{"name":"sub/item","dir":false,"size":3}]}),
        json!({"items":[{"name":"../item","dir":false,"size":3}]}),
    ] {
        let mut bad = item.clone();
        bad.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(Manifest::parse(&bad).is_none());
    }
}

pub(super) struct Manifest {
    id: String,
    token: String,
    pub directory: Option<PathBuf>,
    receipt: Option<flume::Sender<Vec<PathBuf>>>,
    saved: Vec<PathBuf>,
    stage: Option<Arc<Stage>>,
    entries: Vec<(String, u64)>,
    touched: Instant,
}

impl Manifest {
    pub fn automatic(m: &Value) -> Option<Self> {
        if m["t"] != "fclip.offer" || m["auto"] != true {
            return None;
        }
        Self::parse(m)
    }

    fn parse(m: &Value) -> Option<Self> {
        let id = identifier(&m["id"])?;
        // Android FileClip.copy sends only a flat items array. Never fall
        // back from a malformed detailed manifest, or grant automatic paste
        // using a summary (a desktop summary can represent whole folders).
        let flat = m.get("list").is_none();
        if flat && (m.get("auto").is_some() || m.get("dirs").is_some()) {
            return None;
        }
        let list = m[if flat { "items" } else { "list" }].as_array()?;
        if !(1..=MAX_FILES).contains(&list.len()) || m["files"].as_u64() != Some(list.len() as u64)
        {
            return None;
        }
        let mut entries = Vec::with_capacity(list.len());
        let mut names = HashSet::new();
        let mut next = HashMap::new();
        let mut total = 0u64;
        for entry in list {
            let rel = if flat {
                let name = entry["name"].as_str()?;
                if entry["dir"] != false
                    || entry.get("rel").is_some()
                    || name.contains(['/', '\\'])
                    || name.len() > 255
                {
                    return None;
                }
                // Files.kt numbers duplicate basenames when it sends the
                // actual offers. Derive this exact path before user consent.
                let mut unique = name.to_owned();
                while !names.insert(unique.clone()) {
                    let number = next.entry(name).or_insert(2usize);
                    unique = match name.rsplit_once('.') {
                        Some((stem, ext)) => format!("{stem} {number}.{ext}"),
                        None => format!("{name} {number}"),
                    };
                    *number += 1;
                }
                if unique.len() > 255 {
                    return None;
                }
                unique
            } else {
                entry["rel"].as_str()?.to_owned()
            };
            paths::relative(&rel)?;
            let size = entry["size"].as_u64().filter(|n| *n <= MAX_SIZE)?;
            total = total.checked_add(size)?;
            entries.push((rel, size));
        }
        if m["bytes"].as_u64() != Some(total) {
            return None;
        }
        Some(Self {
            id: id.into(),
            token: Uuid::new_v4().to_string(),
            directory: None,
            receipt: None,
            saved: Vec::new(),
            stage: None,
            entries,
            touched: Instant::now(),
        })
    }

    // A cancelled, failed or expired batch drops the sender without a receipt.
    pub fn committed(&mut self, path: &std::path::Path) -> bool {
        if let Some(stage) = &self.stage
            && let Some(stamp) = file_stamp(path)
        {
            stage.files.lock().unwrap().push((path.to_owned(), stamp));
        }
        if self.receipt.is_some() {
            self.saved.push(path.to_owned());
        }
        self.stage.is_some()
    }

    pub fn requires_all(&self) -> bool {
        self.receipt.is_some()
    }

    pub fn finish(self) {
        if self.saved.len() == self.entries.len()
            && let Some(tx) = self.receipt
        {
            let _ = tx.try_send(self.saved);
        }
    }

    // The receiving batch owns the grant and rejects duplicate indices.
    // Match the exact advertised slot, even when offers arrive out of order.
    pub fn matches(&self, m: &Value) -> bool {
        m["batch"] == self.id
            && m["count"].as_u64() == Some(self.entries.len() as u64)
            && m["index"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .and_then(|i| self.entries.get(i))
                .is_some_and(|(rel, size)| m["rel"] == *rel && m["size"] == *size)
    }
}

// Delete only files committed by this batch. Users may have added other
// files to the receiving directory while the clipboard was active.
struct Stage {
    root: PathBuf,
    files: Mutex<Vec<(PathBuf, FileStamp)>>,
}

#[derive(PartialEq)]
struct FileStamp(u64, std::time::SystemTime, Option<std::time::SystemTime>);

fn file_stamp(path: &std::path::Path) -> Option<FileStamp> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || paths::linked(&meta) {
        return None;
    }
    Some(FileStamp(
        meta.len(),
        meta.modified().ok()?,
        meta.created().ok(),
    ))
}

impl Drop for Stage {
    fn drop(&mut self) {
        let root = &self.root;
        // Files from a folder normally arrive together. Avoid an rmdir
        // guaranteed to fail for every sibling but the last one. Recheck
        // each file independently, even if it shares the previous parent.
        let files = self.files.get_mut().unwrap();
        for group in files.chunk_by(|a, b| a.0.parent() == b.0.parent()) {
            let mut removed = false;
            let mut parent_ok = false;
            for (file, original) in group {
                parent_ok = paths::check_parent(root, file).is_ok();
                if parent_ok && file_stamp(file).as_ref() == Some(original) {
                    removed |= fs::remove_file(file).is_ok();
                }
            }
            if !removed || !parent_ok {
                continue;
            }
            let file = &group[0].0;
            for dir in file.ancestors().skip(1).take_while(|p| *p != root) {
                if fs::remove_dir(dir).is_err() {
                    break;
                }
            }
        }
        if paths::check_root(root).is_ok() {
            let _ = fs::remove_dir(root);
        }
    }
}

pub(super) struct Auto {
    pub id: String,
    stage: Arc<Stage>,
    sequence: u64,
    live: Arc<()>,
    receiver: Option<Receiver<Vec<PathBuf>>>,
}

#[derive(Default)]
pub struct Clipboard {
    pub preparing: Option<Receiver<Prepared>>,
    local: Option<(String, send::Plan, Instant, bool)>,
    remote: Option<Manifest>,
    grants: Vec<Manifest>,
    auto: Option<Auto>,
    recent_auto: crate::RecentBatches,
    preparing_auto: bool,
    sending_auto: Option<String>,
}

impl Clipboard {
    pub fn withdraw_copy(&mut self, sending: &mut send::Queue, output: &mut Output) {
        if self.preparing.is_some() && self.preparing_auto
            || self.local.as_ref().is_some_and(|m| m.3)
        {
            self.clear_local(output);
        }
        if let Some(id) = self.sending_auto.take()
            && sending.is_pasting(&id)
        {
            sending.revoke_grant(Some(&id), output);
        }
    }

    fn clear_local(&mut self, output: &mut Output) {
        self.preparing = None;
        if let Some((id, _, _, _)) = self.local.take() {
            let before = output.wire.len();
            output
                .wire
                .retain(|m| m["t"] != "fclip.offer" || m["id"] != id);
            if before == output.wire.len() {
                output.push(json!({"t":"fclip.gone","id":id}));
            }
        }
    }

    fn clear_remote(&mut self, output: &mut Output) {
        if self.remote.take().is_some() {
            output.paste = Some(Event::Paste(None));
        }
    }

    // The sender may be holding this request behind a long ordinary transfer.
    // Withdraw locally queued requests silently. For one that already left
    // our queue, cancel exactly its grant before it can hold another file.
    fn cancel_request(id: &str, output: &mut Output) {
        let before = output.wire.len();
        output
            .wire
            .retain(|m| m["t"] != "fclip.paste" || m["id"] != id);
        if before == output.wire.len() {
            output.push(json!({"t":"files.done","batch":id,"ok":false,"files":0}));
        }
    }

    fn revoke(&mut self, expired_only: bool, output: &mut Output) {
        self.grants.retain(|m| {
            if expired_only && m.touched.elapsed() < IDLE {
                return true;
            }
            Self::cancel_request(&m.id, output);
            if expired_only {
                output.paste_status("等待剪贴板文件超时");
            }
            false
        });
    }

    pub fn restrict(&mut self, settings: &Settings, changed: bool, output: &mut Output) {
        if !settings.copy {
            self.clear_local(output);
        }
        if !settings.paste || changed {
            self.clear_remote(output);
            self.revoke(false, output);
        }
    }

    pub fn expire(&mut self, output: &mut Output) {
        if self
            .local
            .as_ref()
            .is_some_and(|(_, _, at, _)| at.elapsed() > LIFETIME)
        {
            self.clear_local(output);
        }
        if self
            .remote
            .as_ref()
            .is_some_and(|m| m.touched.elapsed() > LIFETIME)
        {
            self.clear_remote(output);
        }
        self.revoke(true, output);
    }

    pub fn copy(&mut self, paths: Vec<PathBuf>, auto: bool, output: &mut Output) {
        self.clear_local(output);
        let (tx, rx) = flume::bounded(1);
        if thread::Builder::new()
            .name("file-clipboard".into())
            .spawn(move || {
                // Keep large folder manifests off the session worker so it
                // can still handle accepts, holds and newer clipboard copies.
                let _ = tx.send(prepare(paths, auto, &tx));
            })
            .is_ok()
        {
            self.preparing_auto = auto;
            self.preparing = Some(rx);
            output.paste_status("正在整理剪贴板文件…");
        } else {
            output.paste_status("无法准备剪贴板文件");
        }
    }

    pub fn prepared(&mut self, result: Result<Prepared, RecvError>, output: &mut Output) {
        self.preparing = None;
        let Selection {
            id,
            plan,
            offer,
            auto,
        } = match result.unwrap_or(Err("复制已中断")) {
            Ok(p) => p,
            Err(e) => return output.paste_status(e),
        };
        output.push(offer);
        self.local = Some((id, plan, Instant::now(), auto));
        output.paste_status(if auto {
            "已复制，等待对方接收剪贴板文件"
        } else {
            "已复制，等待对方粘贴"
        });
    }

    pub fn wire(
        &mut self,
        m: &Value,
        settings: &Settings,
        queue: &mut send::Queue,
        output: &mut Output,
    ) {
        let Some(id) = identifier(&m["id"]) else {
            return;
        };
        match m["t"].as_str() {
            Some("fclip.offer") if settings.paste => {
                self.clear_remote(output);
                if let Some(manifest) = Manifest::parse(m) {
                    output.paste = Some(Event::Paste(Some((
                        manifest.token.clone(),
                        manifest.entries.len(),
                    ))));
                    self.remote = Some(manifest);
                }
            }
            Some("fclip.gone") => {
                if self.remote.as_ref().is_some_and(|m| m.id == id) {
                    self.clear_remote(output);
                }
                if let Some(index) = self.grants.iter().position(|m| m.id == id) {
                    self.grants.swap_remove(index);
                    output
                        .wire
                        .retain(|v| v["t"] != "fclip.paste" || v["id"] != id);
                    output.paste_status("对方的剪贴板文件已不可用");
                }
            }
            Some("fclip.paste") => {
                if queue.is_pasting(id) {
                    return;
                }
                if settings.copy
                    && self
                        .local
                        .as_ref()
                        .is_some_and(|(key, _, at, _)| key == id && at.elapsed() < LIFETIME)
                    && let Some((id, plan, _, auto)) = self.local.take()
                {
                    if auto {
                        self.sending_auto = Some(id.clone());
                    }
                    queue.paste(id, plan, output);
                } else {
                    output.push(json!({"t":"fclip.gone","id":id}));
                }
            }
            _ => {}
        }
    }

    pub fn paste(
        &mut self,
        token: String,
        directory: Option<PathBuf>,
        receipt: Option<flume::Sender<Vec<PathBuf>>>,
        output: &mut Output,
    ) {
        let Some(m) = self
            .remote
            .as_mut()
            .filter(|m| m.token == token && m.touched.elapsed() < LIFETIME)
        else {
            return output.paste_status("对方的文件清单已更换，请重新粘贴");
        };
        if self.grants.len() >= MAX_GRANTS || self.grants.iter().any(|g| g.id == m.id) {
            return output.paste_status("正在等待前面的剪贴板文件");
        }
        if let Some(directory) = directory {
            let Ok(root) = paths::paste_root(&directory) else {
                return output.paste_status("粘贴目录不可用，请重新选择");
            };
            m.directory = Some(root);
        }
        m.receipt = receipt;
        m.touched = Instant::now();
        output.push(json!({"t":"fclip.paste","id":m.id}));
        self.grants.push(self.remote.take().unwrap());
        output.paste = Some(Event::Paste(None));
        output.paste_status("等待对方发送剪贴板文件");
    }

    /// Accept a peer's system-clipboard file copy without any UI, staging the
    /// files under the approved receive directory until the local clipboard
    /// moves on. Only the `auto` flag on a verified offer can trigger this.
    pub fn auto_offer(
        &mut self,
        mut manifest: Manifest,
        sequence: u64,
        settings: &Settings,
        output: &mut Output,
    ) {
        if self.grants.len() >= MAX_GRANTS || self.grants.iter().any(|m| m.id == manifest.id) {
            return output.paste_status("正在等待前面的剪贴板文件");
        }
        let root = match paths::clipboard_root(&settings.directory) {
            Ok(root) => root,
            Err(_) => {
                return output.paste_status("无法创建剪贴板暂存目录，请检查文件接收目录及写入权限");
            }
        };
        let (tx, rx) = flume::bounded(1);
        self.clear_remote(output);
        let id = manifest.id.clone();
        let stage = Arc::new(Stage {
            root: root.clone(),
            files: Mutex::default(),
        });
        manifest.stage = Some(stage.clone());
        manifest.directory = Some(root.clone());
        manifest.receipt = Some(tx);
        output.push(json!({"t":"fclip.paste","id":id}));
        self.recent_auto.remember(&id);
        self.grants.push(manifest);
        self.auto = Some(Auto {
            id,
            stage,
            sequence,
            live: Arc::new(()),
            receiver: Some(rx),
        });
        output.paste_status("正在接收对方的剪贴板文件…");
    }

    pub fn auto_receiver(&self) -> Option<&Receiver<Vec<PathBuf>>> {
        self.auto.as_ref()?.receiver.as_ref()
    }

    pub fn auto_done(&mut self, result: Result<Vec<PathBuf>, RecvError>, output: &mut Output) {
        let Some(auto) = &mut self.auto else {
            return;
        };
        auto.receiver = None;
        let root = &auto.stage.root;
        // Derive top-level selections only from completed local paths. A
        // folder copy must paste a folder, not a flattened list of children.
        let Ok(paths) = result else {
            self.auto = None;
            return output.paste_status("剪贴板文件接收中断，请重新复制");
        };
        let targets = (|| {
            // Receipts and stamps are recorded together in commit order.
            // The first file may have changed while the others arrived.
            let committed = auto.stage.files.lock().unwrap();
            if committed.len() != paths.len() {
                return None;
            }
            let mut items = std::collections::BTreeSet::new();
            for (path, (saved, stamp)) in paths.iter().zip(committed.iter()) {
                paths::check_parent(root, path).ok()?;
                if path != saved
                    || file_stamp(path).as_ref() != Some(stamp)
                    || path.canonicalize().ok()? != *path
                {
                    return None;
                }
                let top = path.strip_prefix(root).ok()?.iter().next()?;
                items.insert(root.join(top));
            }
            (!items.is_empty()).then(|| items.into_iter().collect())
        })();
        if let Some(paths) = targets {
            output.clipboard = Some(Event::ClipboardFiles(
                paths,
                auto.sequence,
                Arc::downgrade(&auto.live),
            ));
        } else {
            self.auto = None;
            output.paste_status("剪贴板暂存文件已变化或无法访问，请重新复制");
        }
    }

    pub fn superseded(&self, sequence: Option<u64>) -> bool {
        self.auto
            .as_ref()
            .is_some_and(|a| Some(a.sequence) != sequence)
    }

    pub fn take_auto(&mut self) -> Option<Auto> {
        self.auto.take()
    }

    pub fn auto_id(&self) -> Option<&str> {
        self.auto.as_ref().map(|a| a.id.as_str())
    }

    pub fn seen_auto(&self, id: &str) -> bool {
        self.recent_auto.contains(id)
    }

    pub fn drop_grant(&mut self, id: &str, output: &mut Output) {
        if let Some(index) = self.grants.iter().position(|m| m.id == id) {
            self.grants.swap_remove(index);
            Self::cancel_request(id, output);
        }
    }

    pub fn take_grant(&mut self, key: &str) -> Option<Manifest> {
        let index = self.grants.iter().position(|m| m.id == key)?;
        let grant = self.grants.swap_remove(index);
        (grant.touched.elapsed() < IDLE).then_some(grant)
    }

    pub fn cancel(&mut self, output: &mut Output) {
        self.clear_local(output);
        self.clear_remote(output);
        self.revoke(false, output);
    }
}
