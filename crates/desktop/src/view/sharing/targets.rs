//! One snapshot for the file picker, drop zones and shelf. A changed selection
//! must never turn a group delivery into a send to the remaining computer.
use super::*;
use std::path::PathBuf;

pub(super) struct Target {
    pub role: &'static str,
    pub name: String,
    pub to: Recipient,
    pub disabled: bool,
    sending: bool,
}

impl Target {
    // Keep a disappearing row from passing its button identity to the next
    // device. Live command authorization still uses the full Recipient.
    pub(super) fn key(&self) -> u64 {
        match self.to {
            Recipient::Primary(session) => session << 2,
            Recipient::Extra(session, ..) => (session << 2) | 1,
            Recipient::Phone(session) => (session << 2) | 2,
            Recipient::SecondaryPc(session, ..) => (session << 2) | 3,
            Recipient::Group(_) => unreachable!("only individual destinations have rows"),
        }
    }

    fn selected(&self, selection: &[Recipient]) -> bool {
        selection.iter().any(|r| self.to.matches(r))
    }
}

pub(super) fn same_order(current: &[Target], saved: &[Recipient]) -> bool {
    current.len() == saved.len()
        && current
            .iter()
            .zip(saved)
            .all(|(target, to)| target.to.matches(to))
}

pub(super) fn same_selection(left: &[Recipient], right: &[Recipient]) -> bool {
    left.len() == right.len() && left.iter().all(|r| right.iter().any(|s| r.matches(s)))
}

pub(super) fn selected(targets: &[Target], selection: &[Recipient]) -> Option<Vec<Recipient>> {
    let recipients = targets
        .iter()
        .filter(|t| t.selected(selection))
        .map(|t| t.to.clone())
        .collect::<Vec<_>>();
    (recipients.len() == selection.len()).then_some(recipients)
}

impl Desktop {
    pub(super) fn transfer_targets(
        &self,
        extra: Option<&twindesk_runtime::View>,
        secondary: Option<&twindesk_runtime::View>,
    ) -> Vec<Target> {
        let state = &self.state;
        let mut targets = Vec::with_capacity(4);
        let mut add = |name: &str, to: Recipient, sending: bool| {
            targets.push(Target {
                role: if matches!(to, Recipient::Extra(..)) && extra.is_some_and(|v| v.tablet) {
                    "平板"
                } else {
                    to.role()
                },
                name: name.to_owned(),
                disabled: to.disabled(self, extra, secondary),
                sending,
                to,
            });
        };
        if let Some(name) = &state.peer {
            add(name, Recipient::Primary(state.session), state.sending);
        }
        if let (Some(runtime), Some(v)) = (&self.file_peer, extra)
            && let Some(name) = &v.peer
        {
            add(
                name,
                Recipient::Extra(v.session, runtime.updates.clone(), self.pc_revision),
                v.sending,
            );
        }
        if let (Some(runtime), Some(v)) = (&self.secondary_pc, secondary)
            && let Some(name) = &v.peer
        {
            add(
                name,
                Recipient::SecondaryPc(v.session, runtime.updates.clone(), self.pc_revision),
                v.sending,
            );
        }
        if let Some(name) = &state.phone.peer {
            add(
                name,
                Recipient::Phone(state.phone.session),
                state.phone.sending,
            );
        }
        targets
    }

    pub(super) fn recipient_buttons(
        &self,
        targets: &[Target],
        shelf: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = if shelf {
            "shelf-recipient"
        } else {
            "multi-recipient"
        };
        let mut choices = row(if shelf {
            "暂存架发给"
        } else {
            "多设备发送"
        })
        .gap(px(6.))
        .flex_wrap();
        for target in targets {
            let checked = target.selected(&self.delivery_selection);
            let to = target.to.clone();
            choices = choices.child(
                button((id, target.key()), target.role)
                    .aria_selected(checked)
                    .when(checked, |b| b.primary())
                    .disabled(target.disabled && !checked)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        to.toggle(&mut app.delivery_selection);
                        cx.notify();
                    })),
            );
        }
        choices.when(!self.delivery_selection.is_empty(), |el| {
            el.child(
                button(("clear-recipients", usize::from(shelf)), "清除选择")
                    .ghost()
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.delivery_selection.clear();
                        cx.notify();
                    })),
            )
        })
    }
}

// The only implicit destination is a sole primary peer, as before. A phone or
// companion always requires a positive selection even if it is the last peer.
pub(super) struct ShelfPlan {
    expected: Vec<Recipient>,
    to: Option<Recipient>,
    pub hint: String,
    pub picker: bool,
}

