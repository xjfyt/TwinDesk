//! TD-073. The original client has only a connection-wide acceptance bit.
//! Do not treat it as per-app consent to send notifications.
use super::*;
use std::hash::{DefaultHasher, Hash, Hasher};

/// TD-160. Local wall-clock minutes. Only affects notification banners,
/// never the offer, authorized app list, previews, or notification history.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct QuietHours {
    pub enabled: bool,
    pub start_minutes: u16,
    pub end_minutes: u16,
}

impl Default for QuietHours {
    fn default() -> Self {
        Self {
            enabled: false,
            start_minutes: 22 * 60,
            end_minutes: 7 * 60,
        }
    }
}

impl QuietHours {
    // Evaluate each eligible banner at delivery, including after sleep,
    // timezone changes and skipped or repeated daylight-saving hours.
    pub fn active(self) -> Option<bool> {
        self.active_at(|| {
            let tz = jiff::tz::TimeZone::try_system().ok()?;
            let now = jiff::Timestamp::try_from(std::time::SystemTime::now())
                .ok()?
                .to_zoned_datetime(tz);
            Some(now.hour() as u16 * 60 + now.minute() as u16)
        })
    }

    fn active_at(self, now: impl FnOnce() -> Option<u16>) -> Option<bool> {
        let (start, end) = (self.start_minutes, self.end_minutes);
        if !self.enabled || start == end {
            return Some(false);
        }
        if start >= 1440 || end >= 1440 {
            return None;
        }
        let minute = now()?;
        Some(if start < end {
            (start..end).contains(&minute)
        } else {
            minute >= start || minute < end
        })
    }
}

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
            && !self.settings.quiet_apps.contains(app)
            && self
                .popup_at
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(3))
            // If the local timezone is unavailable, keep the notice in
            // the window without risking a late-night pop-up.
            && self.settings.quiet_hours.active() == Some(false)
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
    fn quiet_hours_cover_local_midnight_and_exclude_end() {
        let mut q = QuietHours::default();
        assert_eq!(
            q.active_at(|| panic!("disabled schedule must skip the clock")),
            Some(false)
        );
        q.enabled = true;
        for (minute, active) in [
            (1319, false),
            (1320, true),
            (1439, true),
            (0, true),
            (419, true),
            (420, false),
        ] {
            assert_eq!(q.active_at(|| Some(minute)), Some(active));
        }
        q.start_minutes = 374;
        for (minute, active) in [(373, false), (374, true), (419, true), (420, false)] {
            assert_eq!(q.active_at(|| Some(minute)), Some(active));
        }
        assert_eq!(q.active_at(|| None), None);
        q.end_minutes = 374;
        assert_eq!(q.active_at(|| Some(374)), Some(false));
        q.end_minutes = 1440;
        assert_eq!(q.active_at(|| Some(374)), None);
    }

    #[test]
    fn banner_controls_are_local_and_do_not_grant_receive_or_preview() {
        let p: Settings =
            serde_json::from_value(json!({"receiveNotifications":true,"receiveApps":["chat"]}))
                .unwrap();
        assert_eq!(p.quiet_hours, QuietHours::default());
        assert!(p.quiet_apps.is_empty());
        let (tx, rx) = flume::bounded(8);
        let mut session = Session::new(p.clone(), tx);
        session.view.ready = true;
        session.view.offered = ["chat".to_string(), "other".to_string()].into();
        let mut p = p;
        p.quiet_hours.enabled = true;
        p.quiet_apps = session.view.offered.clone();
        assert_eq!(
            serde_json::from_value::<Settings>(serde_json::to_value(&p).unwrap()).unwrap(),
            p
        );
        session.configure(p).unwrap();
        assert!(rx.is_empty());
        assert!(!session.settings.quiet_apps.contains("other"));
        for (app, seq) in [("other", 1), ("chat", 2)] {
            session
                .wire(json!({"t":"notify.item","seq":seq,"app":app,"preview":"hidden"}))
                .unwrap();
        }
        assert_eq!(session.view.received, 1);
        assert_eq!(session.view.recent[0].app, "chat");
        assert!(session.view.recent[0].body.is_empty() && session.popup_at.is_none());
        let mut revoked = session.settings.clone();
        revoked.receive_apps.clear();
        session.configure(revoked).unwrap();
        assert!(session.settings.quiet_apps.is_empty() && session.view.recent.is_empty());
    }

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
