//! Freeze the destination when rendering a drop area or opening a picker.
//! The extra runtime may be stopped and recreated with the same session number.
use super::*;
use std::borrow::Cow;
use twindesk_core::Mode;
use twindesk_runtime::phone;

#[derive(Clone)]
pub(super) enum Recipient {
    Primary(u64),
    // The same worker may be demoted to a file-only slot and restored.
    // Pin both its role and the revision at which the user selected it.
    Extra(u64, flume::Receiver<()>, u64),
    SecondaryPc(u64, flume::Receiver<()>, u64),
    Phone(u64),
    Group(Vec<Self>),
}

pub(super) type PeerSlot<'a> = (&'a View, &'a flume::Receiver<()>, u64);

enum Dispatch<'a> {
    Normal,
    Batch(&'a mut Vec<String>),
    DeviceRow,
    Forward(twindesk_runtime::SavedFile),
}

const CHANGED: &str = "连接已改变，请核对接收设备后再发送";

fn local(v: &View) -> bool {
    v.port != 0
        && v.mode == Mode::Home
        && !v.alternate_input
        && !v.professional.busy
        && v.code.is_none()
}

impl Recipient {
    pub(super) fn role(&self) -> &'static str {
        match self {
            Self::Primary(_) => "主设备",
            Self::Extra(..) => "额外设备",
            Self::Phone(_) => "手机文件",
            Self::SecondaryPc(..) => "额外电脑",
            Self::Group(_) => "多设备发送",
        }
    }

    pub(super) fn matches(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Primary(a), Self::Primary(b)) | (Self::Phone(a), Self::Phone(b)) => a == b,
            (Self::Extra(a, channel, revision), Self::Extra(..))
            | (Self::SecondaryPc(a, channel, revision), Self::SecondaryPc(..)) => {
                other.file_session(channel, *revision) == Some(*a)
            }
            _ => false,
        }
    }

    pub(super) fn toggle(&self, selected: &mut Vec<Self>) {
        let checked = selected.iter().any(|r| self.matches(r));
        selected.retain(|r| std::mem::discriminant(r) != std::mem::discriminant(self));
        if !checked {
            selected.push(self.clone());
        }
    }

    pub(super) fn file_session(&self, current: &flume::Receiver<()>, revision: u64) -> Option<u64> {
        match self {
            Self::Extra(epoch, original, saved) | Self::SecondaryPc(epoch, original, saved)
                if *saved == revision && original.same_channel(current) =>
            {
                Some(*epoch)
            }
            _ => None,
        }
    }

    pub(super) fn worker<'a>(&self, app: &'a Desktop) -> Option<&'a Runtime> {
        match self {
            Self::Extra(..) => app.file_peer.as_ref(),
            Self::SecondaryPc(..) => app.secondary_pc.as_ref(),
            _ => None,
        }
    }

    pub(super) fn file_slot<'a>(
        &self,
        app: &'a Desktop,
        extra: Option<&'a View>,
        secondary: Option<&'a View>,
    ) -> Option<PeerSlot<'a>> {
        let view = if matches!(self, Self::SecondaryPc(..)) {
            secondary?
        } else {
            extra?
        };
        Some((view, &self.worker(app)?.updates, app.pc_revision))
    }

    fn validate(&self, state: &View, extra: Option<PeerSlot<'_>>) -> Result<(), &'static str> {
        if !local(state) {
            return Err("请先返回本机并完成连接操作");
        }
        if !state.settings.send_files {
            return Err("请先开启发送文件");
        }
        match self {
            Self::Primary(epoch) if *epoch == state.session && state.peer.is_some() => Ok(()),
            Self::Phone(epoch) if *epoch == state.phone.session && state.phone.peer.is_some() => {
                if state.phone.paused || state.phone.sending {
                    Err("手机正在发送或已暂停，请稍后再试")
                } else {
                    Ok(())
                }
            }
            Self::Extra(..) | Self::SecondaryPc(..) => {
                let (v, current, revision) = extra.ok_or(CHANGED)?;
                if self.file_session(current, revision) != Some(v.session)
                    || v.peer.is_none()
                    || !local(v)
                    || !state.settings.multi_device
                    || (matches!(self, Self::SecondaryPc(..)) && v.tablet)
                {
                    return Err(CHANGED);
                }
                if !v.settings.send_files {
                    return Err("请先开启发送文件");
                }
                if v.tablet {
                    if !state.tablet_active
                        || state.peer.is_none()
                        || state.via_service
                        || state.presentation_until.is_some()
                    {
                        return Err(CHANGED);
                    }
                    // The tablet worker can still hold an older settings snapshot.
                    if !state.settings.tablet_sharing.send_files {
                        return Err("文件发送已关闭");
                    }
                }
                Ok(())
            }
            _ => Err(CHANGED),
        }
    }

    // The devices matrix is a one-shot drop, never an addition to a queue.
    pub(super) fn validate_row(
        &self,
        state: &View,
        extra: Option<PeerSlot<'_>>,
    ) -> Result<(), &'static str> {
        self.validate(state, extra)?;
        let peer = match self {
            Self::Primary(_) => state,
            Self::Extra(..) | Self::SecondaryPc(..) => extra.ok_or(CHANGED)?.0,
            Self::Phone(_) if state.phone.active && state.phone.code.is_none() => return Ok(()),
            _ => return Err(CHANGED),
        };
        if peer.sending || peer.paused {
            return Err("暂时无法发送，请检查输入归属与传输状态");
        }
        Ok(())
    }

    pub(super) fn limit(&self) -> usize {
        if matches!(self, Self::Phone(_)) {
            64
        } else {
            10_000
        }
    }

    pub(super) fn disabled(
        &self,
        app: &Desktop,
        extra: Option<&View>,
        secondary: Option<&View>,
    ) -> bool {
        app.saving
            || self
                .validate(&app.state, self.file_slot(app, extra, secondary))
                .is_err()
    }
}

