//! TD-073. The original client has only a connection-wide acceptance bit.
//! Do not treat it as per-app consent to send notifications.
use super::*;
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Clone, PartialEq, Eq)]
pub struct Notice {
    pub app: String,
    pub body: String,
    original: Option<(u64, u64)>,
}

impl View {
    pub fn notification_ready(&self) -> bool {
        self.ready || self.notification_only || self.original_notifications
    }

    pub fn can_send_notifications(&self) -> bool {
        self.ready || (SUPPORTED && self.notification_only)
    }

    pub fn can_receive_notifications(&self) -> bool {
        self.ready || (!SUPPORTED && self.notification_only) || self.original_notifications
    }
}

fn original_id(m: &Value) -> Option<u64> {
    // Android keys may embed conversation identifiers. Only retain a local
    // lookup value for updating/removing an entry, never the original key.
    let id = m["id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 800 && !s.contains(char::is_control))?;
    let mut hash = DefaultHasher::new();
    id.hash(&mut hash);
    Some(hash.finish())
}

fn original_preview(m: &Value) -> String {
    // Never concatenate unbounded wire values before applying the local cap.
    let parts = ["title", "subtitle", "body"]
        .into_iter()
        .filter_map(|key| m[key].as_str())
        .map(preview)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    preview(&parts.join(" · "))
}

impl Session {
    pub(super) fn original_policy(&self) -> Result<()> {
        self.send(json!({"t":"notif.policy","accept":self.settings.receive_original_notifications,"rich":false}))
    }

    pub(super) fn original_notification(&mut self, m: &Value) {
        let p = &self.settings;
        if !p.receive_original_notifications {
            return;
        }
        let Some(id) = original_id(m) else {
            return;
        };
        let key = |n: &Notice| n.original.is_some_and(|(key, _)| key == id);
        if m["t"] == "notif.gone" {
            self.view.recent.retain(|n| !key(n));
            return;
        }
        let Some(app) = m["app"].as_str().filter(|s| app_id(s)) else {
            return;
        };
        if self.view.offered.len() < MAX_APPS {
            self.view.offered.insert(app.to_owned());
        }
        if !p.original_apps.contains(app) || (p.priority_only && !p.priority_apps.contains(app)) {
            return;
        }
        let at = m["at"].as_u64().unwrap_or_default();
        if let Some(previous) = self.view.recent.iter().find(|n| key(n)) {
            if previous.app != app || previous.original.is_some_and(|(_, old)| at <= old) {
                return;
            }
            self.view.recent.retain(|n| !key(n));
        }
        let body = if p.receive_original_preview {
            original_preview(m)
        } else {
            String::new()
        };
        self.record_notice(app, body, Some((id, at)));
    }

    pub(super) fn record_notice(&mut self, app: &str, body: String, original: Option<(u64, u64)>) {
        self.view.received = self.view.received.saturating_add(1);
        self.view.recent.insert(
            0,
            Notice {
                app: app.to_owned(),
                body,
                original,
            },
        );
        self.view.recent.truncate(8);
        // Only full Rust desktop sessions have system notification access.
        if self.view.ready
            && !self.settings.quiet
            && self
                .popup_at
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(3))
        {
            self.popup_at = Some(Instant::now());
            self.view.notice = if native::popup(self.helper.as_ref()) {
                ""
            } else {
                "无法请求系统横幅，可在下方查看新通知。"
            };
        }
    }

    // Windows/macOS -> Linux. Only start the watcher when the sender has
    // opted in. No device-state polling, desktop controls or system popups.
    pub(super) fn tick_notifications(&mut self) -> Result<()> {
        if self
            .helper
            .as_ref()
            .is_some_and(|h| h.events.is_disconnected())
        {
            self.reset_helper()?;
        }
        if self.settings.send_notifications
            && self.helper.is_none()
            && Instant::now() >= self.next_poll
        {
            self.next_poll = Instant::now() + Duration::from_secs(15);
            self.helper = native::Helper::open(true, self.settings.send_preview).ok();
        }
        Ok(())
    }
}