impl ShelfPlan {
    pub fn new(targets: &[Target], selection: &[Recipient]) -> Self {
        let single_main = matches!(
            targets,
            [Target {
                to: Recipient::Primary(_),
                ..
            }]
        ) && selection.is_empty();
        let picker = !single_main && (!targets.is_empty() || !selection.is_empty());
        let mut plan = Self {
            expected: selection.to_vec(),
            to: None,
            hint: String::new(),
            picker,
        };
        let Some(mut recipients) = selected(targets, selection) else {
            plan.hint = tr("连接已改变，请核对接收设备后再发送").into();
            return plan;
        };
        if single_main {
            recipients.push(targets[0].to.clone());
        }
        if recipients.is_empty() {
            if !targets.is_empty() {
                plan.hint = tr("请选择接收设备，可多选。单项发送和全部发送使用相同的选择。").into();
            }
            return plan;
        }
        let chosen = targets.iter().filter(|t| t.selected(&recipients));
        let names = chosen
            .clone()
            .map(|t| format!("{} · {}", tr(t.role), t.name))
            .collect::<Vec<_>>()
            .join("  /  ");
        if chosen.clone().any(|t| t.sending) {
            plan.hint = format!(
                "{names}  ·  {}",
                tr("目标设备正在接收本机文件，请等当前发送结束。")
            );
        } else if chosen.clone().any(|t| t.disabled) {
            plan.hint = format!(
                "{names}  ·  {}",
                tr("暂时无法发送，请检查输入归属与传输状态")
            );
        } else {
            plan.hint = format!("{}  {names}", tr("接收设备"));
            plan.to = match recipients.len() {
                1 => recipients.pop(),
                _ => Some(Recipient::Group(recipients)),
            };
        }
        plan
    }

    pub fn ready(&self) -> bool {
        self.to.is_some()
    }

    pub fn submit(
        &self,
        app: &mut Desktop,
        paths: &[PathBuf],
        all: bool,
        cx: &mut Context<Desktop>,
    ) {
        let Some(to) = &self.to else { return };
        if !same_selection(&self.expected, &app.delivery_selection) {
            app.message = "接收设备选择已改变，请核对后再发送".into();
        } else if !shelf_matches(paths, &app.shelf, all) {
            app.message = "暂存架内容已改变，请核对后再发送".into();
        } else {
            // send_to checks the live recipient session again, including the
            // companion runtime channel, before submitting each target.
            return app.send_to(to, paths.to_vec(), cx);
        }
        cx.notify();
    }
}

fn shelf_matches(paths: &[PathBuf], current: &[PathBuf], all: bool) -> bool {
    if all {
        !paths.is_empty() && paths == current
    } else {
        matches!(paths, [item] if current.contains(item))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PathBuf, Recipient, ShelfPlan, Target, same_order, same_selection, selected, shelf_matches,
    };

    fn target(to: Recipient) -> Target {
        Target {
            role: to.role(),
            name: "peer".into(),
            to,
            disabled: false,
            sending: false,
        }
    }

    #[test]
    fn shelf_never_substitutes_a_peer_or_silently_shrinks_a_group() {
        let primary = Recipient::Primary(1);
        let phone = Recipient::Phone(2);
        let mut live = [target(primary.clone()), target(phone.clone())];
        let selection = [phone.clone(), primary.clone()];
        assert!(ShelfPlan::new(&live[..1], &[]).ready());
        assert!(!ShelfPlan::new(&live[1..], &[]).ready());
        assert!(!ShelfPlan::new(&live, &[]).ready());
        assert!(!ShelfPlan::new(&live[..1], &selection).ready());
        assert!(matches!(
            ShelfPlan::new(&live, &selection[..1]).to,
            Some(Recipient::Phone(2))
        ));
        assert!(
            matches!(ShelfPlan::new(&live, &selection).to, Some(Recipient::Group(g)) if same_selection(&g, &selection))
        );
        live[0].sending = true;
        assert!(!ShelfPlan::new(&live[..1], &[]).ready());
        live[0].sending = false;
        live[1].disabled = true;
        assert!(!ShelfPlan::new(&live, &selection).ready());
        live[1] = target(Recipient::Phone(3));
        assert!(selected(&live, &selection).is_none());
        assert!(!same_selection(&selection, &[primary]));
    }

    #[test]
    fn four_targets_remain_explicit_after_a_role_change() {
        let channel = flume::bounded(1).1;
        let selected = [
            Recipient::Primary(1),
            Recipient::Extra(1, flume::bounded(1).1, 0),
            Recipient::SecondaryPc(1, channel.clone(), 0),
            Recipient::Phone(1),
        ];
        let mut targets = selected.clone().map(target);
        assert!(same_order(&targets, &selected));
        targets.swap(1, 2);
        assert!(!same_order(&targets, &selected));
        targets.swap(1, 2);
        let plan = ShelfPlan::new(&targets, &selected);
        assert!(matches!(plan.to,Some(Recipient::Group(g)) if g.len()==4));
        targets[2] = target(Recipient::SecondaryPc(1, channel, 2));
        assert!(!same_order(&targets, &selected));
        assert!(!ShelfPlan::new(&targets, &selected).ready());
    }

    #[test]
    fn companion_epoch_reuse_and_shelf_edits_require_review() {
        let original = Recipient::Extra(1, flume::bounded(1).1, 0);
        let replacement = target(Recipient::Extra(1, flume::bounded(1).1, 0));
        assert!(!ShelfPlan::new(&[replacement], &[original]).ready());
        let paths = [PathBuf::from("a"), PathBuf::from("b")];
        assert!(shelf_matches(&paths, &paths, true));
        assert!(!shelf_matches(&paths[..1], &paths, true));
        assert!(shelf_matches(&paths[..1], &paths, false));
        assert!(!shelf_matches(&paths[..1], &paths[1..], false));
    }
}
