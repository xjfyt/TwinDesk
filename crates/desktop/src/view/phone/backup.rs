use super::*;

impl Desktop {
    pub(super) fn phone_backup(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        use BackupAction::*;
        let phone = &self.state.phone;
        let view = &phone.backup;
        let epoch = phone.session;
        let revision = view.revision;
        let action = |id: ElementId, text: &'static str, cmd: BackupAction| {
            button(id, text).on_click(cx.listener(move |app, _, _, cx| {
                app.phone_command(epoch, Phone::Backup(revision, cmd), cx)
            }))
        };
        if !view.open {
            return line()
                .child(details(
                    dark,
                    "增量导入",
                    "按相簿导入照片，已导入且仍保存在接收目录的照片会跳过。",
                ))
                .child(action("album-list".into(), "选择相簿", Albums));
        }
        let mut panel = div().v_flex().flex_none().child(
            line()
                .child(div().flex_1().child(format!(
                    "{} {} · {} {} · {} {}",
                    tr("已导入"),
                    view.imported,
                    tr("已跳过"),
                    view.skipped,
                    tr("未导入"),
                    view.failed
                )))
                .child(action(
                    "album-exit".into(),
                    if view.active {
                        "取消导入"
                    } else {
                        "返回相册"
                    },
                    Stop,
                )),
        );
        if let Some(selected) = &view.selected {
            let mut row = literal_row(selected.clone());
            if view.more {
                row = row.child(
                    action("album-continue".into(), "继续补导", Continue).disabled(phone.receiving),
                );
            }
            panel = panel.child(row);
        }
        if let Some(notice) = view.notice {
            panel = panel.child(hint(dark, notice));
        }
        if view.watching {
            panel = panel.child(hint(
                dark,
                "仅本次连接，每 5 分钟检查最新 64 张，最多 12 轮、32 张。关闭相册即停止。",
            ));
        }
        if view.active || view.albums.is_empty() {
            return panel;
        }
        panel = panel.child(hint(
            dark,
            "增量导入每轮最多请求 32 张，可继续补导更早的照片。原件可能需要从云端下载。",
        ));
        panel = panel.child(hint(
            dark,
            "自动收新图从开启时算起，仅本次连接，每 5 分钟检查一次，最多 12 轮、32 张。",
        ));
        panel = panel.child(hint(
            dark,
            "本机会记录照片标识、文件名、大小、时间和接收目录以避免重复导入。忘记手机时会清除记录，保留照片。",
        ));
        for (i, album) in view
            .albums
            .iter()
            .skip(view.page * PAGE)
            .take(PAGE)
            .enumerate()
        {
            panel = panel.child(
                literal_row(album.name.clone())
                    .child(
                        action(("album-start", i).into(), "增量导入", Start(i))
                            .disabled(phone.receiving),
                    )
                    .child(
                        action(("album-watch", i).into(), "自动收新图", Watch(i))
                            .disabled(phone.receiving || phone.sending),
                    ),
            );
        }
        let pages = view.albums.len().div_ceil(PAGE);
        if pages > 1 {
            panel = panel.child(
                line()
                    .child(
                        div()
                            .flex_1()
                            .child(format!("{} / {}", view.page + 1, pages)),
                    )
                    .child(action("album-prev".into(), "上一页", Previous).disabled(view.page == 0))
                    .child(
                        action("album-next".into(), "下一页", Next)
                            .disabled(view.page + 1 == pages),
                    ),
            );
        }
        panel
    }
}
