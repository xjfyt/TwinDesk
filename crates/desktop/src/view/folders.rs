use super::*;
use gpui_kit::component::input::{Input, InputState};
use std::{collections::HashMap, path::PathBuf};
use twindesk_runtime::folders::{Action as FolderAction, Settings as FolderSettings, Version};

enum Pick {
    Grant(bool),
    Download(String),
    Export(Entity<Versions>, Arc<Version>),
}

#[derive(Default)]
struct Browser {
    directory: String,
    page: usize,
}

struct VersionRow {
    version: Arc<Version>,
    search: String,
    keep: Option<Arc<Version>>,
}

impl From<Version> for VersionRow {
    fn from(version: Version) -> Self {
        Self {
            search: version.path.to_lowercase(),
            keep: None,
            version: Arc::new(version),
        }
    }
}

#[derive(Default)]
struct Versions {
    settings: Option<FolderSettings>,
    items: Vec<VersionRow>,
    hits: Vec<usize>,
    by_size: Vec<usize>,
    preview: bool,
    eligible: bool,
    query: String,
    largest_first: bool,
    bytes: u64,
    page: usize,
    busy: bool,
}

const PRUNE_LIMIT: usize = 128;
type Selection = Vec<(Arc<Version>, Arc<Version>)>;

impl Versions {
    // Run once on the background executor. The disk catalog is newest first.
    fn from_items(items: Vec<Version>) -> Self {
        let mut latest = HashMap::new();
        let items: Vec<_> = items
            .into_iter()
            .map(|item| {
                let mut row = VersionRow::from(item);
                let newer = latest
                    .entry(row.version.path.clone())
                    .or_insert_with(|| row.version.clone());
                if row.version.older_than(newer) {
                    row.keep = Some(newer.clone());
                }
                row
            })
            .collect();
        let mut by_size: Vec<_> = (0..items.len()).collect();
        by_size.sort_by_key(|&i| std::cmp::Reverse(items[i].version.bytes));
        Self {
            items,
            by_size,
            ..Default::default()
        }
    }

    // Reuse the matching indices across progress, status and focus updates.
    fn filter(&mut self, query: String, largest_first: bool) {
        self.page = 0;
        self.query = query;
        self.largest_first = largest_first;
        self.bytes = 0;
        self.preview = false;
        self.eligible = false;
        self.hits.clear();
        for i in 0..self.items.len() {
            let index = if largest_first { self.by_size[i] } else { i };
            let row = &self.items[index];
            if self.query.is_empty() || row.search.contains(&self.query) {
                self.hits.push(index);
                self.eligible |= row.keep.is_some();
                self.bytes += row.version.bytes;
            }
        }
    }

    fn preview_cleanup(&mut self) {
        if self.busy || self.preview || !self.eligible {
            return;
        }
        self.hits.retain(|&i| self.items[i].keep.is_some());
        if !self.largest_first {
            self.hits.reverse();
        }
        self.hits.truncate(PRUNE_LIMIT);
        self.bytes = self.hits.iter().map(|&i| self.items[i].version.bytes).sum();
        self.page = 0;
        self.preview = true;
    }

    fn selection(&self) -> Selection {
        if !self.preview || self.busy {
            return Vec::new();
        }
        self.hits
            .iter()
            .filter_map(|&i| {
                let row = &self.items[i];
                Some((row.version.clone(), row.keep.clone()?))
            })
            .collect()
    }
}

enum ArchiveTask {
    List,
    Cleanup(Selection),
    Restore(Arc<Version>),
    Export(Arc<Version>, PathBuf),
}

enum ArchiveResult {
    Listed(Box<Versions>, Option<(usize, usize)>),
    Restored(PathBuf),
}

