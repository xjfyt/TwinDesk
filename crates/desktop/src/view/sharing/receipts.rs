//! Local, session-bound file receipts. Never infer a path from the persisted
//! transfer log, a remote filename, a guessed directory or matching file sizes.
mod forward;
use super::*;
use std::{
    hash::{BuildHasher, RandomState},
    path::{Path, PathBuf},
};
use twindesk_runtime::View;

#[derive(Default)]
struct Panel {
    expanded: bool,
    checking: Option<u64>,
    staged: Option<u64>,
}

#[derive(Clone, Copy)]
enum Operation {
    Reveal,
    Stage,
}

fn local(v: &View) -> bool {
    v.mode == Mode::Home
        && !v.alternate_input
        && v.presentation_until.is_none()
        && v.code.is_none()
        && !v.professional.busy
}

fn visible(v: &View) -> bool {
    v.peer.is_some() && local(v) && v.settings.receive_files
}

fn receipts(v: &View) -> impl Iterator<Item = &PathBuf> {
    let saved = v.settings.save_history && !v.recent_received.is_empty();
    v.recent_received
        .iter()
        .take(if saved { 12 } else { 0 })
        .chain(v.last_received.iter().filter(move |_| !saved))
        .filter(|path| path.is_absolute() && path.file_name().is_some())
}

fn current(v: &View, epoch: u64, path: &Path) -> bool {
    v.session == epoch && visible(v) && receipts(v).any(|p| p == path)
}

// Never reveal a substituted link or turn a file receipt into a recursive
// folder send. This check runs only on demand, outside GPUI's render loop.
fn available(path: &Path) -> bool {
    let Ok(meta) = path.symlink_metadata() else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    meta.is_file() && path.canonicalize().is_ok_and(|p| p == path)
}

// The element id follows the receipt, not its row number. Do not put raw
// directory names into UI identifiers, accessibility labels or diagnostics.
fn key(epoch: u64, path: &Path) -> u64 {
    static KEYS: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    KEYS.hash_one((epoch, path))
}

impl Desktop {
    pub(super) fn shelf_path_switch(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Option<Div>, bool) {
        if self.shelf.is_empty() || !local(&self.state) {
            return (None, false);
        }
        // A changed shelf must not reveal a newly added path just because
        // the user inspected the previous selection.
        static KEYS: LazyLock<RandomState> = LazyLock::new(RandomState::new);
        let id = KEYS.hash_one((self.state.session, &self.shelf));
        let paths = window.use_keyed_state(("shelf-paths", id), cx, |_, _| false);
        let show = *paths.read(cx);
        let control = div().h_flex().pb(px(6.)).child(
            button(
                "toggle-shelf-paths",
                if show {
                    "隐藏完整路径"
                } else {
                    "显示完整路径"
                },
            )
            .ghost()
            .on_click(move |_, _, cx| {
                paths.update(cx, |flag, cx| {
                    *flag = !*flag;
                    cx.notify();
                });
            }),
        );
        (Some(control), show)
    }

