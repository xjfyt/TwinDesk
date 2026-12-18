//! TD-065. Manual web links only. Original ReZume peers do not grant
//! desktop permissions and Rust peers keep their existing device protocol.
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LINKS: usize = 8;
const TTL: Duration = Duration::from_secs(600);

pub enum Handoff {
    Send(String),
    Dismiss(u64),
    ClearThrough(u64),
}

#[derive(Clone, PartialEq, Eq)]
pub struct Link {
    // Never use a peer-selected ID to target a UI click.
    pub id: u64,
    pub url: String,
    remote_id: Option<String>,
    expires: Instant,
}

impl Link {
    pub fn current(&self) -> bool {
        Instant::now() < self.expires
    }
}

pub fn web_link(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let (scheme, rest) = raw.split_once("://")?;
    if raw.len() > 2048
        || raw.contains(|c: char| c == '\\' || c.is_control() || c.is_whitespace())
        || !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        || rest.is_empty()
        || rest.starts_with(['/', '?', '#'])
    {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    (url.has_host()
        && url.password().is_none()
        && url.username().is_empty()
        && url.as_str().len() <= 2048)
        .then(|| url.to_string())
}

fn offer_id(m: &Value) -> Option<&str> {
    m["id"].as_str().filter(|id| {
        (1..=64).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    })
}

impl Session {
    pub(super) fn rezume_policy(&self, receive: bool) -> Result<()> {
        self.send(json!({
            "t":"rz.policy", "on":receive, "web":receive, "docs":false,
            "apps":false, "windows":false, "live":false, "push":false
        }))
    }

    pub(super) fn rezume(&mut self, m: &Value) -> Result<()> {
        match m["t"].as_str() {
            Some("rz.policy") if m["on"].is_boolean() => {
                let first = !self.view.rezume;
                self.view.rezume = true;
                self.view.peer_links = m["on"] == true && m["web"] == true;
                if first {
                    self.rezume_policy(self.settings.receive_links)?;
                }
            }
            Some("rz.offer") if self.view.rezume && m["kind"] == "web" => {
                if let Some(id) = offer_id(m) {
                    self.receive_link(m, Some(id));
                }
            }
            Some("rz.clear") if self.view.rezume => {
                if let Some(id) = offer_id(m) {
                    self.view
                        .links
                        .retain(|link| link.remote_id.as_deref() != Some(id));
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn receive_link(&mut self, m: &Value, remote_id: Option<&str>) {
        if !self.settings.receive_links {
            return;
        }
        let Some(url) = m["url"].as_str().and_then(web_link) else {
            return;
        };
        if remote_id.is_some()
            && self
                .view
                .links
                .iter()
                .any(|link| link.remote_id.as_deref() == remote_id)
        {
            return;
        }
        self.view.links.retain(|link| link.url != url);
        self.link_sequence += 1;
        self.view.links.insert(
            0,
            Arc::new(Link {
                id: self.link_sequence,
                url,
                remote_id: remote_id.map(str::to_owned),
                expires: Instant::now() + TTL,
            }),
        );
        self.view.links.truncate(MAX_LINKS);
    }

    pub(super) fn handoff(&mut self, action: Handoff) -> Result<()> {
        match action {
            Handoff::Dismiss(id) => self.view.links.retain(|link| link.id != id),
            Handoff::ClearThrough(id) => self.view.links.retain(|link| link.id > id),
            Handoff::Send(raw) if self.view.peer_links => {
                let Some(url) = web_link(&raw) else {
                    return Ok(());
                };
                if self.view.ready {
                    self.send(json!({"t":"device.handoff","url":url}))?;
                } else if self.view.rezume {
                    // 'push' would ask some clients to auto-open. Only offer it.
                    let id = uuid::Uuid::new_v4().simple().to_string();
                    let at = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64;
                    let host = url.split('/').nth(2).unwrap_or_default();
                    self.send(json!({
                        "t":"rz.offer", "id":&id[..16], "kind":"web", "title":host,
                        "url":url, "at":at, "app":"", "appName":"", "icon":""
                    }))?;
                } else {
                    return Ok(());
                }
                self.view.link_sent_at = Some(Instant::now());
            }
            Handoff::Send(_) => {}
        }
        Ok(())
    }
}