impl Desktop {
    fn archive_task(&self, panel: Entity<Versions>, action: ArchiveTask, cx: &mut Context<Self>) {
        let view = self.runtime.snapshot();
        if view.mode != Mode::Home
            || view.settings.folders != self.state.settings.folders
            || view.port == 0
            || (!matches!(action, ArchiveTask::List)
                && panel.read(cx).settings.as_ref() != Some(&view.settings.folders))
            || panel.read(cx).busy
            || self.saving
        {
            return;
        }
        panel.update(cx, |p, _| p.busy = true);
        cx.notify();
        let rescan = matches!(action, ArchiveTask::Restore(_));
        let folders = view.settings.folders.clone();
        let task = cx.background_executor().spawn(async move {
            let result = match action {
                ArchiveTask::List => folders.versions().map(|items| {
                    ArchiveResult::Listed(Box::new(Versions::from_items(items)), None)
                }),
                ArchiveTask::Cleanup(selected) => {
                    let total = selected.len();
                    let removed = selected
                        .into_iter()
                        .filter(|(old, keep)| old.prune_older(&folders, keep).is_ok())
                        .count();
                    folders.versions().map(|items| {
                        ArchiveResult::Listed(
                            Box::new(Versions::from_items(items)),
                            Some((removed, total - removed)),
                        )
                    })
                }
                ArchiveTask::Restore(item) => {
                    item.restore_copy(&folders).map(ArchiveResult::Restored)
                }
                ArchiveTask::Export(item, dir) => item
                    .export_copy(&folders, &dir)
                    .map(ArchiveResult::Restored),
            };
            (folders, result)
        });
        cx.spawn(async move |this, cx| {
            let (folders, result) = task.await;
            let _ = this.update(cx, |app, cx| {
                if rescan
                    && result.is_ok()
                    && app.state.settings.folders == folders
                    && app.state.peer.is_some()
                    && app.state.folders.sync_limit > 0
                {
                    app.action(Action::Folders(FolderAction::SyncNow), cx);
                }
                panel.update(cx, |p, _| {
                    p.busy = false;
                    if app.state.settings.folders != folders {
                        return;
                    }
                    match result {
                        Ok(ArchiveResult::Listed(mut rows, result)) => {
                            rows.settings = Some(folders);
                            rows.filter(p.query.clone(), p.largest_first);
                            *p = *rows;
                            if let Some((removed, skipped)) = result {
                                app.message = if app.state.settings.language == 1 {
                                    format!("Deleted {removed} older versions · Skipped {skipped}")
                                } else {
                                    format!("已删除 {removed} 个旧版本，跳过 {skipped} 个")
                                };
                            }
                        }
                        Ok(ArchiveResult::Restored(path)) => {
                            let prefix = if app.state.settings.language == 1 {
                                "Restored to "
                            } else {
                                "已恢复到 "
                            };
                            app.message = format!("{prefix}{}", path.display());
                        }
                        Err(error) => {
                            if p.preview {
                                *p = Versions::default();
                            }
                            app.message = error.to_string();
                        }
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
                    .disabled(disabled || state.preview)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.archive_task(load.clone(), ArchiveTask::List, cx)
                    })),
                )
                .child(
                    self.switch(
                        if en {
                            "Keep previous versions"
                        } else {
                            "保留被替换的旧版本"
                        },
                        flag!(folders.keep_versions),
                        cx,
                    )
                    .disabled(disabled),
                ),
        );
        if !open {
            return body;
        }
        let search = window.use_keyed_state(
            ("folder-search", self.state.session as usize),
            cx,
            |window, cx| InputState::new(window, cx).placeholder(tr("搜索文件名或相对路径")),
        );
        let query = search.read(cx).value().trim().to_lowercase();
        if !panel.read(cx).preview && panel.read(cx).query != query {
            panel.update(cx, |p, _| p.filter(query, p.largest_first));
        }
        let state = panel.read(cx);
        let mut order = segments(dark);
        for (largest, title) in [(false, "最近归档"), (true, "大文件优先")] {
            let panel = panel.clone();
            order = order.child(
                segment(
                    ("version-order", usize::from(largest)),
                    title,
                    state.largest_first == largest,
                    dark,
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    panel.update(cx, |p, _| p.filter(p.query.clone(), largest));
                    cx.notify();
                })),
            );
        }
        let count = state.hits.len();
        let total = state.items.len();
        let size = twindesk_runtime::transfer_size(state.bytes);
        if state.preview {
            let cancel = panel.clone();
            let summary = if en {
                format!("To delete · {count} versions · {size}")
            } else {
                format!("待删除 {count} 个旧版本 · {size}")
            };
            body = body
                .child(divider(dark))
                .child(
                    line()
                        .child(literal_details(dark, tr("清理预览"), summary))
                        .child(
                            button("versions-cancel", "取消")
                                .disabled(state.busy)
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cancel.update(cx, |p, _| {
                                        p.filter(p.query.clone(), p.largest_first)
                                    });
                                    cx.notify();
                                })),
                        ),
                )
                .child(hint(
                    dark,
                    tr("仅永久删除预览中所有页的旧版本，每个路径保留最新归档。无法撤销。"),
                ));
        } else {
            body = body.child(divider(dark)).child(
                line()
                    .child(
                        div().min_w_0().flex_1().child(
                            Input::new(&search)
                                .small()
                                .cleanable(true)
                                .aria_label(tr("搜索文件名或相对路径")),
                        ),
                    )
                    .child(order)
                    .child(literal_hint(dark, format!("{count} / {total} · {size}"))),
            );
        }
        let pages = count.div_ceil(PAGE).max(1);
        let page = state.page.min(pages - 1);
        for &i in state.hits.iter().skip(page * PAGE).take(PAGE) {
            let item = &state.items[i].version;
            let age = i18n::age(item.archived.elapsed().unwrap_or_default().as_secs());
            let size = twindesk_runtime::transfer_size(item.bytes);
            if state.preview {
                body = body
                    .child(divider(dark))
                    .child(line().child(literal_details(
                        dark,
                        item.path.clone(),
                        format!("{age} · {size}"),
                    )));
                continue;
            }
            let copy = item.clone();
            let export = item.clone();
            let export_panel = panel.clone();
            let panel = panel.clone();
            body = body.child(divider(dark)).child(
                line()
                    .child(literal_details(
                        dark,
                        item.path.clone(),
                        format!("{age} · {size}"),
                    ))
                    .child(
                        button(("folder-version-export", i), "另存到…")
                            .disabled(disabled)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.pick_folder(
                                    Pick::Export(export_panel.clone(), export.clone()),
                                    cx,
                                )
                            })),
                    )
                    .child(
                        button(
                            ("folder-version-restore", i),
                            if en { "Restore copy" } else { "恢复副本" },
                        )
                        .disabled(disabled)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.archive_task(panel.clone(), ArchiveTask::Restore(copy.clone()), cx)
                        })),
                    ),
            );
        }
        body = body.child(hint(
            dark,
            if state.preview {
                tr("每次最多清理 128 个版本。归档有变化或无法确认时会跳过。")
            } else if state.items.is_empty() {
                tr("还没有归档文件")
            } else if state.hits.is_empty() {
                tr("没有匹配的记录。")
            } else {
                tr("恢复副本会参与同步。另存到其他位置可单独保留副本。同名时自动编号。")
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
        if state.preview {
            let confirm = panel.clone();
            return body.child(
                footer.child(
                    button("versions-confirm", "确认永久删除")
                        .danger()
                        .disabled(disabled || count == 0)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            let selected = confirm.read(cx).selection();
                            if !selected.is_empty() {
                                app.archive_task(
                                    confirm.clone(),
                                    ArchiveTask::Cleanup(selected),
                                    cx,
                                );
                            }
                        })),
                ),
            );
        }
        let show = panel.clone();
        if state.eligible {
            footer = footer.child(
                button("versions-preview", "预览清理")
                    .disabled(disabled)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        show.update(cx, |p, _| p.preview_cleanup());
                        cx.notify();
                    })),
            );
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
                    Pick::Export(..) => "保存归档副本",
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
                            || (!matches!(pick, Pick::Export(..)) && peer.is_empty())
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
                                Pick::Export(panel, item) => app.archive_task(
                                    panel,
                                    ArchiveTask::Export(item, directory),
                                    cx,
                                ),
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
                let schedule = if v.index_blocked {
                    "索引保存失败 · 每 5 秒重试"
                } else if v.scanning {
                    "正在扫描本机同步目录…"
                } else if v.watching {
                    "监听文件变化 · 每 90 秒复查"
                } else {
                    "定时检查 · 每 20 秒一次"
                };
                group = group.child(
                    card(dark).child(
                        line()
                            .child(literal_details(
                                dark,
                                tr(schedule),
                                if v.index_blocked {
                                    tr("请检查同步目录权限和可用空间。").to_owned()
                                } else {
                                    format!("{} / {} · {summary}", v.sync_entries, v.sync_limit)
                                },
                            ))
                            .child(
                                button("folder-check-sync", "立即比对")
                                    .disabled(!connected || paused || v.scanning)
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        app.action(Action::Folders(FolderAction::SyncNow), cx)
                                    })),
                            ),
                    ),
                );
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
                    self.switch("跟随重命名和删除", flag!(folders.follow_removals), cx)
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

