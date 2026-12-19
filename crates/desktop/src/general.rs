use super::{
    Desktop,
    i18n::tr,
    view::{card, row},
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    component::{
        Disableable, Sizable, StyledExt,
        button::Button,
        input::{Input, InputState},
    },
    *,
};
use std::time::{SystemTime, UNIX_EPOCH};
use twindesk_runtime::{Command, Preferences, transfer_size};

fn note(dark: bool, text: &'static str) -> Div {
    div()
        .text_size(px(12.))
        .text_color(rgb(if dark { 0xb5b5ba } else { 0x606069 }))
        .child(tr(text))
}

impl Desktop {
    fn device_name_editor(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let group = div().v_flex().gap(px(6.)).pb(px(10.)).child(
            row("本机名称").child(
                div()
                    .max_w(relative(0.7))
                    .truncate()
                    .child(self.state.name.clone()),
            ),
        );
        if self.state.port == 0 {
            return group;
        }
        let english = self.state.settings.language == 1;
        let label = |zh, en| if english { en } else { zh };
        if std::env::var("TWINDESK_NAME").is_ok() {
            return group.child(note(dark, label(
                "当前名称由 TWINDESK_NAME 指定。移除该环境变量并重启后即可编辑。",
                "TWINDESK_NAME overrides this name. Remove the variable and restart to edit it.",
            )));
        }
        let saved = &self.state.settings.device_name;
        let input = window.use_keyed_state("local-device-name", cx, |window, cx| {
            InputState::new(window, cx)
                .default_value(saved.clone())
                .placeholder(label("使用系统主机名", "Use system hostname"))
        });
        let value = input.read(cx).value();
        let name = value.trim();
        let valid = Preferences::valid_device_name(name);
        let editable = self.state.mode == twindesk_core::Mode::Home && !self.state.alternate_input;
        let save = Button::new("save-device-name")
            .small()
            .label(tr("保存"))
            .disabled(self.saving || !editable || !valid || name == saved)
            .on_click(cx.listener({
                let input = input.clone();
                move |app, _, window, cx| {
                    let current = app.runtime.snapshot();
                    let name = input.read(cx).value().trim().to_owned();
                    if current.mode == twindesk_core::Mode::Home
                        && !current.alternate_input
                        && Preferences::valid_device_name(&name)
                    {
                        input.update(cx, |field, cx| field.set_value(name.clone(), window, cx));
                        app.save(|prefs| prefs.device_name = name, cx);
                    }
                }
            }));
        let help = if !valid {
            label(
                "名称最多 54 个字符，不能包含换行、控制字符或方向控制符。",
                "Use up to 54 characters without line breaks, control characters or direction overrides.",
            )
        } else if !editable {
            label(
                "请先将键鼠切回本机。",
                "Return control to this computer to rename it.",
            )
        } else if name == saved && !saved.is_empty() && saved != &self.state.name {
            label(
                "新名称已保存。退出并重开 TwinDesk 后，附近设备会看到新名称。",
                "Name saved. Quit and reopen TwinDesk to show it to nearby devices.",
            )
        } else {
            label(
                "附近设备可以看到此名称。留空使用主机名。保存后退出并重开 TwinDesk 生效。",
                "Nearby devices see this name. Leave blank to use the hostname. Quit and reopen TwinDesk after saving.",
            )
        };
        group
            .child(
                div()
                    .h_flex()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&input).small().aria_label(tr("本机名称"))),
                    )
                    .child(save),
            )
            .child(note(dark, help))
    }

    pub(super) fn language_picker(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        self.choices(
            dark,
            "界面语言",
            self.state.settings.language,
            [("简体中文", 0), ("English", 1)],
            |p, language| p.language = language,
            cx,
        )
    }

    pub(super) fn general(
        &self,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> crate::view::Sections {
        let mut startup = card(dark);
        let ready = self.resident.as_ref().is_some_and(|r| r.tray_ready());
        if let Some(resident) = &self.resident {
            startup = startup.child(resident.startup_row(cx));
        }
        if ready {
            startup = startup.child(self.toggle("关闭窗口后继续运行", flag!(keep_running), cx));
        } else {
            startup = startup.child(row("后台菜单不可用，关闭窗口将退出应用"));
        }
        let placement = if cfg!(windows) {
            "从任务栏通知区域打开窗口或退出 TwinDesk。"
        } else if cfg!(target_os = "linux") {
            match (ready, self.state.settings.language == 1) {
                (true, true) => {
                    "Background mode minimizes the window. Use the tray or taskbar to restore it. Wayland may limit focus requests."
                }
                (true, false) => {
                    "常驻时窗口会最小化，可从托盘或任务栏恢复。Wayland 可能限制窗口主动聚焦。"
                }
                (false, true) => {
                    "A StatusNotifier tray is required for background mode. Login startup works independently."
                }
                (false, false) => "常驻需要桌面支持 StatusNotifier 托盘。登录启动可独立使用。",
            }
        } else {
            "从菜单栏打开窗口或退出 TwinDesk。"
        };
        let mut about =
            card(dark)
                .child(self.device_name_editor(dark, window, cx))
                .child(row("TwinDesk").child(
                    option_env!("TWINDESK_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
                ));
        if !self.state.transport.is_empty() {
            about =
                about.child(row("当前连接").child(crate::i18n::transport(&self.state.transport)));
        }
        let group = || div().v_flex().w_full().gap(px(8.));
        let mut sections =
            vec![
            ("外观", group()
            .child(self.appearance(dark, cx))
            .child(card(dark).child(self.language_picker(dark, cx)))),
            ("启动与窗口", group()
            .child(startup.child(self.toggle("自动重新连接", flag!(auto_reconnect), cx)))
            .when(self.resident.is_some(), |el| el.child(note(dark, placement)))),
            ("跨屏输入",
                card(dark)
                    .child(self.toggle("共享触控板手势", flag!(gestures), cx))
                    .child(self.toggle("切换对方的输入法", flag!(input_source), cx)),
            ),
            ("文件共享", group()
            .child(card(dark).child(self.toggle("保留最近的传输记录", flag!(save_history), cx)))
            .child(note(
                dark,
                "本机最多保留 50 条已完成的收发记录。关闭后清空记录，已接收的文件会保留。",
            ))),
        ];
        #[cfg(target_os = "macos")]
        {
            let unlock = &self.state.unlock;
            let mut group =
                card(dark).child(self.toggle("用 Touch ID 解锁已配对的电脑", flag!(touch_id), cx));
            if self.state.settings.touch_id {
                let id = unlock.request.clone();
                let label = if id.is_some() {
                    "确认登记…"
                } else {
                    "解锁…"
                };
                group = group.child(
                    crate::view::literal_row(
                        self.state
                            .peer
                            .clone()
                            .unwrap_or_else(|| tr("等待连接").into()),
                    )
                    .when_some(id.clone(), |row, rid| {
                        row.child(Button::new("decline-touch-id").label(tr("拒绝")).on_click(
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
                            .label(tr(label))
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
            sections.push(("生物识别", group));
        }
        sections.push(("系统集成", self.integration(dark, window, cx)));
        sections.extend([
            ("软件更新", self.updates(dark, window, cx)),
            ("关于", about),
        ]);
        sections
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
                    .label(tr("清空记录"))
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
            let age = crate::i18n::age(elapsed);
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
                            .child(tr(direction)),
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
                row(if self.state.settings.language == 1 {
                    format!("{} transfers", list.len())
                } else {
                    format!("共 {} 条", list.len())
                })
                .child(
                    Button::new("expand-transfers")
                        .label(tr(if self.history_expanded {
                            "收起"
                        } else {
                            "查看全部"
                        }))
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
