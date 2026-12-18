//! TD-081/108. Explicit album passes and bounded, session-only polling.
use super::*;
use std::{
    collections::{HashSet, VecDeque},
    sync::Arc,
};
mod ledger;
use ledger::Ledger;
pub(super) use ledger::forget;

const INDEX: usize = 64;
const MAX_PAGES: usize = 16;
const MAX_FILES: usize = 32;
const MAX_HISTORY: usize = 128;
const POLLS: usize = 12;
const INTERVAL: Duration = Duration::from_secs(300);
const PREFIX: &str = "tdphoto-";
const WAIT_FILE: Duration = Duration::from_secs(120);

#[derive(Clone, Copy)]
pub enum BackupAction {
    Albums,
    Previous,
    Next,
    Start(usize),
    Watch(usize),
    Continue,
    Stop,
}

#[derive(Clone)]
pub struct Album {
    id: String,
    pub name: String,
}

#[derive(Clone, Default)]
pub struct BackupView {
    pub open: bool,
    pub revision: u64,
    pub active: bool,
    pub selected: Option<String>,
    pub watching: bool,
    pub more: bool,
    pub albums: Arc<[Album]>,
    pub page: usize,
    pub imported: usize,
    pub skipped: usize,
    pub failed: usize,
    pub notice: Option<&'static str>,
}

#[derive(serde::Serialize, serde::Deserialize, PartialEq)]
struct Source {
    name: String,
    at: i64,
    size: u64,
}

struct Asset {
    key: String,
    id: String,
    source: Source,
}

struct Pending {
    item: Asset,
    batch: String,
    accepted: Option<(String, u64)>,
}

struct Pass {
    ledger: Ledger,
    album: String,
    before: String,
    pages: usize,
    page_limit: usize,
    cursors: HashSet<String>,
    seen: HashSet<String>,
    todo: VecDeque<Asset>,
    next: Option<String>,
    pending: Option<Pending>,
}

#[derive(Default)]
pub(super) struct Backup {
    pub(super) view: BackupView,
    pub(super) deadline: Option<Instant>,
    pass: Option<Pass>,
    waiting: bool,
}

fn token(value: &Value, limit: usize) -> Option<&str> {
    value
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= limit && !v.chars().any(char::is_control))
}

fn albums(m: &Value) -> Option<Arc<[Album]>> {
    let rows = m["items"].as_array().filter(|v| v.len() <= 200)?;
    let mut seen = HashSet::new();
    let mut list = Vec::new();
    for row in rows {
        let id = token(&row["id"], 80)?;
        if seen.insert(id) {
            list.push(Album {
                id: id.into(),
                name: twindesk_session::display_name(row["name"].as_str().unwrap_or_default(), id),
            });
        }
    }
    Some(list.into())
}

impl Pass {
    fn index(&mut self, m: &Value, view: &mut BackupView) -> Option<()> {
        let rows = m["items"].as_array().filter(|v| v.len() <= INDEX)?;
        self.pages += 1;
        // Both phone hosts list newest first. The first snapshot establishes
        // a boundary. Ignore older rows exposed by deletions on later polls.
        let overlap_required = view.watching && !self.seen.is_empty();
        let mut prior = view.watching && self.pages == 1;
        for row in rows {
            let key = token(&row["key"], 256)?;
            let id = token(&row["id"], 20)?;
            let digits = id.strip_prefix('i')?;
            if digits.is_empty()
                || !digits.bytes().all(|c| c.is_ascii_digit())
                || row["video"] != false
            {
                return None;
            }
            if !self.seen.insert(key.to_owned()) {
                prior |= view.watching;
                continue;
            }
            if prior {
                continue;
            }
            let item = Asset {
                key: key.into(),
                id: id.into(),
                source: Source {
                    name: row["name"].as_str().filter(|s| s.len() <= 1024)?.to_owned(),
                    at: row["at"].as_i64()?,
                    size: row["size"].as_u64()?,
                },
            };
            if self.ledger.contains(&item) {
                view.skipped += 1;
            } else {
                self.todo.push_back(item);
            }
        }
        // A completely replaced page has no safe boundary for automatic
        // import. A manual pass can reconcile an album after large changes.
        if overlap_required && !prior {
            return None;
        }
        self.next = if m["more"].as_bool()? {
            let cursor = m["next"].as_str()?;
            if rows.is_empty() || !gallery::cursor(cursor) || cursor == self.before {
                return None;
            }
            if !view.watching && !self.cursors.insert(cursor.to_owned()) {
                return None;
            }
            (!view.watching).then(|| cursor.to_owned())
        } else {
            None
        };
        Some(())
    }
}

