use super::*;

impl Desktop {
    pub(super) fn phone_browser(
        &self,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        use BrowseAction::*;
        let phone = &self.state.phone;
        let browser = &phone.browser;
        let epoch = phone.session;
        let revision = browser.revision;
        let ready = self.phone_ready();
        let action = |cx: &Context<Self>, id: ElementId, text: &'static str, a: BrowseAction| {
            button(id, text)
                .disabled(!ready || (browser.loading && !matches!(a, Close)))
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.phone_command(epoch, Phone::Browse(revision, a), cx);
                }))
        };
        let mut panel = div().v_flex().flex_none().pb(px(8.));
        if !browser.open {
            panel = panel.child(
                line()
                    .child(details(
                        dark,
                        "浏览手机文件",
                        "只读浏览。Android 11 及以上需所有文件访问权限，iOS 仅限 TwinDesk 文件夹。",
                    ))
                    .child(action(cx, "browse-open".into(), "浏览文件", Open)),
            );
            if let Some(msg) = browser.notice {
                panel = panel.child(hint(dark, msg));
            }
            return panel;
        }
        if !ready {
            return panel.child(line().child(hint(dark, "请先将键鼠切回本机。")));
        }
        panel = panel.child(
            row("浏览手机文件")
                .child(action(cx, "browse-refresh".into(), "刷新", Refresh))
                .child(action(cx, "browse-close".into(), "关闭浏览", Close)),
        );
        let message = if browser.loading {
            Some("正在读取手机目录…")
        } else {
            browser.notice.or(match browser.permission {
                Permission::Ask => {
                    Some("Android 需要所有文件访问权限。也可以直接在手机上发送文件。")
                }
                Permission::Denied => Some("此手机或应用版本不支持文件浏览，请在手机上发送文件。"),
                _ => None,
            })
        };
        if let Some(msg) = message {
            panel = panel.child(hint(dark, msg));
        }
        if browser.permission == Permission::Ask {
            panel = panel.child(line().child(action(cx, "browse-ask".into(), "请求文件权限", Ask)));
        }
        if browser.permission != Permission::Granted {
            return panel;
        }
        panel = panel.child(
            line()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(format!("/{}", browser.path)),
                )
                .child(
                    action(cx, "browse-up".into(), "上一级", Up)
                        .disabled(browser.path.is_empty() || browser.loading),
                ),
        );
        if browser.incomplete {
            panel = panel.child(hint(
                dark,
                "部分项目可能未显示。手机最多返回 5000 项，隐藏文件和不安全的路径会被跳过。",
            ));
        }
        let selected = window.use_keyed_state(format!("browser-{epoch}-{revision}"), cx, |_, _| {
            [false; PAGE]
        });
        let current = *selected.read(cx);
        let choosing = current.contains(&true);
        let items = browser.items();
        let available: Selection = std::array::from_fn(|i| items.get(i).is_some_and(|e| !e.folder));
        if available.contains(&true) {
            let download = action(cx, "browse-batch".into(), "下载所选", Import(current))
                .disabled(!choosing || phone.receiving);
            panel = panel.child(batch(&selected, available, download, cx));
        }
        for (index, entry) in items.iter().enumerate() {
            let detail = if entry.folder {
                tr("文件夹").to_owned()
            } else {
                twindesk_runtime::transfer_size(entry.size)
            };
            let row = line().child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(entry.name.clone()))
                    .child(literal_hint(dark, detail)),
            );
            panel = panel.child(if entry.folder {
                row.child(action(
                    cx,
                    ("browse-enter", index).into(),
                    "打开",
                    Enter(index),
                ))
            } else {
                row.child(pick(index, dark, &selected, cx))
                    .when(!choosing, |el| {
                        el.child(
                            action(
                                cx,
                                ("browse-save", index).into(),
                                "下载",
                                Import(one(index)),
                            )
                            .disabled(phone.receiving),
                        )
                    })
            });
        }
        if browser.pages() > 1 {
            panel = panel.child(
                line()
                    .child(div().flex_1().child(format!(
                        "{} / {}",
                        browser.page + 1,
                        browser.pages()
                    )))
                    .child(
                        action(cx, "browse-prev".into(), "上一页", Previous)
                            .disabled(browser.page == 0),
                    )
                    .child(
                        action(cx, "browse-next".into(), "下一页", Next)
                            .disabled(browser.page + 1 == browser.pages()),
                    ),
            );
        }
        panel
    }
}
