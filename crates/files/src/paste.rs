//! File clipboard: publish metadata for an explicit local copy, then transfer
//! the enumerated files only when the peer consumes this one-shot offer.
use crate::{Event, MAX_FILES, MAX_SIZE, Output, Settings, identifier, paths, send};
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

struct Manifest {
    id: String,
    token: String,
    entries: Vec<Option<(String, u64)>>,
    remaining: usize,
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
            entries.push(Some((rel.to_owned(), size)));
        }
        if m["bytes"].as_u64() != Some(total) {
            return None;
        }
        Some(Self {
            id: id.into(),
            token: Uuid::new_v4().to_string(),
            entries,
            remaining: list.len(),
            touched: Instant::now(),
        })
    }
}

#[derive(Default)]
pub struct Clipboard {
    pub preparing: Option<Receiver<Prepared>>,
    local: Option<(String, send::Plan, Instant)>,
    remote: Option<Manifest>,
    grant: Option<Manifest>,
}

impl Clipboard {
    fn clear_local(&mut self, output: &mut Output) {
        self.preparing = None;
        if let Some((id, _, _)) = self.local.take() {
            output.push(json!({"t":"fclip.gone","id":id}));
        }
    }

    fn clear_remote(&mut self, output: &Output) {
        self.remote = None;
        let _ = output.events.try_send(Event::Paste(None));
    }

    pub fn restrict(&mut self, settings: &Settings, output: &mut Output) {
        if !settings.copy {
            self.clear_local(output);
        }
        if !settings.paste {
            self.clear_remote(output);
            self.grant = None;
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
        if self
            .grant
            .as_ref()
            .is_some_and(|m| m.touched.elapsed() > LIFETIME)
        {
            self.grant = None;
        }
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
                    let _ = output.events.try_send(Event::Paste(Some((
                        manifest.token.clone(),
                        manifest.remaining,
                    ))));
                    self.remote = Some(manifest);
                }
            }
            Some("fclip.gone") => {
                if self.remote.as_ref().is_some_and(|m| m.id == id) {
                    self.clear_remote(output);
                }
                if self.grant.as_ref().is_some_and(|m| m.id == id) {
                    self.grant = None;
                }
            }
            Some("fclip.paste") => {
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

    pub fn paste(&mut self, token: String, output: &mut Output) {
        if self
            .remote
            .as_ref()
            .is_some_and(|m| m.token == token && m.touched.elapsed() < LIFETIME)
            && let Some(mut m) = self.remote.take()
        {
            m.touched = Instant::now();
            output.push(json!({"t":"fclip.paste","id":m.id}));
            self.grant = Some(m);
            self.clear_remote(output);
            output.status("等待对方发送剪贴板文件");
        } else {
            output.status("对方的文件清单已更换，请重新粘贴");
        }
    }

    pub fn consume(&mut self, m: &Value) -> bool {
        let Some(manifest) = self.grant.as_mut() else {
            return false;
        };
        if m["batch"] != manifest.id || m["count"].as_u64() != Some(manifest.entries.len() as u64) {
            return false;
        }
        let Some(index) = m["index"].as_u64().and_then(|n| usize::try_from(n).ok()) else {
            return false;
        };
        let Some(slot) = manifest.entries.get_mut(index) else {
            return false;
        };
        if !slot
            .as_ref()
            .is_some_and(|(rel, size)| m["rel"] == *rel && m["size"] == *size)
        {
            return false;
        }
        *slot = None;
        manifest.remaining -= 1;
        manifest.touched = Instant::now();
        if manifest.remaining == 0 {
            self.grant = None;
        }
        true
    }

    pub fn cancel(&mut self, output: &mut Output) {
        self.clear_local(output);
        self.clear_remote(output);
        self.grant = None;
    }
}