impl Backup {
    pub(super) fn publish(&self, state: &State) {
        state.edit(|v| v.phone.backup = self.view.clone());
    }

    fn finish(&mut self, msg: &'static str) {
        self.pass = None;
        self.waiting = false;
        self.view.more = false;
        self.view.watching = false;
        self.deadline = None;
        self.view.active = false;
        self.view.revision = self.view.revision.wrapping_add(1);
        self.view.notice = Some(msg);
    }

    pub(super) fn stop(&mut self, tx: &Sender<Value>, work: &Sender<files::Command>) -> Result<()> {
        if let Some((id, _)) = self
            .pass
            .as_ref()
            .and_then(|p| p.pending.as_ref())
            .and_then(|p| p.accepted.as_ref())
        {
            let cancel = json!({"t":"file.cancel","id":id});
            work.send_timeout(
                files::Command::Wire(cancel.clone()),
                Duration::from_millis(350),
            )
            .ok()
            .context("文件队列不可用")?;
            let _ = tx.try_send(cancel);
        }
        let revision = self.view.revision.wrapping_add(1);
        *self = Self::default();
        self.view.revision = revision;
        Ok(())
    }

    pub(super) fn on_deadline(
        &mut self,
        tx: &Sender<Value>,
        work: &Sender<files::Command>,
        can_poll: bool,
    ) -> Result<()> {
        if self.waiting {
            self.waiting = false;
            if !can_poll {
                self.finish("手机正在传输或当前无法访问相簿，已停止自动导入。");
            } else if let Some(pass) = self.pass.as_mut() {
                pass.next = Some(String::new());
                self.advance(tx);
            }
            return Ok(());
        }
        self.timeout(tx, work)
    }

    fn timeout(&mut self, tx: &Sender<Value>, work: &Sender<files::Command>) -> Result<()> {
        if self.pass.as_ref().is_some_and(|p| p.pending.is_some()) {
            self.view.failed += 1;
        }
        let counts = (self.view.imported, self.view.skipped, self.view.failed);
        self.stop(tx, work)?;
        self.view.open = true;
        (self.view.imported, self.view.skipped, self.view.failed) = counts;
        self.finish("增量导入已超时，请重新选择相簿。");
        Ok(())
    }

    fn request(&mut self, m: Value, wait: Duration, tx: &Sender<Value>) {
        if tx.try_send(m).is_err() {
            self.finish("手机连接繁忙，请重试。");
            return;
        }
        self.deadline = Some(Instant::now() + wait);
        self.view.active = true;
    }

