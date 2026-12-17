//! File clipboard: publish metadata for an explicit local copy, then transfer
//! the enumerated files only when the peer consumes this one-shot offer.
use crate::{Event, IDLE, MAX_FILES, MAX_SIZE, Output, Settings, identifier, paths, send};
use flume::{Receiver, RecvError};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub type Prepared = Result<send::Plan, &'static str>;
const LIFETIME: Duration = Duration::from_secs(30 * 60);
const MAX_GRANTS: usize = 8;

pub(super) struct Manifest {
    id: String,
    token: String,
    pub directory: Option<PathBuf>,
    receipt: Option<flume::Sender<Vec<PathBuf>>>,
    saved: Vec<PathBuf>,
    entries: Vec<(String, u64)>,
    touched: Instant,
}

impl Manifest {
    fn parse(m: &Value) -> Option<Self> {
        let id = identifier(&m["id"])?;
        let list = m["list"].as_array()?;
        if !(1..=MAX_FILES).contains(&list.len()) || m["files"].as_u64() != Some(list.len() as u64)
        {
            return None;
        }
        let mut entries = Vec::with_capacity(list.len());
        let mut total = 0u64;
        for entry in list {
            let rel = entry["rel"].as_str()?;
            paths::relative(rel)?;
            let size = entry["size"].as_u64().filter(|n| *n <= MAX_SIZE)?;
            total = total.checked_add(size)?;
            entries.push((rel.to_owned(), size));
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
            entries,
            touched: Instant::now(),
        })
    }

    // A cancelled, failed or expired batch drops the sender without a receipt.
    pub fn committed(&mut self, path: &std::path::Path) {
        if self.receipt.is_some() {
            self.saved.push(path.to_owned());
        }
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

#[derive(Default)]
pub struct Clipboard {
    pub preparing: Option<Receiver<Prepared>>,
    local: Option<(String, send::Plan, Instant)>,
    remote: Option<Manifest>,
    grants: Vec<Manifest>,
}

impl Clipboard {
    fn clear_local(&mut self, output: &mut Output) {
        self.preparing = None;
        if let Some((id, _, _)) = self.local.take() {
            output
                .wire
                .retain(|m| m["t"] != "fclip.offer" || m["id"] != id);
            output.push(json!({"t":"fclip.gone","id":id}));
        }
    }

    fn clear_remote(&mut self, output: &mut Output) {
        if self.remote.take().is_some() {
            output.paste = Some(Event::Paste(None));
        }
    }

    fn revoke(&mut self, expired_only: bool, output: &mut Output) {
        self.grants.retain(|m| {
            if expired_only && m.touched.elapsed() < IDLE {
                return true;
            }
            let before = output.wire.len();
            output
                .wire
                .retain(|v| v["t"] != "fclip.paste" || v["id"] != m.id);
            if before == output.wire.len() {
                output.push(json!({"t":"files.done","batch":m.id,"ok":false,"files":0}));
            }
            if expired_only {
                output.status("等待剪贴板文件超时");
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
            .is_some_and(|(_, _, at)| at.elapsed() > LIFETIME)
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

    pub fn copy(&mut self, paths: Vec<PathBuf>, output: &mut Output) {
        self.clear_local(output);
        let (tx, rx) = flume::bounded(1);
        if thread::Builder::new()
            .name("file-clipboard".into())
            .spawn(move || {
                let _ = tx.send(send::Plan::build(paths, &tx));
            })
            .is_ok()
        {
            self.preparing = Some(rx);
            output.status("正在整理剪贴板文件…");
        } else {
            output.status("无法准备剪贴板文件");
        }
    }

    pub fn prepared(&mut self, result: Result<Prepared, RecvError>, output: &mut Output) {
        self.preparing = None;
        let plan = match result.unwrap_or(Err("复制已中断")) {
            Ok(p) => p,
            Err(e) => return output.status(e),
        };
        let id = Uuid::new_v4().to_string();
        let offer = plan.manifest(&id);
        if serde_json::to_vec(&offer).map_or(true, |data| data.len() > 2_000_000) {
            return output.status("文件清单过大，请分批复制");
        }
        output.push(offer);
        self.local = Some((id, plan, Instant::now()));
        output.status("已复制，等待对方粘贴");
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
                    output.status("对方的剪贴板文件已不可用");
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
                        .is_some_and(|(key, _, at)| key == id && at.elapsed() < LIFETIME)
                    && let Some((id, plan, _)) = self.local.take()
                {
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
            return output.status("对方的文件清单已更换，请重新粘贴");
        };
        if self.grants.len() >= MAX_GRANTS || self.grants.iter().any(|g| g.id == m.id) {
            return output.status("正在等待前面的剪贴板文件");
        }
        if let Some(directory) = directory {
            let Ok(root) = paths::paste_root(&directory) else {
                return output.status("粘贴目录不可用，请重新选择");
            };
            m.directory = Some(root);
        }
        m.receipt = receipt;
        m.touched = Instant::now();
        output.push(json!({"t":"fclip.paste","id":m.id}));
        self.grants.push(self.remote.take().unwrap());
        output.paste = Some(Event::Paste(None));
        output.status("等待对方发送剪贴板文件");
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