#[cfg(test)]
mod tests {
    use super::{FolderSettings, Versions};
    use std::fs;

    #[test]
    fn version_filter_counts_only_matching_paths_and_resets_page() {
        let root = tempfile::tempdir().unwrap();
        let slot = root
            .path()
            .join(".twindesk-recovery")
            .join("b95df893-6fa3-4d44-b527-4f81ff9407cb");
        fs::create_dir_all(slot.join("Docs")).unwrap();
        fs::write(slot.join("Docs/汇总.txt"), b"1234").unwrap();
        fs::write(slot.join("Docs/copy.txt"), b"1").unwrap();
        fs::write(slot.join("other.txt"), b"123456").unwrap();
        let mut grant = FolderSettings::default();
        grant.select("peer", true, root.path().into()).unwrap();
        let mut state = Versions {
            page: 8,
            ..Versions::from_items(grant.versions().unwrap())
        };
        state.filter("docs/".into(), true);
        assert_eq!((state.page, state.hits.len(), state.bytes), (0, 2, 5));
        assert_eq!(state.items[state.hits[0]].version.path, "Docs/汇总.txt");
        state.filter("unknown".into(), false);
        assert!(state.hits.is_empty() && state.bytes == 0);
    }

    #[test]
    fn version_cleanup_is_a_bounded_preview_of_filtered_older_versions() {
        use std::time::{Duration, UNIX_EPOCH};
        let root = tempfile::tempdir().unwrap();
        for i in 0..3 {
            let slot = root
                .path()
                .join(".twindesk-recovery")
                .join(format!("b95df893-6fa3-4d44-b527-4f81ff9407c{i}"));
            fs::create_dir_all(&slot).unwrap();
            fs::write(slot.join("report"), vec![0; i + 1]).unwrap();
            let other = root
                .path()
                .join(".twindesk-recovery")
                .join(format!("b95df893-6fa3-4d44-b527-4f81ff9407d{i}"));
            fs::create_dir_all(&other).unwrap();
            fs::write(other.join("other"), b"other").unwrap();
        }
        let mut grant = FolderSettings::default();
        grant.select("peer", true, root.path().into()).unwrap();
        let mut versions = grant.versions().unwrap();
        for (i, v) in versions.iter_mut().enumerate() {
            v.archived = UNIX_EPOCH + Duration::from_secs(100 - i as u64);
        }
        let old = versions
            .iter()
            .rev()
            .find(|v| v.path == "report")
            .unwrap()
            .clone();
        versions.extend(std::iter::repeat_n(old, super::PRUNE_LIMIT));
        let mut state = Versions::from_items(versions);
        state.filter("report".into(), true);
        assert!(state.selection().is_empty());
        state.preview_cleanup();
        let selected = state.selection();
        assert_eq!(selected.len(), super::PRUNE_LIMIT);
        assert!(
            selected
                .iter()
                .all(|(old, keep)| old.path == "report" && old.older_than(keep))
        );
        assert_eq!(
            state.bytes,
            selected.iter().map(|(v, _)| v.bytes).sum::<u64>()
        );
        state.filter(state.query.clone(), true);
        assert!(state.selection().is_empty());
        assert_eq!(grant.versions().unwrap().len(), 6);
    }
}