impl Desktop {
    pub(super) fn send(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.send_to(&Recipient::Primary(self.state.session), paths, cx);
    }

    pub(super) fn send_to(&mut self, to: &Recipient, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let result = match to {
            Recipient::Group(targets) => self.distribute(targets, paths),
            _ => self.dispatch_files(to, paths.into(), Dispatch::Normal),
        };
        self.message = result.err().unwrap_or_default();
        cx.notify();
    }

    pub(super) fn send_row(&self, to: &Recipient, paths: &[PathBuf]) -> Result<(), String> {
        self.dispatch_files(to, paths.into(), Dispatch::DeviceRow)
    }

    pub(super) fn forward_receipt(
        &self,
        to: &Recipient,
        receipt: twindesk_runtime::SavedFile,
    ) -> Result<(), String> {
        let paths = vec![receipt.path().to_path_buf()];
        self.dispatch_files(to, paths.into(), Dispatch::Forward(receipt))
    }

    fn distribute(&self, targets: &[Recipient], paths: Vec<PathBuf>) -> Result<(), String> {
        if !(2..=4).contains(&targets.len())
            || targets.iter().any(|r| matches!(r, Recipient::Group(_)))
        {
            return Err(CHANGED.into());
        }
        // No automatic retry. A partially queued batch must never enqueue
        // the same device again, even if paired under two different roles.
        let mut seen = Vec::with_capacity(targets.len());
        let mut report = Vec::new();
        let mut failed = false;
        let mut original = paths;
        for (index, to) in targets.iter().enumerate() {
            let batch = if index + 1 == targets.len() {
                std::mem::take(&mut original)
            } else {
                original.clone()
            };
            let outcome = match self.dispatch_files(to, batch.into(), Dispatch::Batch(&mut seen)) {
                Ok(()) => i18n::tr("已提交").to_owned(),
                Err(e) => {
                    failed = true;
                    i18n::status(&e)
                }
            };
            report.push(format!("{} · {outcome}", i18n::tr(to.role())));
        }
        if failed {
            Err(report.join(" / "))
        } else {
            Ok(())
        }
    }

