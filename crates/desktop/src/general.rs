use super::{
    Desktop,
    view::{card, row},
};
#[cfg(target_os = "macos")]
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    component::{Disableable, StyledExt, button::Button},
    *,
};
use std::time::{SystemTime, UNIX_EPOCH};
use twindesk_runtime::{Command, transfer_size};

fn note(dark: bool, text: &'static str) -> Div {
    div()
        .text_size(px(12.))
        .text_color(rgb(if dark { 0xb5b5ba } else { 0x606069 }))
        .child(text)
}

impl Desktop {
    pub(super) fn general(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let mut startup = card(dark);
        if let Some(resident) = &self.resident {
            startup = startup.child(resident.startup_row(cx)).child(self.toggle(
                "关闭窗口后继续运行",
                |p| &mut p.keep_running,
                cx,
            ));
        } else {
            startup = startup.child(row("后台菜单不可用，关闭窗口将退出应用"));
        }
        let placement = if cfg!(windows) {
            "从任务栏通知区域打开窗口或退出 TwinDesk。"
        } else {
            "从菜单栏打开窗口或退出 TwinDesk。"
        };
        let mut about =
            card(dark)
                .child(row("本机名称").child(self.state.name.clone()))
                .child(row("TwinDesk Rust").child(
                    option_env!("TWINDESK_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
                ));
        if !self.state.transport.is_empty() {
            about = about.child(row("当前连接").child(self.state.transport.clone()));
        }
        let body = div()
            .v_flex()
            .gap(px(12.))
            .child("启动与窗口")
            .child(startup)
            .child(note(dark, placement))
            .child("跨屏输入")
            .child(
                card(dark)
                    .child(self.toggle("共享触控板手势", |p| &mut p.gestures, cx))
                    .child(self.toggle("切换对方的输入法", |p| &mut p.input_source, cx)),
            )
            .child("文件共享")
            .child(card(dark).child(self.toggle("保留最近的传输记录", |p| &mut p.save_history, cx)))
            .child(note(
                dark,
                "本机最多保留 50 条已完成的收发记录。关闭后清空记录，已接收的文件会保留。",
            ));
        #[cfg(target_os = "macos")]
        let body = {
            let unlock = &self.state.unlock;
            let mut group = card(dark).child(self.toggle(
                "用 Touch ID 解锁已配对的电脑",
                |p| &mut p.touch_id,
                cx,
            ));
            if self.state.settings.touch_id {
                let id = unlock.request.clone();
                let label = if id.is_some() {
                    "确认登记…"
                } else {
                    "解锁…"
                };
                group = group.child(
                    row(self.state.peer.clone().unwrap_or_else(|| "等待连接".into()))
                        .when_some(id.clone(), |row, rid| {
                            row.child(Button::new("decline-touch-id").label("拒绝").on_click(
                                cx.listener(move |app, _, _, cx| {
                                    app.action(
                                        twindesk_runtime::Action::DeclineTouchId(rid.clone()),
                                        cx,
                                    )
                                }),
                            ))
                        })
                        .child(
                            Button::new("touch-id")
                                .label(label)
                                .disabled(
                                    (id.is_none() && !unlock.ready)
                                        || self.state.mode != twindesk_core::Mode::Home,
                                )
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.action(twindesk_runtime::Action::TouchId(id.clone()), cx)
                                })),
                        ),
                );
                if !unlock.notice.is_empty() {
                    group = group.child(row(unlock.notice.clone()));
                }
                group = group.child(note(
                    dark,
                    "仅支持局域网内已启用生物识别的兼容主机。先在对方的登录设置中添加此 Mac。",
                ));
            }
            body.child("生物识别").child(group)
        };
        body.child("关于").child(about)
    }

    pub(super) fn history(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let mut section = div().v_flex().gap(px(8.));
        if !self.state.settings.save_history {
            return section;
        }
        let list = &self.state.history;
        section = section.child(
            row("最近传输").child(
                Button::new("clear-history")
                    .label("清空记录")
                    .disabled(list.is_empty())
                    .on_click(cx.listener(|app, _, _, cx| app.submit(Command::ClearHistory, cx))),
            ),
        );
        if list.is_empty() {
            return section.child(note(dark, "文件发送或接收完成后，记录会显示在这里。"));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut records = card(dark);
        for t in list
            .iter()
            .take(if self.history_expanded { list.len() } else { 5 })
        {
            let elapsed = now.saturating_sub(t.at);
            let age = match elapsed {
                0..60 => "刚刚".into(),
                60..3600 => format!("{} 分钟前", elapsed / 60),
                3600..86400 => format!("{} 小时前", elapsed / 3600),
                _ => format!("{} 天前", elapsed / 86400),
            };
            let direction = if t.received { "接收" } else { "发送" };
            records = records.child(
                div()
                    .h_flex()
                    .gap(px(12.))
                    .min_h(px(36.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(if dark { 0x64b5ff } else { 0x0063c0 }))
                            .child(direction),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(t.name.clone()))
                    .child(
                        div()
                            .text_size(px(12.))
                            .child(format!("{} · {age}", transfer_size(t.bytes))),
                    ),
            );
        }
        if list.len() > 5 {
            records = records.child(
                row(format!("共 {} 条", list.len())).child(
                    Button::new("expand-transfers")
                        .label(if self.history_expanded {
                            "收起"
                        } else {
                            "查看全部"
                        })
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.history_expanded = !app.history_expanded;
                            cx.notify();
                        })),
                ),
            );
        }
        section.child(records)
    }
}