    pub(super) fn act(
        &mut self,
        revision: u64,
        action: BackupAction,
        tx: &Sender<Value>,
        dir: &Path,
        destination: &Path,
        binding: [u8; 32],
    ) {
        if revision != self.view.revision || self.view.active {
            return;
        }
        use BackupAction::*;
        match action {
            Albums if !self.view.open => {
                self.view.open = true;
                self.view.revision = self.view.revision.wrapping_add(1);
                self.view.notice = Some("正在读取相簿…");
                self.request(json!({"t":"media.albums"}), TIMEOUT, tx);
            }
            Previous | Next => {
                let page = if matches!(action, Previous) {
                    self.view.page.saturating_sub(1)
                } else {
                    self.view.page + 1
                };
                if page < self.view.albums.len().div_ceil(PAGE) {
                    self.view.page = page;
                    self.view.revision = self.view.revision.wrapping_add(1);
                }
            }
            Continue if self.view.more => {
                let Some(pass) = self.pass.as_mut() else {
                    return;
                };
                self.view.more = false;
                self.view.imported = 0;
                self.view.skipped = 0;
                self.view.failed = 0;
                self.view.revision = self.view.revision.wrapping_add(1);
                pass.page_limit = (pass.pages + MAX_PAGES).min(MAX_HISTORY);
                self.advance(tx);
            }
            Start(i) | Watch(i) if self.view.open && i < PAGE => {
                let Some(album) = self.view.albums.get(self.view.page * PAGE + i) else {
                    return;
                };
                let Ok(ledger) = Ledger::load(dir, binding, destination) else {
                    self.finish("无法读取导入记录或接收目录，请检查后重试。");
                    return;
                };
                self.view.watching = matches!(action, Watch(_));
                self.view.more = false;
                self.view.selected = Some(album.name.clone());
                self.pass = Some(Pass {
                    ledger,
                    album: album.id.clone(),
                    before: String::new(),
                    pages: 0,
                    page_limit: MAX_PAGES,
                    cursors: HashSet::new(),
                    seen: HashSet::new(),
                    todo: VecDeque::new(),
                    next: Some(String::new()),
                    pending: None,
                });
                self.view.imported = 0;
                self.view.skipped = 0;
                self.view.failed = 0;
                self.view.revision = self.view.revision.wrapping_add(1);
                self.advance(tx);
            }
            _ => {}
        }
    }

    fn advance(&mut self, tx: &Sender<Value>) {
        let Some(pass) = self.pass.as_mut() else {
            return;
        };
        let full = self.view.imported + self.view.failed >= MAX_FILES;
        if !self.view.watching
            && (full && !pass.todo.is_empty()
                || pass.todo.is_empty()
                    && pass.next.is_some()
                    && (full || pass.pages >= pass.page_limit))
        {
            if pass.todo.is_empty() && pass.pages >= MAX_HISTORY {
                self.finish("已检查 128 页，更早的照片请手动选择。");
                return;
            }
            self.deadline = None;
            self.view.more = true;
            self.view.active = false;
            self.view.revision = self.view.revision.wrapping_add(1);
            self.view.notice = Some("本轮结束，可从当前位置继续补导。");
        } else if full && self.view.watching {
            self.finish("已请求 32 张，自动导入已停止。");
        } else if let Some(item) = pass.todo.pop_front() {
            if !pass.ledger.available(&item) {
                self.finish("导入记录已满，已停止。");
                return;
            }
            let batch = format!("{PREFIX}{}", uuid::Uuid::new_v4());
            let msg = json!({"t":"media.backup","batch":batch,"id":item.id});
            pass.pending = Some(Pending {
                item,
                batch,
                accepted: None,
            });
            self.view.notice = Some("正在导入新增照片…");
            self.request(msg, WAIT_FILE, tx);
        } else if let Some(before) = pass.next.take() {
            pass.before = before;
            let msg = json!({"t":"media.index","album":pass.album,"before":pass.before,"n":INDEX,"videos":false});
            self.view.notice = Some("正在检查已导入的照片…");
            self.request(msg, TIMEOUT, tx);
        } else if self.view.watching && pass.pages <= POLLS {
            self.waiting = true;
            self.deadline = Some(Instant::now() + INTERVAL);
            self.view.notice = Some("自动导入中，5 分钟后检查新照片。");
        } else {
            self.finish("已检查所选相簿。");
        }
    }

