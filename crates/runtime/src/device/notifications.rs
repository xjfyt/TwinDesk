//! TD-073. The original client has only a connection-wide acceptance bit.
//! Do not treat it as per-app consent to send notifications.
use super::*;
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Clone, PartialEq, Eq)]
pub struct Notice {
    pub app: String,
    pub body: String,
    // Time of local acceptance. Never order the timeline by a peer's clock.
    received_ms: u64,
    original: Option<(u64, u64)>,
}

impl View {
    /// Settings and device snapshots arrive independently. Apply revocations
    /// even before the notification worker publishes its redacted snapshot.
    pub fn visible_notices<'a>(
        &'a self,
        p: &'a Settings,
    ) -> impl Iterator<Item = (&'a str, &'a str, u64)> {
        self.recent.iter().filter_map(move |n| {
            if !self.can_receive_notifications()
                || self.original_notifications != n.original.is_some()
            {
                return None;
            }
            let (allowed, preview) = if self.original_notifications {
                (
                    p.receive_original_notifications
                        && p.original_apps.contains(&n.app)
                        && (!p.priority_only || p.priority_apps.contains(&n.app)),
                    p.receive_original_preview,
                )
            } else {
                (p.allows(&n.app), p.receive_preview)
            };
            if !allowed {
                return None;
            }
            Some((
                n.app.as_str(),
                if preview { n.body.as_str() } else { "" },
                n.received_ms,
            ))
        })
    }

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
                received_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_notices_recheck_policy_while_worker_snapshot_is_stale() {
        let mut p = Settings {
            receive_notifications: true,
            receive_preview: true,
            ..Default::default()
        };
        p.receive_apps.insert("app".into());
        let mut v = View {
            ready: true,
            recent: vec![Notice {
                app: "app".into(),
                body: "preview".into(),
                received_ms: 33,
                original: None,
            }],
            ..Default::default()
        };
        assert_eq!(v.visible_notices(&p).next(), Some(("app", "preview", 33)));
        p.receive_preview = false;
        assert_eq!(v.visible_notices(&p).next(), Some(("app", "", 33)));
        p.priority_only = true;
        assert!(v.visible_notices(&p).next().is_none());
        p.priority_apps.insert("app".into());
        p.receive_notifications = false;
        assert!(v.visible_notices(&p).next().is_none());
        v.original_notifications = true;
        p.receive_original_notifications = true;
        p.original_apps.insert("app".into());
        assert!(v.visible_notices(&p).next().is_none());
        v.recent[0].original = Some((1, u64::MAX));
        assert_eq!(v.visible_notices(&p).next(), Some(("app", "", 33)));
        p.receive_original_preview = true;
        assert_eq!(v.visible_notices(&p).next(), Some(("app", "preview", 33)));
        p.original_apps.clear();
        assert!(v.visible_notices(&p).next().is_none());
    }
}
