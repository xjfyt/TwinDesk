//! An external drop belongs to the visible row. Do not let a reconnect or a
//! collapsing row redirect a file to a different recipient under the pointer.
use super::*;

type Roster = [Option<Recipient>; 4];

const CHANGED: &str = "连接已改变，请核对接收设备后再发送";
const UNAVAILABLE: &str = "暂时无法发送，请检查输入归属与传输状态";

fn same_rows(left: &Roster, right: &Roster) -> bool {
    left.iter().zip(right).all(|(a, b)| match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.matches(b),
        _ => false,
    })
}

pub(super) struct Zone {
    index: usize,
    pub(super) file_only_pc: bool,
    // A live device can be inspected even when sending files is disabled.
    pub(super) recipient: Recipient,
    target: Result<(), &'static str>,
}

pub(super) fn zones<'a>(
    app: &Desktop,
    extra: Option<&'a View>,
    secondary: Option<&'a View>,
    window: &mut Window,
    cx: &mut Context<Desktop>,
) -> [Option<(Role<'a>, Zone)>; 4] {
    let main = &app.state;
    let slot = extra.zip(app.file_peer.as_ref().map(|r| &r.updates));
    let rows = [
        main.peer
            .as_ref()
            .map(|_| (Role::Primary, Recipient::Primary(main.session))),
        slot.filter(|(p, _)| p.peer.is_some()).map(|(p, channel)| {
            (
                Role::Extra(p),
                Recipient::Extra(p.session, channel.clone(), app.pc_revision),
            )
        }),
        secondary
            .zip(app.secondary_pc.as_ref())
            .filter(|(p, _)| p.peer.is_some() && !p.tablet)
            .map(|(p, r)| {
                (
                    Role::Extra(p),
                    Recipient::SecondaryPc(p.session, r.updates.clone(), app.pc_revision),
                )
            }),
        main.phone
            .peer
            .as_ref()
            .map(|_| (Role::Phone, Recipient::Phone(main.phone.session))),
    ];
    let current = rows
        .each_ref()
        .map(|row| row.as_ref().map(|(_, to)| to.clone()));
    let roster = window.use_keyed_state("device-file-rows", cx, |_, _| current.clone());
    let changed = !same_rows(roster.read(cx), &current);
    let stale = changed && cx.has_active_drag();
    if changed && !stale {
        roster.update(cx, |previous, _| *previous = current.clone());
    }
    let mut rows = rows.into_iter();
    std::array::from_fn(|index| {
        let (role, to) = rows.next().flatten()?;
        let file_only_pc = matches!(to, Recipient::SecondaryPc(..));
        let target = if stale {
            Err(CHANGED)
        } else if app.saving {
            Err(UNAVAILABLE)
        } else {
            to.validate_row(main, to.file_slot(app, extra, secondary))
        };
        Some((
            role,
            Zone {
                index,
                recipient: to,
                target,
                file_only_pc,
            },
        ))
    })
}

impl Zone {
    pub(super) fn badge(&self, dark: bool, status: Access) -> Div {
        let (label, color) = match (&self.target, status) {
            (Ok(()), _) if matches!(self.recipient, Recipient::Phone(_)) => {
                ("拖入文件 · 最多 64 项", rgb(ACCENT))
            }
            (Ok(_), _) => ("拖入文件", rgb(ACCENT)),
            (_, Active) => ("正在发送", good(dark)),
            (_, Paused) => ("发送已暂停", muted(dark)),
            _ => ("暂不可发", muted(dark)),
        };
        div()
            .flex_none()
            .rounded(px(5.))
            .px(px(6.))
            .bg(color.alpha(0.10))
            .text_color(color)
            .child(tr(label))
    }

    pub(super) fn wrap(self, row: Div, cx: &Context<Desktop>) -> Div {
        let ready = self.target.is_ok();
        let zone = row
            .id(("device-file-row", self.index))
            .rounded(px(8.))
            .drag_over::<ExternalPaths>(move |s, _, _, _| {
                s.bg(rgba(if ready { 0x0a84ff28 } else { 0xff950020 }))
            })
            .on_drop(cx.listener(move |app, paths: &ExternalPaths, _, cx| {
                let result = match &self.target {
                    Ok(()) if app.page == Page::Devices => {
                        app.send_row(&self.recipient, paths.paths())
                    }
                    Err(reason) => Err((*reason).into()),
                    _ => Err(CHANGED.into()),
                };
                app.message = result.err().unwrap_or_default();
                cx.notify();
            }));
        div().child(zone)
    }
}

#[cfg(test)]
mod tests {
    use super::{Recipient, same_rows};
    #[test]
    fn reconnect_or_reordered_rows_never_follow_the_pointer() {
        let (_, old) = flume::bounded(1);
        let (_, replacement) = flume::bounded(1);
        let before = [
            Some(Recipient::Primary(8)),
            Some(Recipient::Extra(9, old, 2)),
            Some(Recipient::SecondaryPc(9, flume::bounded(1).1, 2)),
            Some(Recipient::Phone(4)),
        ];
        let mut current = before.clone();
        assert!(same_rows(&before, &current));
        current[1] = Some(Recipient::Extra(9, replacement, 2));
        assert!(!same_rows(&before, &current));
        current[1] = None;
        assert!(!same_rows(&before, &current));
        current = before.clone();
        current[2] = None;
        assert!(!same_rows(&before, &current));
        current = before.clone();
        current[3] = Some(Recipient::Phone(5));
        assert!(!same_rows(&before, &current));
    }
}