    fn dispatch_files(
        &self,
        to: &Recipient,
        paths: Cow<'_, [PathBuf]>,
        mut source: Dispatch<'_>,
    ) -> Result<(), String> {
        if self.saving {
            return Err(CHANGED.into());
        }
        if paths.len() > to.limit() {
            return Err(if matches!(to, Recipient::Phone(_)) {
                "一次最多向手机发送 64 项"
            } else {
                "一次最多选择 10000 项，请分批发送"
            }
            .into());
        }
        if paths.is_empty() || paths.iter().any(|path| !path.is_absolute()) {
            return Err("请选择本机文件或文件夹".into());
        }
        let current = self.runtime.snapshot();
        let extra = to.worker(self);
        let extra_view = extra.map(Runtime::snapshot);
        let slot = extra
            .zip(extra_view.as_ref())
            .map(|(r, v)| (v, &r.updates, self.pc_revision));
        for state in [&self.state, &current] {
            if matches!(source, Dispatch::DeviceRow | Dispatch::Forward(_)) {
                to.validate_row(state, slot)?;
            } else {
                to.validate(state, slot)?;
            }
        }
        if let Dispatch::Batch(ref mut seen) = source {
            let peer = match to {
                Recipient::Primary(_) => current.paired.as_ref(),
                Recipient::Phone(_) => current.phone.paired.as_ref(),
                Recipient::Extra(..) | Recipient::SecondaryPc(..) => {
                    extra_view.as_ref().and_then(|v| v.paired.as_ref())
                }
                Recipient::Group(_) => None,
            }
            .ok_or(CHANGED)?;
            claim_device(seen, &peer.id)?;
        }
        if let Recipient::Phone(epoch) = to {
            let operation = match source {
                Dispatch::Forward(file) => phone::Action::Forward(file),
                _ => phone::Action::Send(paths.into_owned()),
            };
            return self
                .runtime
                .submit(Command::Phone(*epoch, operation))
                .map_err(|e| e.to_string());
        }
        let (runtime, epoch) = match to {
            Recipient::Primary(epoch) => (&self.runtime, *epoch),
            Recipient::Extra(epoch, ..) | Recipient::SecondaryPc(epoch, ..) => {
                (extra.ok_or(CHANGED)?, *epoch)
            }
            _ => return Err(CHANGED.into()),
        };
        let action = match source {
            Dispatch::Forward(file) => Action::Forward(file),
            _ => Action::Send(paths.into_owned()),
        };
        runtime
            .submit(Command::Act(epoch, action))
            .map_err(|e| e.to_string())
    }
}