    pub(super) fn wire(&mut self, m: &Value, tx: &Sender<Value>) -> bool {
        if !self.view.active || self.waiting {
            return false;
        }
        match m["t"].as_str() {
            Some("media.albums") if self.pass.is_none() => {
                let Some(list) = albums(m) else {
                    self.finish("手机相簿列表无效，请重试。");
                    return true;
                };
                self.view.albums = list;
                self.finish(if self.view.albums.is_empty() {
                    "暂无可导入的相簿。"
                } else {
                    "请选择相簿，仅导入照片，不含视频。"
                });
            }
            Some("media.index") => {
                let Some(pass) = self.pass.as_mut() else {
                    return false;
                };
                if pass.pending.is_some() || m["album"] != pass.album || m["before"] != pass.before
                {
                    return false;
                }
                if pass.index(m, &mut self.view).is_none() {
                    self.finish("手机相簿列表无效，请重试。");
                } else {
                    self.advance(tx);
                }
            }
            Some("media.backup")
                if m["ok"] == false
                    && self
                        .pass
                        .as_ref()
                        .and_then(|p| p.pending.as_ref())
                        .is_some_and(|p| p.accepted.is_none() && m["batch"] == p.batch) =>
            {
                self.view.failed += 1;
                self.pass.as_mut().unwrap().pending = None;
                self.advance(tx);
            }
            _ => return false,
        }
        true
    }

    // Reserve this batch namespace even before an import starts. One UUID,
    // one file ID and one flat file; all file-worker checks still apply.
    pub(super) fn file(&mut self, m: &mut Value, tx: &Sender<Value>) -> bool {
        let pending = self.pass.as_mut().and_then(|p| p.pending.as_mut());
        let id = m["id"].as_str().unwrap_or_default();
        let accepted = pending
            .as_ref()
            .and_then(|p| p.accepted.as_ref())
            .is_some_and(|(file, _)| file == id);
        if m["t"] != "file.offer" {
            if accepted && m["t"] == "file.cancel" {
                self.view.failed += 1;
                self.finish("手机未能发送照片，请稍后重试。");
            } else if accepted && m["t"] == "file.end" {
                // A negative checksum result has no successful Done event.
                // Do not wait out the full large-file deadline for one.
                self.deadline = Some(Instant::now() + TIMEOUT);
            }
            return true;
        }
        if m["drop"] != "backup"
            && !m["batch"].as_str().is_some_and(|b| b.starts_with(PREFIX))
            && !accepted
        {
            return true;
        }
        if let Some(p) = pending
            && p.accepted.is_none()
            && m["drop"] == "backup"
            && m["batch"] == p.batch
            && m["index"] == 0
            && m["count"] == 1
            && m["bytes"] == m["size"]
            && let Some(size) = m["size"]
                .as_u64()
                .filter(|n| *n > 0 && *n <= 512 * 1024 * 1024)
            && (p.item.source.size == 0 || p.item.source.size == size)
            && token(&m["id"], 128).is_some()
            && m["rel"] == m["name"]
            && token(&m["name"], 1024).is_some_and(|name| !name.contains(['/', '\\', ':']))
            && m.get("to").is_none_or(|to| to == "")
        {
            p.accepted = Some((id.to_owned(), size));
            m["drop"] = json!("send");
            self.deadline = Some(Instant::now() + Duration::from_secs(600));
            return true;
        }
        if token(&m["id"], 128).is_some() {
            let _ = tx.try_send(json!({"t":"file.refuse","id":id,"why":"not_allowed"}));
        }
        if m["drop"] == "backup"
            && self
                .pass
                .as_ref()
                .and_then(|p| p.pending.as_ref())
                .is_some_and(|p| p.accepted.is_none() && m["batch"] == p.batch)
        {
            self.view.failed += 1;
            self.pass.as_mut().unwrap().pending = None;
            self.advance(tx);
        }
        false
    }