    fn receipt_action(
        &mut self,
        path: &Path,
        epoch: u64,
        panel: &Entity<Panel>,
        action: Operation,
        cx: &mut Context<Self>,
    ) {
        if self.saving
            || panel.read(cx).checking.is_some()
            || self.page != Page::Files
            || !current(&self.state, epoch, path)
            || !current(&self.runtime.snapshot(), epoch, path)
        {
            return;
        }
        panel.update(cx, |p, cx| {
            p.staged = None;
            p.checking = Some(key(epoch, path));
            cx.notify();
        });
        let panel = panel.downgrade();
        let path = path.to_owned();
        let task = cx.background_executor().spawn(async move {
            let ok = available(&path);
            (path, ok)
        });
        cx.spawn(async move |this, cx| {
            let (path, ok) = task.await;
            let _ = this.update(cx, |app, cx| {
                if panel
                    .update(cx, |p, cx| {
                        p.checking = None;
                        cx.notify();
                    })
                    .is_err()
                    || app.page != Page::Files
                    || app.saving
                    || !current(&app.state, epoch, &path)
                    || !current(&app.runtime.snapshot(), epoch, &path)
                {
                    return;
                }
                app.message.clear();
                if !ok {
                    app.message = "接收的文件已移动或无法访问，请在本机核对。".into();
                } else {
                    match action {
                        Operation::Reveal => cx.reveal_path(&path),
                        Operation::Stage => {
                            let id = key(epoch, &path);
                            app.add_shelf(vec![path], cx);
                            if app.message.is_empty() {
                                let _ = panel.update(cx, |p, cx| {
                                    p.staged = Some(id);
                                    cx.notify();
                                });
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn receipts(
        &self,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let v = &self.state;
        if !visible(v) {
            return None;
        }
        let count = receipts(v).count();
        if count == 0 {
            return None;
        }
        let epoch = v.session;
        let panel = window.use_keyed_state(("received", epoch), cx, |_, _| Panel::default());
        let expanded = panel.read(cx).expanded;
        let checking = panel.read(cx).checking;
        let mut title = line().child(div().flex_1().min_w_0().child(format!(
            "{} · {} · {count}",
            tr("主设备"),
            tr("本次最近接收")
        )));
        if count > 1 {
            let more = panel.clone();
            title = title.child(
                button(
                    "expand-received",
                    if expanded { "收起" } else { "查看全部" },
                )
                .ghost()
                .on_click(move |_, _, cx| {
                    more.update(cx, |p, cx| {
                        p.expanded = !p.expanded;
                        cx.notify();
                    });
                }),
            );
        }
        let mut body = div().v_flex().child(title);
        for path in receipts(v).take(if expanded { count } else { 1 }) {
            let id = key(epoch, path);
            let name =
                twindesk_session::display_name(&path.file_name()?.to_string_lossy(), tr("文件"));
            let staged = self.shelf.contains(path);
            let mut row = line()
                .gap(px(6.))
                .child(div().flex_1().min_w_0().truncate().child(name));
            for (op, label, kind, disabled) in [
                (Operation::Reveal, "在文件夹中显示", "reveal-receipt", false),
                (
                    Operation::Stage,
                    if staged {
                        "已在暂存架"
                    } else {
                        "加入文件暂存架"
                    },
                    "stage-receipt",
                    staged,
                ),
            ] {
                let panel = panel.clone();
                let path = path.clone();
                row = row.child(
                    button((kind, id), label)
                        .disabled(disabled || self.saving || checking.is_some())
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.receipt_action(&path, epoch, &panel, op, cx)
                        })),
                );
            }
            body = body
                .child(row)
                .when(checking == Some(id), |el| {
                    el.child(hint(dark, "正在检查本机文件…").pb(px(6.)))
                })
                .when(staged && panel.read(cx).staged == Some(id), |el| {
                    el.child(hint(dark, "已放入本机暂存架，尚未发送").pb(px(6.)))
                });
        }
        Some(body)
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, Mode, View, available, current, key, local, receipts};
    use std::{fs, time::Instant};

    #[test]
    fn cleared_or_superseded_receipts_cannot_open_or_stage_local_files() {
        let mut v = View {
            session: 17,
            peer: Some("first".into()),
            ..View::default()
        };
        let p = Arc::make_mut(&mut v.settings);
        p.receive_files = true;
        p.save_history = true;
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("a/photo.jpg");
        let second = dir.path().join("b/photo.jpg");
        v.last_received = Some(second.clone());
        v.recent_received = Arc::new([second.clone(), first.clone()].into());
        assert_eq!(receipts(&v).count(), 2);
        assert!(current(&v, 17, &first));
        assert_ne!(key(17, &first), key(17, &second));
        assert!(!current(&v, 18, &first));
        assert!(!current(&v, 17, &dir.path().join("photo.jpg")));
        v.presentation_until = Some(Instant::now());
        assert!(!local(&v));
        assert!(!current(&v, 17, &first));
        v.presentation_until = None;
        v.mode = Mode::Driven;
        assert!(!current(&v, 17, &first));
        v.mode = Mode::Home;
        v.alternate_input = true;
        assert!(!current(&v, 17, &first));
        v.alternate_input = false;
        Arc::make_mut(&mut v.settings).receive_files = false;
        assert!(!current(&v, 17, &second));
        let p = Arc::make_mut(&mut v.settings);
        p.receive_files = true;
        p.save_history = false;
        assert!(current(&v, 17, &second));
        assert!(!current(&v, 17, &first));
        v.last_received = None;
        assert!(!current(&v, 17, &second));
        v.peer = None;
        assert!(!current(&v, 17, &first));
    }

    #[test]
    fn missing_files_and_replaced_directories_are_never_staged() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let item = root.join("sample");
        assert!(!available(&item));
        fs::write(&item, b"sample").unwrap();
        assert!(available(&item));
        fs::remove_file(&item).unwrap();
        fs::create_dir(&item).unwrap();
        assert!(!available(&item));
        #[cfg(unix)]
        {
            let file = item.join("file");
            fs::write(&file, b"sample").unwrap();
            let link = root.join("link");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert!(!available(&link));
            let redirect = root.join("redirect");
            std::os::unix::fs::symlink(&item, &redirect).unwrap();
            assert!(!available(&redirect.join("file")));
        }
    }
}
