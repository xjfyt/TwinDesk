use super::*;
use twindesk_runtime::folders::{Action as FolderAction, Settings as FolderSettings, Version};

enum Pick {
    Grant(bool),
    Download(String),
}

#[derive(Default)]
struct Browser {
    directory: String,
    page: usize,
}

#[derive(Default)]
struct Versions {
    settings: Option<FolderSettings>,
    items: Vec<Version>,
    page: usize,
    busy: bool,
}

enum ArchiveResult {
    Listed(Vec<Version>),
    Restored(std::path::PathBuf),
}

impl Desktop {
    fn archive_task(
        &self,
        panel: Entity<Versions>,
        restore: Option<Version>,
        cx: &mut Context<Self>,
    ) {
        let view = self.runtime.snapshot();
        if view.mode != Mode::Home
            || view.settings.folders != self.state.settings.folders
            || panel.read(cx).busy
            || self.saving
        {
            return;
        }
        panel.update(cx, |p, _| p.busy = true);
        cx.notify();
        let folders = view.settings.folders;
        let task = cx.background_executor().spawn(async move {
            let result = match restore {
                Some(item) => item.restore_copy(&folders).map(ArchiveResult::Restored),
                None => folders.versions().map(ArchiveResult::Listed),
            };
            (folders, result)
        });
        cx.spawn(async move |this, cx| {
            let (folders, result) = task.await;
            let _ = this.update(cx, |app, cx| {
                panel.update(cx, |p, _| {
                    p.busy = false;
                    if app.state.settings.folders != folders {
                        return;
                    }
                    match result {
                        Ok(ArchiveResult::Listed(items)) => {
                            p.settings = Some(folders);
                            p.page = 0;
                            p.items = items;
                        }
                        Ok(ArchiveResult::Restored(path)) => {
                            let prefix = if app.state.settings.language == 1 {
                                "Restored to "
                            } else {
                                "已恢复到 "
                            };
                            app.message = format!("{prefix}{}", path.display());
                        }
                        Err(error) => app.message = error.to_string(),
                    }
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn versions(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        const PAGE: usize = 6;
        let panel = window.use_keyed_state(
            ("folder-versions", self.state.session as usize),
            cx,
            |_, _| Versions::default(),
        );
        let state = panel.read(cx);
        let p = &self.state.settings;
        let en = p.language == 1;
        let disabled =
            state.busy || self.saving || self.state.mode != Mode::Home || self.state.port == 0;
        let open = state.settings.as_ref() == Some(&p.folders);
        let load = panel.clone();
        let mut body = card(dark).child(
            line()
                .child(literal_details(
                    dark,
                    if en {
                        "Keep previous versions"
                    } else {
                        "保留被替换的旧版本"
                    },
                    if en {
                        "Uses local storage. Remove old versions manually."
                    } else {
                        "保存在本机恢复目录，占用磁盘空间，需手动清理。"
                    },
                ))
                .child(
                    button(
                        "folder-versions-load",
                        if state.busy {
                            if en { "Working…" } else { "处理中…" }
                        } else if open {
                            tr("刷新")
                        } else if en {
                            "Versions"
                        } else {
                            "版本记录"
                        },
                    )
                    .disabled(disabled)
                    .on_click(
                        cx.listener(move |app, _, _, cx| app.archive_task(load.clone(), None, cx)),
                    ),
                )
                .child(
                    self.switch(
                        if en {
                            "Keep previous versions"
                        } else {
                            "保留被替换的旧版本"
                        },
                        |p| &mut p.folders.keep_versions,
                        cx,
                    )
                    .disabled(disabled),
                ),
        );
        if !open {
            return body;
        }
        let state = panel.read(cx);
        let pages = state.items.len().div_ceil(PAGE).max(1);
        let page = state.page.min(pages - 1);
        for (i, item) in state.items.iter().skip(page * PAGE).take(PAGE).enumerate() {
            let copy = item.clone();
            let panel = panel.clone();
            let age = i18n::age(item.archived.elapsed().unwrap_or_default().as_secs());
            let size = twindesk_runtime::transfer_size(item.bytes);
            body = body.child(divider(dark)).child(
                line()
                    .child(literal_details(
                        dark,
                        item.path.clone(),
                        format!("{age} · {size}"),
                    ))
                    .child(
                        button(
                            ("folder-version-restore", i),
                            if en { "Restore copy" } else { "恢复副本" },
                        )
                        .disabled(disabled)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.archive_task(panel.clone(), Some(copy.clone()), cx)
                        })),
                    ),
            );
        }
        body = body.child(hint(
            dark,
            if state.items.is_empty() {
                tr("还没有归档文件")
            } else if en {
                "Restored files rejoin sync. Existing names get a number."
            } else {
                "恢复后会重新参与同步。同名时自动编号，保留现有文件和归档。"
            },
        ));
        let mut footer = line().justify_end();
        if pages > 1 {
            footer = footer.child(literal_hint(dark, format!("{} / {pages}", page + 1)));
            for (label, next, off) in [
                ("上一页", page.saturating_sub(1), page == 0),
                ("下一页", page + 1, page + 1 == pages),
            ] {
                let panel = panel.clone();
                footer = footer.child(
                    button(
                        ("folder-versions-page", usize::from(label == "下一页")),
                        label,
                    )
                    .disabled(off || disabled)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        panel.update(cx, |p, _| p.page = next);
                        cx.notify();
                    })),
                );
            }
        }
        body.child(
            footer.child(
                button("folder-versions-close", if en { "Close" } else { "收起" })
                    .disabled(state.busy)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        panel.update(cx, |p, _| *p = Versions::default());
                        cx.notify();
                    })),
            ),
        )
    }

    fn pick_folder(&self, pick: Pick, cx: &mut Context<Self>) {
        if self.runtime.snapshot().mode != Mode::Home {
            return;
        }
        let session = self.state.session;
        let peer = self.state.folders.peer_id.clone();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            directories: true,
            files: false,
            multiple: false,
            prompt: Some(
                tr(match pick {
                    Pick::Grant(true) => "启用双向同步",
                    Pick::Grant(false) => "共享此目录",
                    Pick::Download(_) => "下载到此处",
                })
                .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            let result = picker.await;
            let _ = this.update(cx, |app, cx| {
                match result {
                    Ok(Ok(None)) => return,
                    Ok(Ok(Some(paths))) => {
                        let Some(directory) = paths.into_iter().next() else {
                            return;
                        };
                        if session != app.state.session
                            || app.runtime.snapshot().mode != Mode::Home
                            || peer.is_empty()
                            || peer != app.state.folders.peer_id
                        {
                            app.message = tr("连接已改变，请重新操作").into();
                        } else {
                            match pick {
                                Pick::Grant(sync) => {
                                    let mut folders = app.state.settings.folders.clone();
                                    match folders.select(&peer, sync, directory) {
                                        Ok(()) => app.save(|p| p.folders = folders, cx),
                                        Err(e) => app.message = e.to_string(),
                                    }
                                }
                                Pick::Download(path) => app.action(
                                    Action::Folders(FolderAction::Download { path, directory }),
                                    cx,
                                ),
                            }
                        }
                    }
                    _ => app.message = tr("无法打开系统选择器").into(),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn folder_grant(&self, dark: bool, sync: bool, cx: &mut Context<Self>) -> Div {
        let p = &self.state.settings;
        let v = &self.state.folders;
        let path = p.folders.directory(sync);
        let disabled = self.saving || self.state.port == 0 || self.state.mode != Mode::Home;
        let can_select =
            !v.peer_id.is_empty() && !v.paused && p.send_files && (!sync || p.receive_files);
        let id = usize::from(sync);
        let title = if sync { "双向同步" } else { "只读共享" };
        let description = path
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| tr("未选择目录").into());
        line()
            .child(literal_details(dark, tr(title), description))
            .when(path.is_some(), |r| {
                r.child(
                    button(
                        ("folder-revoke", id),
                        if sync { "停止同步" } else { "取消共享" },
                    )
                    .disabled(disabled)
                    .on_click(
                        cx.listener(move |app, _, _, cx| app.save(|p| p.folders.revoke(sync), cx)),
                    ),
                )
            })
            .child(
                button(
                    ("folder-select", id),
                    if path.is_some() {
                        "更改…"
                    } else {
                        "选择…"
                    },
                )
                .disabled(disabled || !can_select)
                .on_click(cx.listener(move |app, _, _, cx| app.pick_folder(Pick::Grant(sync), cx))),
            )
    }

    pub(super) fn folders(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = &self.state.settings;
        let v = &self.state.folders;
        let connected = self.state.peer.is_some() && !v.peer_id.is_empty();
        let paused = v.paused;
        let mut group = stack()
            .child(titled("本机目录", rows(dark, [
                self.folder_grant(dark, false, cx),
                self.folder_grant(dark, true, cx),
            ])))
            .child(hint(dark, "只读共享允许对方浏览和下载。双方都选择同步目录后，文件会自动互传，同名冲突保留两份。默认从另一端恢复单端删除的文件。"));
        if let Some(sync) = p.folders.directory(true) {
            group = group.child(self.versions(dark, window, cx));
            if v.sync_limit > 0 {
                let summary = match (p.language == 1, v.empty_dirs) {
                    (true, true) if v.follow_dir_removals => {
                        "Deletions apply only to confirmed leaf folders that are still empty"
                    }
                    (false, true) if v.follow_dir_removals => "仅确认过且仍为空的末级目录跟随删除",
                    (true, true) => {
                        "Files and empty folders · Empty folders are merged, never deleted"
                    }
                    (true, false) => "Files only · The peer does not support empty folders",
                    (false, true) => "文件和空目录 · 空目录仅合并，不跟随删除",
                    (false, false) => "仅文件 · 对方暂不支持空目录同步",
                };
                group = group.child(literal_hint(
                    dark,
                    format!("{} / {} · {summary}", v.sync_entries, v.sync_limit),
                ));
            }
            if v.reused_bytes > 0 {
                let prefix = if p.language == 1 {
                    "Sync reused local data · "
                } else {
                    "本轮同步已复用本机数据 · "
                };
                group = group.child(literal_hint(
                    dark,
                    format!(
                        "{prefix}{}",
                        twindesk_runtime::transfer_size(v.reused_bytes)
                    ),
                ));
            }
            let recovery = sync.join(".twindesk-recovery");
            let row = row("跟随重命名和删除")
                .child(
                    button("folder-recovery", "查看恢复目录")
                        .disabled(self.state.mode != Mode::Home)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if recovery.is_dir() {
                                cx.reveal_path(&recovery);
                            } else {
                                app.message = tr("还没有归档文件").into();
                                cx.notify();
                            }
                        })),
                )
                .child(
                    self.switch("跟随重命名和删除", |p| &mut p.folders.follow_removals, cx)
                        .disabled(
                            self.saving || self.state.port == 0 || self.state.mode != Mode::Home,
                        ),
                );
            group = group.child(
                card(dark).child(row).child(
                    hint(
                        dark,
                        if v.follow_removals {
                            "两端已开启。旧名和已删除文件会移入恢复目录，本地修改优先保留。"
                        } else {
                            "两端都开启才生效。旧文件移入恢复目录，可手动移回来。"
                        },
                    )
                    .pb(px(10.)),
                ),
            );
        }
        if self.state.mode != Mode::Home {
            group = group.child(note(tr("将键鼠切回本机后才能更改授权。"), false));
        }
        if !p.send_files || !p.receive_files {
            group = group.child(note(tr("请在「文件共享」设置中开启发送以共享目录、开启接收以下载。双向同步需要同时开启两项。"), true));
        }
        if !connected {
            return group.child(note(
                tr("连接配对设备后再选择目录。离线更改将在重连后比对。"),
                false,
            ));
        }
        group = group.child(
            card(dark).child(
                line()
                    .child(literal_details(
                        dark,
                        self.state.peer.clone().unwrap_or_default(),
                        if !v.supported {
                            tr("等待对方支持共享文件夹").to_owned()
                        } else if v.sync_status.is_empty() {
                            tr("已连接").to_owned()
                        } else {
                            i18n::status(&v.sync_status)
                        },
                    ))
                    .child(
                        button("folders-refresh", "刷新")
                            .disabled(paused || !v.supported)
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.action(Action::Folders(FolderAction::Refresh), cx)
                            })),
                    )
                    .child(
                        button("folders-pause", if paused { "恢复" } else { "全部暂停" }).on_click(
                            cx.listener(move |app, _, _, cx| {
                                app.action(Action::Folders(FolderAction::Pause(!paused)), cx)
                            }),
                        ),
                    ),
            ),
        );
        if !v.notice.is_empty() {
            group = group.child(note(i18n::status(&v.notice), false));
        }
        if paused || !v.supported || !p.receive_files {
            return group;
        }
        let Some(share) = &v.share else {
            return group.child(hint(dark, "对方尚未共享目录。"));
        };
        group = group.child(
            card(dark).child(
                line()
                    .child(literal_details(
                        dark,
                        tr("系统只读访问"),
                        tr("需要系统支持 WebDAV，刷新或断开后停止。"),
                    ))
                    .when(v.mounted, |r| {
                        r.child(button("folder-unmount", "停止访问").on_click(cx.listener(
                            |app, _, _, cx| {
                                app.action(Action::Folders(FolderAction::Mount(false)), cx)
                            },
                        )))
                    })
                    .child(
                        button(
                            "folder-mount",
                            if v.mounted {
                                "重新打开"
                            } else {
                                "在系统中打开"
                            },
                        )
                        .disabled(v.entries.is_empty() || self.state.mode != Mode::Home)
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.action(Action::Folders(FolderAction::Mount(true)), cx)
                        })),
                    ),
            ),
        );

        const PAGE: usize = 16;
        let browser = window.use_keyed_state(
            ("folder-browser", self.state.session as usize),
            cx,
            |_, _| Browser::default(),
        );
        let current = browser.read(cx);
        let dir = if v
            .entries
            .iter()
            .any(|e| e.dir && e.path == current.directory)
        {
            &current.directory[..]
        } else {
            ""
        };
        let mut children: Vec<_> = v
            .entries
            .iter()
            .filter(|entry| entry.path.rsplit_once('/').map_or("", |(parent, _)| parent) == dir)
            .collect();
        children.sort_by_key(|e| !e.dir);
        let pages = children.len().div_ceil(PAGE).max(1);
        let page = current.page.min(pages - 1);
        let parent = dir
            .rsplit_once('/')
            .map_or("", |(parent, _)| parent)
            .to_owned();
        let up = browser.clone();
        let mut lines = vec![
            line()
                .child(
                    button("folder-parent", "上一级")
                        .disabled(dir.is_empty())
                        .on_click(cx.listener(move |_, _, _, cx| {
                            up.update(cx, |b, _| {
                                b.directory = parent.clone();
                                b.page = 0;
                            });
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(format!("{share}/{dir}")),
                )
                .child(literal_hint(dark, format!("{} / {pages}", page + 1))),
        ];
        for (i, e) in children.iter().skip(page * PAGE).take(PAGE).enumerate() {
            let (path, folder) = (e.path.clone(), e.dir);
            let state = browser.clone();
            let name = path.rsplit('/').next().unwrap().to_owned();
            let size = if folder {
                tr("文件夹").to_owned()
            } else if e.size < 1024 {
                format!("{} B", e.size)
            } else if e.size < 1024 * 1024 {
                format!("{:.1} KiB", e.size as f64 / 1024.)
            } else {
                format!("{:.1} MiB", e.size as f64 / 1048576.)
            };
            lines.push(
                line()
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(literal_hint(dark, size))
                    .child(
                        button(("folder-item", i), if folder { "打开" } else { "下载…" })
                            .disabled(!folder && v.busy)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if folder {
                                    state.update(cx, |b, _| {
                                        b.directory = path.clone();
                                        b.page = 0;
                                    });
                                    cx.notify();
                                } else {
                                    app.pick_folder(Pick::Download(path.clone()), cx);
                                }
                            })),
                    ),
            );
        }
        if children.is_empty() {
            lines.push(row("没有可浏览的项目"));
        }
        if pages > 1 {
            let mut footer = line().justify_end();
            for (label, next, disabled) in [
                ("上一页", page.saturating_sub(1), page == 0),
                ("下一页", page + 1, page + 1 == pages),
            ] {
                let state = browser.clone();
                footer = footer.child(button(label, label).disabled(disabled).on_click(
                    cx.listener(move |_, _, _, cx| {
                        state.update(cx, |b, _| b.page = next);
                        cx.notify();
                    }),
                ));
            }
            lines.push(footer);
        }
        group.child(titled("对方共享的目录", rows(dark, lines)))
    }
}