    pub(super) fn done(
        &mut self,
        batch: &str,
        path: &Path,
        dir: &Path,
        tx: &Sender<Value>,
    ) -> bool {
        let Some(pass) = self.pass.as_mut() else {
            return false;
        };
        let Some(item) = pass.pending.as_ref().filter(|p| p.batch == batch) else {
            return false;
        };
        let Some((_, size)) = item.accepted.as_ref() else {
            return false;
        };
        let size = *size;
        let item = pass.pending.take().unwrap();
        if pass.ledger.record(dir, item.item, path, size).is_err() {
            self.finish("照片已接收，但导入记录未保存。请检查接收目录。");
        } else {
            self.view.imported += 1;
            self.advance(tx);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{BackupAction::*, *};

    fn choose(dir: &Path, tx: &Sender<Value>, rx: &Receiver<Value>) -> Backup {
        let mut b = Backup::default();
        let m =
            json!({"t":"media.albums","items":[{"id":"-123","name":"Camera","n":3,"cover":"i1"}]});
        assert!(!b.wire(&m, tx));
        b.act(0, Albums, tx, dir, dir, [1; 32]);
        assert_eq!(rx.try_recv().unwrap()["t"], "media.albums");
        assert!(b.wire(&m, tx));
        b.act(b.view.revision, Start(0), tx, dir, dir, [1; 32]);
        let req = rx.try_recv().unwrap();
        assert_eq!(
            req,
            json!({"t":"media.index","album":"-123","n":64,"videos":false,"before":""})
        );
        b
    }

    fn index(id: &str) -> Value {
        json!({"t":"media.index","album":"-123","before":"","more":false,
           "items":[{"key":"A1/L0/001","id":id,"video":false,"name":"IMG.HEIC","at":100,"size":0}]})
    }

    #[test]
    fn receipt_matches_reserved_batch_and_survives_new_session_ids() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (tx, rx) = flume::bounded(8);
        let mut b = choose(&root, &tx, &rx);
        assert!(!b.wire(&json!({"t":"media.index","album":"wrong","before":""}), &tx));
        assert!(b.wire(&index("i5"), &tx));
        let request = rx.try_recv().unwrap();
        assert_eq!(request["id"], "i5");
        let batch = request["batch"].as_str().unwrap();
        let mut offer = json!({"t":"file.offer","drop":"send","batch":batch,"index":0,"count":1,
            "name":"IMG.HEIC","rel":"IMG.HEIC","id":"42","bytes":3,"size":3});
        assert!(!b.file(&mut offer, &tx));
        assert_eq!(rx.try_recv().unwrap()["t"], "file.refuse");
        let target = root.join("IMG 2.HEIC");
        std::fs::write(&target, b"abc").unwrap();
        assert!(!b.done(batch, &target, &root, &tx));
        offer["drop"] = json!("backup");
        assert!(b.file(&mut offer, &tx));
        assert_eq!(offer["drop"], "send");
        assert!(!b.done("unrelated", &target, &root, &tx));
        assert!(b.done(batch, &target, &root, &tx));
        assert_eq!(b.view.imported, 1);
        let mut again = choose(&root, &tx, &rx);
        assert!(again.wire(&index("i9"), &tx));
        assert_eq!(again.view.skipped, 1);
        assert!(rx.is_empty());
        std::fs::remove_file(target).unwrap();
        let mut restored = choose(&root, &tx, &rx);
        assert!(restored.wire(&index("i15"), &tx));
        assert_eq!(rx.try_recv().unwrap()["id"], "i15");
        forget(&root).unwrap();
        assert!(!root.join("photo-import-v1.json").exists());
    }

    #[test]
    fn failures_and_stop_do_not_mark_complete() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (tx, rx) = flume::bounded(8);
        let (work, _commands) = flume::bounded(1);
        let mut b = choose(root, &tx, &rx);
        b.wire(&index("i2"), &tx);
        let batch = rx.try_recv().unwrap()["batch"].take();
        assert!(b.wire(&json!({"t":"media.backup","batch":batch,"ok":false}), &tx));
        assert_eq!(b.view.failed, 1);
        assert_eq!(b.view.imported, 0);
        b.act(b.view.revision, Start(0), &tx, root, root, [1; 32]);
        assert_eq!(rx.try_recv().unwrap()["t"], "media.index");
        b.wire(&index("i2"), &tx);
        let retry = rx.try_recv().unwrap();
        assert_ne!(retry["batch"], batch);
        b.stop(&tx, &work).unwrap();
        assert!(!b.file(
            &mut json!({"t":"file.offer","drop":"backup","id":"late","batch":retry["batch"]}),
            &tx
        ));
        assert_eq!(rx.try_recv().unwrap()["t"], "file.refuse");
        assert!(std::fs::read_dir(root).unwrap().next().is_none());
    }
    #[test]
    fn a_failed_album_pass_stops_at_the_request_limit() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = flume::bounded(2);
        let mut b = choose(dir.path(), &tx, &rx);
        let items: Vec<_> = (1..=INDEX)
            .map(|n| {
                json!({"key":format!("i{n}"),"id":format!("i{n}"),
            "name":"same.jpg","video":false,"at":123,"size":3})
            })
            .collect();
        assert!(b.wire(
            &json!({"t":"media.index","album":"-123","before":"","items":items,"more":false}),
            &tx
        ));
        for _ in 0..MAX_FILES {
            let request = rx.try_recv().unwrap();
            assert_eq!(request["t"], "media.backup");
            assert!(b.wire(
                &json!({"t":"media.backup","batch":request["batch"],"ok":false}),
                &tx
            ));
        }
        assert_eq!(b.view.failed, MAX_FILES);
        assert!(!b.view.active && rx.is_empty());
        assert!(b.view.more);
        b.act(
            b.view.revision,
            Continue,
            &tx,
            dir.path(),
            dir.path(),
            [1; 32],
        );
        assert_eq!(rx.try_recv().unwrap()["id"], "i33");
        assert!(!b.view.more && b.view.active);
    }

    #[test]
    fn old_photos_resume_at_cursor_and_cannot_cycle() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = flume::bounded(2);
        let mut b = choose(dir.path(), &tx, &rx);
        let mut page = index("i1");
        page["more"] = json!(true);
        for n in 1..=MAX_PAGES {
            let before = if n == 1 {
                String::new()
            } else {
                (n - 1).to_string()
            };
            page["before"] = json!(before);
            page["next"] = json!(n.to_string());
            assert!(b.wire(&page, &tx));
            if n == 1 {
                let req = rx.try_recv().unwrap();
                assert!(b.wire(
                    &json!({"t":"media.backup","batch":req["batch"],"ok":false}),
                    &tx
                ));
            }
            if n < MAX_PAGES {
                assert_eq!(rx.try_recv().unwrap()["before"], n.to_string());
            }
        }
        assert!(b.view.more && !b.view.active && rx.is_empty());
        b.act(
            b.view.revision,
            Continue,
            &tx,
            dir.path(),
            dir.path(),
            [1; 32],
        );
        assert_eq!(rx.try_recv().unwrap()["before"], MAX_PAGES.to_string());
        page["before"] = json!(MAX_PAGES.to_string());
        page["next"] = json!("2");
        assert!(b.wire(&page, &tx));
        assert!(!b.view.more && !b.view.active && rx.is_empty());
    }

    #[test]
    fn watch_requires_a_baseline_and_stops_after_twelve_checks() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = flume::bounded(2);
        let (work, _commands) = flume::bounded(2);
        let mut b = choose(dir.path(), &tx, &rx);
        let mut page = index("i1");
        page["items"] = json!([]);
        assert!(b.wire(&page, &tx));
        b.act(
            b.view.revision,
            Watch(0),
            &tx,
            dir.path(),
            dir.path(),
            [1; 32],
        );
        assert_eq!(rx.try_recv().unwrap()["t"], "media.index");
        let mut page = index("i1");
        assert!(b.wire(&page, &tx));
        let mut next = page["items"][0].clone();
        next["id"] = json!("i2");
        next["key"] = json!("new");
        page["items"].as_array_mut().unwrap().insert(0, next);
        assert!(!b.wire(&page, &tx));
        for n in 0..POLLS {
            assert!(b.view.active && b.view.watching && b.waiting && rx.is_empty());
            b.on_deadline(&tx, &work, true).unwrap();
            assert_eq!(rx.try_recv().unwrap()["t"], "media.index");
            assert!(b.wire(&page, &tx));
            if n == 0 {
                let req = rx.try_recv().unwrap();
                assert_eq!(req["id"], "i2");
                assert!(b.wire(
                    &json!({"t":"media.backup","batch":req["batch"],"ok":false}),
                    &tx
                ));
            }
        }
        assert!(!b.view.watching && !b.view.active && rx.is_empty() && b.deadline.is_none());
    }
}
