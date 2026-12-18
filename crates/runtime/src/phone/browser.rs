//! TD-071. Read-only subset of Android FsBrowse.kt and iOS Hub.swift.
//! There is deliberately no command accepting a path from the desktop.
use super::*;
use std::{collections::HashSet, sync::Arc};

const MAX_ROWS: usize = 5000;

#[derive(Clone, Copy)]
pub enum BrowseAction {
    Open,
    Close,
    Ask,
    Refresh,
    Enter(usize),
    Up,
    Previous,
    Next,
    Import(Selection),
}

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub folder: bool,
    pub size: u64,
}

#[derive(Clone, Default)]
pub struct BrowserView {
    pub open: bool,
    pub revision: u64,
    pub permission: Permission,
    pub loading: bool,
    pub path: String,
    pub notice: Option<&'static str>,
    pub incomplete: bool,
    pub page: usize,
    entries: Arc<[Entry]>,
}

impl BrowserView {
    pub fn items(&self) -> &[Entry] {
        self.entries.chunks(PAGE).nth(self.page).unwrap_or_default()
    }

    pub fn pages(&self) -> usize {
        self.entries.len().div_ceil(PAGE)
    }
}

#[derive(Default)]
pub(super) struct Browser {
    pub(super) view: BrowserView,
    pub(super) deadline: Option<Instant>,
}

fn child(parent: &str, name: &str) -> Option<String> {
    if name.trim() != name
        || name.starts_with('.')
        || name.ends_with('.')
        || name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || name
            .chars()
            .any(|c| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
    {
        return None;
    }
    let path = if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    };
    if path.encode_utf16().count() > 1000 || twindesk_core::transfer::drag_path(&path).is_err() {
        return None;
    }
    Some(path)
}

fn parse(path: &str, m: &Value) -> Option<(Arc<[Entry]>, bool)> {
    let rows = m["items"]
        .as_array()
        .filter(|rows| rows.len() <= MAX_ROWS)?;
    let mut names = HashSet::with_capacity(rows.len());
    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        let name = row["name"].as_str()?;
        let folder = row["dir"].as_bool()?;
        if child(path, name).is_none() {
            continue;
        }
        if !names.insert(name) {
            return None;
        }
        entries.push(Entry {
            name: name.to_owned(),
            folder,
            size: if folder { 0 } else { row["size"].as_u64()? },
        });
    }
    let incomplete = rows.len() == MAX_ROWS || rows.len() != entries.len();
    entries.sort_unstable_by(|a, b| b.folder.cmp(&a.folder).then_with(|| a.name.cmp(&b.name)));
    Some((entries.into(), incomplete))
}

impl Browser {
    pub(super) fn publish(&self, state: &State) {
        state.edit(|v| v.phone.browser = self.view.clone());
    }

    fn reset(&mut self, open: bool) {
        self.deadline = None;
        self.view = BrowserView {
            open,
            revision: self.view.revision.wrapping_add(1),
            ..Default::default()
        };
    }

    fn wait(&mut self) {
        self.deadline = Some(Instant::now() + TIMEOUT);
        self.view.loading = true;
    }

    pub(super) fn timeout(&mut self) {
        self.deadline = None;
        self.view.loading = false;
        self.view.notice = Some("手机未响应或目录过大，请刷新或在手机上发送文件。");
    }

    fn list(&mut self, path: String, tx: &Sender<Value>) {
        self.reset(true);
        self.view.path = path;
        self.view.permission = Permission::Granted;
        if tx
            .try_send(json!({"t":"fs.list","path":self.view.path,"hidden":false}))
            .is_ok()
        {
            self.wait();
        } else {
            self.view.notice = Some("手机连接繁忙，请重试。");
        }
    }