fn claim_device(seen: &mut Vec<String>, id: &str) -> Result<(), &'static str> {
    if id.is_empty() {
        return Err(CHANGED);
    }
    if seen.iter().any(|known| known == id) {
        return Err("设备重复，已跳过");
    }
    seen.push(id.to_owned());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Recipient, View};

    fn online() -> View {
        View {
            port: 1234,
            peer: Some("Desktop".into()),
            session: 7,
            ..View::default()
        }
    }

    #[test]
    fn selection_never_follows_replacement_connections() {
        let (_, old) = flume::bounded(1);
        let (_, new) = flume::bounded(1);
        let mut selected = Vec::new();
        Recipient::Primary(7).toggle(&mut selected);
        Recipient::Extra(7, old, 0).toggle(&mut selected);
        Recipient::Phone(1).toggle(&mut selected);
        assert!(
            !selected
                .iter()
                .any(|r| Recipient::Extra(7, new.clone(), 0).matches(r))
        );
        assert!(!selected.iter().any(|r| Recipient::Primary(8).matches(r)));
        Recipient::Extra(7, new, 0).toggle(&mut selected);
        assert_eq!(selected.len(), 3);
        Recipient::Phone(1).toggle(&mut selected);
        assert_eq!(selected.len(), 2);
        assert!(!selected.iter().any(|r| Recipient::Phone(1).matches(r)));
    }

    #[test]
    fn independent_pc_cannot_inherit_input_or_follow_a_round_trip() {
        let v = online();
        let (_, channel) = flume::bounded(1);
        let to = Recipient::SecondaryPc(7, channel.clone(), 5);
        let restored = Recipient::Extra(7, channel.clone(), 5);
        assert!(!to.matches(&restored));
        assert_eq!(to.file_session(&channel, 5), Some(7));
        assert!(to.validate_row(&v, Some((&v, &channel, 5))).is_ok());
        assert!(to.validate_row(&v, Some((&v, &channel, 7))).is_err());
        assert!(
            to.validate_row(&v, Some((&v, &flume::bounded(1).1, 5)))
                .is_err()
        );
        let mut tablet = online();
        tablet.tablet = true;
        assert!(to.validate_row(&v, Some((&tablet, &channel, 5))).is_err());
        let mut selection = vec![Recipient::Primary(1), Recipient::Phone(1)];
        to.toggle(&mut selection);
        restored.toggle(&mut selection);
        assert_eq!(selection.len(), 4);
    }

    #[test]
    fn duplicate_identity_is_not_a_second_recipient() {
        let mut seen = Vec::new();
        assert!(super::claim_device(&mut seen, "computer").is_ok());
        assert!(super::claim_device(&mut seen, "computer").is_err());
        assert!(super::claim_device(&mut seen, "").is_err());
        assert!(super::claim_device(&mut seen, "phone").is_ok());
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn stale_picker_does_not_follow_a_replacement_companion() {
        let v = online();
        let (_, initial) = flume::bounded(1);
        let (_, replacement) = flume::bounded(1);
        let to = Recipient::Extra(7, initial.clone(), 0);
        assert_eq!(to.file_session(&initial, 0), Some(7));
        assert_eq!(to.file_session(&replacement, 0), None);
        assert!(to.validate(&v, Some((&v, &initial, 0))).is_ok());
        assert!(to.validate(&v, Some((&v, &replacement, 0))).is_err());
        assert!(to.validate(&v, None).is_err());
    }

    #[test]
    fn file_drop_busy_state_is_per_recipient() {
        let mut v = online();
        let mut extra = online();
        let (_, worker) = flume::bounded(1);
        let desktop = Recipient::Primary(7);
        let companion = Recipient::Extra(7, worker.clone(), 0);
        let phone = Recipient::Phone(3);
        v.phone.active = true;
        v.phone.session = 3;
        v.phone.peer = Some("Phone".into());
        v.sending = true;
        assert!(desktop.validate_row(&v, None).is_err());
        assert!(desktop.validate(&v, None).is_ok());
        assert!(
            companion
                .validate_row(&v, Some((&extra, &worker, 0)))
                .is_ok()
        );
        assert!(phone.validate_row(&v, None).is_ok());
        extra.paused = true;
        v.phone.sending = true;
        assert!(
            companion
                .validate_row(&v, Some((&extra, &worker, 0)))
                .is_err()
        );
        assert!(phone.validate_row(&v, None).is_err());
        v.sending = false;
        assert!(desktop.validate_row(&v, None).is_ok());
        v.alternate_input = true;
        assert!(desktop.validate_row(&v, None).is_err());
    }

    #[test]
    fn file_drop_rechecks_tablet_limits_before_worker_refresh() {
        use std::sync::Arc;
        let mut v = online();
        let mut tablet = online();
        tablet.tablet = true;
        v.tablet_active = true;
        let (_, worker) = flume::bounded(1);
        let to = Recipient::Extra(7, worker.clone(), 0);
        let allowed = |v: &View, peer: &View| to.validate_row(v, Some((peer, &worker, 0))).is_ok();
        assert!(allowed(&v, &tablet));
        Arc::make_mut(&mut v.settings).tablet_sharing.send_files = false;
        assert!(!allowed(&v, &tablet));
        assert!(Recipient::Primary(7).validate_row(&v, None).is_ok());
        Arc::make_mut(&mut v.settings).tablet_sharing.send_files = true;
        Arc::make_mut(&mut tablet.settings).send_files = false;
        assert!(!allowed(&v, &tablet));
        Arc::make_mut(&mut tablet.settings).send_files = true;
        v.tablet_active = false;
        assert!(!allowed(&v, &tablet));
    }

    #[test]
    fn independent_epochs_and_local_control_are_rechecked() {
        let mut v = online();
        v.phone.peer = Some("Phone".into());
        v.phone.session = 3;
        let phone = Recipient::Phone(3);
        v.session += 1;
        assert!(Recipient::Primary(7).validate(&v, None).is_err());
        assert!(phone.validate(&v, None).is_ok());
        v.alternate_input = true;
        assert!(phone.validate(&v, None).is_err());
        v.alternate_input = false;
        v.phone.session += 1;
        assert!(phone.validate(&v, None).is_err());
    }
}
