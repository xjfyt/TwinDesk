//! TD-094. A temporary restriction on one main session, never a replacement
//! set of preferences. Always derive the worker settings from the latest save.
use super::{Preferences, Router, State, clip, device, files, media};
use anyhow::Result;
use std::time::{Duration, Instant};

const MINUTE: Duration = Duration::from_secs(60);

pub(super) struct Pause {
    until: Instant,
    refresh: Instant,
}

impl Pause {
    fn new(minutes: u16, now: Instant) -> Option<Self> {
        matches!(minutes, 15 | 30 | 60).then(|| Self {
            until: now + MINUTE * u32::from(minutes),
            refresh: now + MINUTE,
        })
    }
}

fn device_settings(prefs: &Preferences, paused: bool) -> device::Settings {
    let mut settings = prefs.device.clone();
    if paused {
        settings.send_notifications = false;
        settings.quiet = true;
    }
    settings
}

fn file_settings(prefs: &Preferences, paused: bool) -> files::Settings {
    let mut settings = prefs.files();
    // Withdraw pending automatic file clipboard offers only. Keep manual
    // file copies, incoming pastes, ordinary transfers and sync untouched.
    settings.auto_copy &= !paused && settings.copy;
    settings
}

impl Router {
    pub(super) fn update_sharing(&self, next: &Preferences, paused: bool) -> Result<()> {
        let previous = self.presentation.is_some();
        if previous != paused || self.settings.device != next.device {
            let device = device_settings(next, paused);
            if device_settings(&self.settings, previous) != device {
                self.device.push(device::Command::Settings(device))?;
            }
        }
        let files = file_settings(next, paused);
        if file_settings(&self.settings, previous) != files {
            self.files.push(files::Command::Settings(files))?;
        }
        Ok(())
    }

    pub(super) fn presentation(&mut self, minutes: u16, now: Instant, state: &State) -> Result<()> {
        let next = Pause::new(minutes, now);
        // Reject unsupported values and duplicate queued clicks. A stale
        // start must not extend the deadline or terminate the current pause.
        if (minutes != 0 && next.is_none()) || self.presentation.is_some() == next.is_some() {
            return Ok(());
        }
        let paused = next.is_some();
        self.clip.push(clip::Command::Presentation(paused))?;
        self.media.push(media::Command::Presentation(paused))?;
        self.update_sharing(&self.settings, paused)?;
        self.presentation = next;
        state.edit(|v| v.presentation_until = self.presentation.as_ref().map(|p| p.until));
        Ok(())
    }

    // Return the next wake-up for the existing selector. No timer thread or
    // periodic wakeup in normal use. Check expiry even under sustained load.
    pub(super) fn presentation_tick(
        &mut self,
        now: Instant,
        state: &State,
    ) -> Result<Option<Instant>> {
        let Some(pause) = self.presentation.as_mut() else {
            return Ok(None);
        };
        if now >= pause.until {
            self.presentation(0, now, state)?;
            return Ok(None);
        }
        if now >= pause.refresh {
            // Skip missed minute boundaries after a sleep or stall.
            let elapsed = now.duration_since(pause.refresh).as_secs() / 60;
            pause.refresh += MINUTE * (elapsed as u32 + 1);
            let _ = state.changed.try_send(());
        }
        Ok(Some(pause.refresh.min(pause.until)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::active::Port;
    use twindesk_core::Mode;

    fn port<C, E>() -> (Port<C, E>, flume::Receiver<C>) {
        let (cmd, rx) = flume::bounded(8);
        (
            Port {
                cmd,
                events: flume::bounded(1).1,
            },
            rx,
        )
    }

    #[test]
    fn timed_pause_preserves_receiving_and_follows_the_latest_grants() {
        let (clip, clipboard) = port();
        let (files, transfers) = port();
        let (device, notifications) = port();
        let (media, streams) = port();
        let state = State {
            view: Default::default(),
            changed: flume::bounded(1).0,
            history_dirty: flume::bounded(1).0,
        };
        let mut router = Router {
            #[cfg(any(target_os = "macos", windows))]
            unlock: None,
            clip,
            files,
            device,
            media,
            input: port().0,
            folders: port().0,
            drag: port().0,
            drag_ids: Default::default(),
            mode: Mode::Home,
            presentation: None,
            settings: Preferences {
                clipboard: true,
                send_clip: true,
                receive_clip: true,
                file_clipboard: true,
                send_files: true,
                receive_files: true,
                device: device::Settings {
                    send_notifications: true,
                    receive_notifications: true,
                    ..Default::default()
                },
                ..Default::default()
            },
        };
        let start = Instant::now();
        let until = || state.view.lock().unwrap().presentation_until;
        router.presentation(15, start, &state).unwrap();
        assert_eq!(until(), Some(start + MINUTE * 15));
        assert!(matches!(
            clipboard.try_recv(),
            Ok(clip::Command::Presentation(true))
        ));
        assert!(matches!(
            streams.try_recv(),
            Ok(media::Command::Presentation(true))
        ));
        assert!(
            matches!(transfers.try_recv(),Ok(files::Command::Settings(s)) if !s.auto_copy && s.copy && s.auto_paste && s.send && s.receive)
        );
        assert!(
            matches!(notifications.try_recv(),Ok(device::Command::Settings(s)) if !s.send_notifications && s.receive_notifications && s.quiet)
        );
        assert!(router.settings.send_clip && router.settings.device.send_notifications);
        router.presentation(60, start + MINUTE, &state).unwrap();
        router.presentation(1, start + MINUTE, &state).unwrap();
        assert_eq!(until(), Some(start + MINUTE * 15));
        assert_eq!(
            router
                .presentation_tick(start + MINUTE * 10, &state)
                .unwrap(),
            Some(start + MINUTE * 11)
        );

        let mut next = router.settings.clone();
        next.device.send_notifications = false;
        next.send_clip = false;
        router.update(next).unwrap();
        assert!(
            matches!(clipboard.try_recv(),Ok(clip::Command::Settings(s)) if !s.send && s.receive)
        );
        assert!(
            matches!(transfers.try_recv(),Ok(files::Command::Settings(s)) if !s.auto_copy && !s.copy && s.auto_paste)
        );
        assert!(notifications.is_empty());

        assert!(
            router
                .presentation_tick(start + MINUTE * 15, &state)
                .unwrap()
                .is_none()
        );
        assert!(until().is_none() && transfers.is_empty());
        assert!(
            matches!(notifications.try_recv(),Ok(device::Command::Settings(s)) if !s.send_notifications && !s.quiet && s.receive_notifications)
        );
        assert!(matches!(
            clipboard.try_recv(),
            Ok(clip::Command::Presentation(false))
        ));
        assert!(matches!(
            streams.try_recv(),
            Ok(media::Command::Presentation(false))
        ));
        router.presentation(30, start, &state).unwrap();
        router.presentation(0, start, &state).unwrap();
        assert!(until().is_none());
        router.presentation(60, start, &state).unwrap();
        state.view.lock().unwrap().reset_session();
        assert!(until().is_none());
    }
}
