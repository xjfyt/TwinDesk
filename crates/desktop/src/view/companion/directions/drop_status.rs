//! Drop has one bidirectional grant pair per conversation. Navigation never
//! enables a grant, marks a message read, or selects a replacement worker.
use super::*;
use twindesk_runtime::chat::local;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Undeclared,
    Closed,
    Invited,
    Waiting,
    Ready(usize),
}

fn status(supported: bool, open: bool, invited: bool, unread: usize) -> Status {
    match (supported, open, invited) {
        (false, _, _) => Status::Undeclared,
        (true, false, false) => Status::Closed,
        (true, false, true) => Status::Invited,
        (true, true, false) => Status::Waiting,
        (true, true, true) => Status::Ready(unread),
    }
}

impl Status {
    fn text(self, tablet: bool) -> (String, &'static str) {
        let (label, reason) = match self {
            Self::Undeclared => (
                "未声明",
                if tablet {
                    "请更新平板端 TwinDesk，并检查是否已开启 Drop 模块。"
                } else {
                    "对方尚未声明随手发能力。请在两台电脑使用支持此功能的桌面版。"
                },
            ),
            Self::Closed => (
                "已关闭",
                "双方开启后即可发送。仅本次连接有效，任一端关闭或断线后清空。",
            ),
            Self::Invited => ("待本机", "对方已开启，确认后即可互发文字。"),
            Self::Waiting => (
                "待对方",
                if tablet {
                    "请在平板的 Drop 页点「本次开启」。"
                } else {
                    "等待对方在「随手发」中开启。两台电脑都需要支持此功能。"
                },
            ),
            Self::Ready(0) => (
                "已开启",
                "本次会话已开启，最多保留 64 条。关闭或断线后清空。",
            ),
            Self::Ready(n) => return (format!("{} · {n}", tr("未读")), "查看本次会话的未读消息。"),
        };
        (tr(label).to_owned(), reason)
    }
}

pub(super) fn cell(app: &Desktop, role: Role, cx: &Context<Desktop>) -> Div {
    let main = &app.state;
    let (target, tablet) = match role {
        Role::Primary => (main, false),
        Role::Extra(peer) if peer.tablet => (peer, true),
        _ => return column().child("—"),
    };
    let allowed = local(main) && (!tablet || media::tablet_local(main, target));
    let room = &target.chat;
    let (label, reason) = if allowed {
        status(room.supported, room.open(), room.invited(), room.unread).text(tablet)
    } else {
        (
            tr("未就绪").to_owned(),
            "演示或远程控制期间隐藏消息。结束演示并将键鼠切回本机后再操作。",
        )
    };
    let epoch = main.session;
    let session = target.session;
    let channel = app
        .file_peer
        .as_ref()
        .filter(|_| tablet)
        .map(|r| r.updates.clone());
    column().child(
        button(("directions-drop", usize::from(tablet)), label)
            .ghost()
            .px(px(3.))
            .disabled(!allowed)
            .tooltip(tr(reason))
            .on_click(cx.listener(move |app, _, window, cx| {
                let live = app.runtime.snapshot();
                if app.page == Page::Devices
                    && live.session == epoch
                    && app.state.session == epoch
                    && local(&live)
                    && local(&app.state)
                    && (!tablet
                        || app.file_peer.as_ref().is_some_and(|worker| {
                            if !same_worker(channel.as_ref(), Some(&worker.updates)) {
                                return false;
                            }
                            let current = worker.snapshot();
                            current.session == session && media::tablet_local(&live, &current)
                        }))
                {
                    app.open_device_chat(tablet, window, cx);
                } else {
                    app.message = "连接已改变，请重新操作".into();
                    cx.notify();
                }
            })),
    )
}

#[cfg(test)]
mod tests {
    use super::{Status, status};

    #[test]
    fn unread_requires_a_supported_conversation_and_both_grants() {
        assert_eq!(status(false, true, true, 9), Status::Undeclared);
        assert_eq!(status(true, false, false, 9), Status::Closed);
        assert_eq!(status(true, false, true, 9), Status::Invited);
        assert_eq!(status(true, true, false, 9), Status::Waiting);
        assert_eq!(status(true, true, true, 0), Status::Ready(0));
        assert_eq!(status(true, true, true, 9), Status::Ready(9));
    }
}