    pub(super) fn act(
        &mut self,
        revision: u64,
        action: BrowseAction,
        tx: &Sender<Value>,
    ) -> Result<()> {
        use BrowseAction::*;
        if revision != self.view.revision && !matches!(action, Close) {
            return Ok(());
        }
        match action {
            Close if self.view.open => {
                self.reset(false);
                tx.send_timeout(policy(Scope::Disabled), Duration::from_millis(350))
                    .map_err(|_| anyhow::anyhow!("手机连接繁忙"))?;
            }
            _ if self.view.loading => {}
            Open | Refresh if self.view.open == matches!(action, Refresh) => {
                if tx.try_send(policy(Scope::Files)).is_ok() {
                    let path = std::mem::take(&mut self.view.path);
                    self.reset(true);
                    self.view.path = path;
                    self.wait();
                } else {
                    self.view.notice = Some("手机连接繁忙，请重试。");
                }
            }
            _ if !self.view.open => {}
            Ask if self.view.permission == Permission::Ask => {
                self.view.notice = Some(
                    if tx.try_send(json!({"t":"hub.ask","what":"files"})).is_ok() {
                        "请在手机上确认权限，返回 TwinDesk 后刷新。"
                    } else {
                        "手机连接繁忙，请重试。"
                    },
                );
            }
            _ if self.view.permission != Permission::Granted => {}
            Up if !self.view.path.is_empty() => {
                let parent = self.view.path.rsplit_once('/').map_or("", |(p, _)| p);
                self.list(parent.to_owned(), tx);
            }
            Enter(index) => {
                if let Some(entry) = self.view.items().get(index)
                    && entry.folder
                    && let Some(path) = child(&self.view.path, &entry.name)
                {
                    self.list(path, tx);
                }
            }
            Previous | Next => {
                let page = if matches!(action, Previous) {
                    self.view.page.saturating_sub(1)
                } else {
                    self.view.page + 1
                };
                if page < self.view.pages() && self.view.page != page {
                    self.view.page = page;
                    self.view.revision = self.view.revision.wrapping_add(1);
                    self.view.notice = None;
                }
            }
            Import(selection) => {
                let Some(entries) = selected(self.view.items(), selection) else {
                    return Ok(());
                };
                // fs.save also accepts recursive directory downloads. Never
                // request one, even if the UI accidentally selects a folder.
                if entries.iter().any(|e| e.folder) {
                    return Ok(());
                }
                let Some(paths) = entries
                    .iter()
                    .map(|e| child(&self.view.path, &e.name))
                    .collect::<Option<Vec<_>>>()
                else {
                    return Ok(());
                };
                self.view.notice = Some(
                    if tx.try_send(json!({"t":"fs.save","paths":paths})).is_ok() {
                        "已请求所选文件，请在手机文件传输中查看接收结果。"
                    } else {
                        "手机连接繁忙，请重试。"
                    },
                );
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn wire(&mut self, m: &Value, tx: &Sender<Value>) -> bool {
        if !self.view.open {
            return false;
        }
        match m["t"].as_str() {
            Some("hub.set") if m["what"] == "files" && m["on"] == false => {
                self.reset(false);
                self.view.notice = Some("手机已关闭文件浏览。");
            }
            Some("hub.state") => {
                let permission = match m["files"]["perm"].as_str() {
                    Some("ok") => Permission::Granted,
                    Some("ask") => Permission::Ask,
                    _ => Permission::Denied,
                };
                if permission == self.view.permission
                    || (self.view.permission == Permission::Unknown && !self.view.loading)
                {
                    return false;
                }
                if self.view.permission == Permission::Granted {
                    self.reset(true);
                    self.view.notice = Some("手机文件权限已变更，请刷新。");
                } else if permission == Permission::Granted {
                    let path = std::mem::take(&mut self.view.path);
                    self.list(path, tx);
                } else {
                    self.reset(true);
                    self.view.permission = permission;
                }
            }
            Some("fs.list")
                if self.view.loading
                    && self.view.permission == Permission::Granted
                    && m["path"] == self.view.path =>
            {
                self.deadline = None;
                self.view.loading = false;
                if !m["error"].is_null() {
                    self.view.notice = Some("无法打开手机目录，请返回上一级或刷新。");
                } else if let Some((entries, incomplete)) = parse(&self.view.path, m) {
                    if entries.is_empty() {
                        self.view.notice = Some("没有可显示的文件。");
                    }
                    self.view.entries = entries;
                    self.view.incomplete = incomplete;
                } else {
                    self.view.notice = Some("手机目录列表无效，请刷新。");
                }
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{BrowseAction::*, *};

    #[test]
    fn permission_then_current_folder_files_only() {
        let (tx, rx) = flume::bounded(8);
        let mut browser = Browser::default();
        let state = json!({"t":"hub.state","files":{"perm":"ok"}});
        assert!(!browser.wire(&state, &tx));
        browser.act(0, Open, &tx).unwrap();
        let enabled = rx.try_recv().unwrap();
        assert_eq!(enabled["files"], true);
        for key in ["media", "contacts", "messages", "calls", "bt", "backup"] {
            assert_ne!(enabled[key], true);
        }
        assert!(browser.wire(&json!({"t":"hub.state","files":{"perm":"ask"}}), &tx));
        assert!(rx.is_empty());
        browser.act(browser.view.revision, Ask, &tx).unwrap();
        assert_eq!(
            rx.try_recv().unwrap(),
            json!({"t":"hub.ask","what":"files"})
        );
        assert!(browser.wire(&state, &tx));
        assert_eq!(
            rx.try_recv().unwrap(),
            json!({"t":"fs.list","hidden":false,"path":""})
        );
        assert!(!browser.wire(&json!({"t":"fs.list","path":"wrong","items":[]}), &tx));
        let root = json!({"t":"fs.list","path":"","free":100,"total":200,"items":[
            {"dir":true,"name":"Downloads","at":123,"n":2},
            {"dir":false,"name":"../bad","size":1}]});
        assert!(browser.wire(&root, &tx));
        assert!(browser.view.incomplete);
        let old = browser.view.revision;
        let mut selection = [false; PAGE];
        selection[0] = true;
        browser.act(old, Import(selection), &tx).unwrap();
        assert!(rx.is_empty());
        browser.act(old, Enter(0), &tx).unwrap();
        assert_eq!(rx.try_recv().unwrap()["path"], "Downloads");
        assert!(!browser.wire(&root, &tx));
        assert!(browser.wire(
            &json!({"t":"fs.list","path":"Downloads","items":[
            {"dir":false,"name":"2.txt","size":2},{"dir":false,"name":"1.txt","size":1}]}),
            &tx
        ));
        browser.act(old, Import(selection), &tx).unwrap();
        assert!(rx.is_empty());
        selection[1] = true;
        browser
            .act(browser.view.revision, Import(selection), &tx)
            .unwrap();
        assert_eq!(
            rx.try_recv().unwrap(),
            json!({"t":"fs.save","paths":["Downloads/1.txt","Downloads/2.txt"]})
        );
        browser.act(browser.view.revision, Up, &tx).unwrap();
        assert_eq!(rx.try_recv().unwrap()["path"], "");
        assert!(browser.wire(&json!({"t":"hub.set","what":"files","on":false}), &tx));
        assert!(!browser.wire(&root, &tx));
        assert!(!browser.view.open && browser.view.items().is_empty());
    }

    #[test]
    fn unsupported_or_revoked_access_cannot_request_files() {
        let (tx, rx) = flume::bounded(4);
        let mut browser = Browser::default();
        let state = json!({"t":"hub.state","files":{"perm":"ok"}});
        let denied = json!({"t":"hub.state","files":{"perm":"none"}});
        browser.act(0, Open, &tx).unwrap();
        assert!(browser.wire(&denied, &tx));
        browser.act(browser.view.revision, Ask, &tx).unwrap();
        assert_eq!(rx.try_recv().unwrap(), policy(Scope::Files));
        assert!(rx.is_empty());
        browser.act(browser.view.revision, Refresh, &tx).unwrap();
        assert!(browser.wire(&state, &tx));
        assert!(browser.wire(&denied, &tx));
        assert!(!browser.wire(&state, &tx));
        browser.act(browser.view.revision, Close, &tx).unwrap();
        assert_eq!(rx.try_iter().last().unwrap(), policy(Scope::Disabled));
    }

    #[test]
    fn paging_is_local_and_invalidates_the_previous_selection() {
        let (tx, rx) = flume::bounded(2);
        let mut browser = Browser::default();
        browser.list(String::new(), &tx);
        assert_eq!(rx.try_recv().unwrap()["t"], "fs.list");
        let items: Vec<_> = (0..=PAGE)
            .map(|n| json!({"name":format!("{n}.txt"),"dir":false,"size":n}))
            .collect();
        assert!(browser.wire(&json!({"t":"fs.list","path":"","items":items}), &tx));
        let old = browser.view.revision;
        browser.act(old, Next, &tx).unwrap();
        assert_eq!(browser.view.items().len(), 1);
        let mut selection = [false; PAGE];
        selection[0] = true;
        browser.act(old, Import(selection), &tx).unwrap();
        browser
            .act(browser.view.revision, Import([true; PAGE]), &tx)
            .unwrap();
        assert!(rx.is_empty());
        browser
            .act(browser.view.revision, Import(selection), &tx)
            .unwrap();
        assert_eq!(rx.try_recv().unwrap()["paths"], json!(["8.txt"]));
    }

    #[test]
    fn validate_ordinary_path_components_and_limits() {
        for value in [
            "",
            ".",
            "..",
            ".hidden",
            "../x",
            "C:",
            "a:b",
            "a/b",
            "a\\b",
            "a\n",
            "a\u{202e}b",
            "a.",
        ] {
            assert!(child("photos", value).is_none());
        }
        assert!(child("", &"x".repeat(256)).is_none());
        assert!(child(&"x/".repeat(32), "b").is_none());
        assert_eq!(child("照片", "春天.jpg").as_deref(), Some("照片/春天.jpg"));
        let duplicate = json!({"name":"x","dir":true});
        assert!(parse("", &json!({"items":[duplicate,duplicate]})).is_none());
        assert!(parse("", &json!({"items":vec![Value::Null;MAX_ROWS+1]})).is_none());
    }
}
