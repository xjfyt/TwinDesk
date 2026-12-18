//! Only a local gesture can create a target. The file worker owns the grant
//! and publishes verified local paths; never infer completion by scanning a
//! directory, parsing progress text or trusting names from the remote offer.
use super::{Desktop, Mode, View, platform, row};
use gpui_kit::{
    component::{Disableable, button::Button},
    *,
};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use twindesk_runtime::Action;

// A receipt can cover many files. The receiving worker already cancels
// idle transfers after 120 seconds. Keep checking the foreground grant
// while an active large transfer needs longer.
const TIMEOUT: Duration = Duration::from_secs(15 * 60);
const CHANGED: &str = "前台应用、剪贴板或连接已改变，未自动粘贴";

#[derive(PartialEq, Clone, Copy)]
pub(super) struct Target {
    pub pid: u32,
    #[cfg(windows)]
    pub hwnd: usize,
    pub sequence: u64,
}

pub(super) struct Pending {
    started: Instant,
    session: u64,
    directory: PathBuf,
}

fn allowed(view: &View, session: u64) -> bool {
    let p = &view.settings;
    view.session == session
        && view.peer.is_some()
        && view.mode == Mode::Home
        && !view.alternate_input
        && p.clipboard
        && p.receive_clip
        && p.receive_files
        && p.file_shortcuts
}

fn destination(directory: &Path) -> io::Result<PathBuf> {
    if !directory.is_absolute() {
        return Err(io::Error::other("未设置接收文件夹"));
    }
    fs::create_dir_all(directory)?;
    let meta = directory.symlink_metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(io::Error::other("接收目录不能是重解析点"));
        }
    }
    if !meta.is_dir() {
        return Err(io::Error::other("接收文件夹不可用"));
    }
    let dir = tempfile::Builder::new()
        .prefix("TwinDesk-")
        .rand_bytes(18)
        .tempdir_in(directory)?;
    let path = dir.path().canonicalize()?;
    let _ = dir.keep();
    Ok(path)
}

fn valid_receipt(root: &Path, count: usize, paths: &[PathBuf]) -> bool {
    let mut known = HashSet::new();
    count > 0
        && paths.len() == count
        && paths.iter().all(|path| {
            path.strip_prefix(root).is_ok_and(|rel| {
                rel.file_name().is_some()
                    && rel
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)))
            }) && known.insert(path)
                && path.symlink_metadata().is_ok_and(|m| m.is_file())
                && path.canonicalize().as_ref().ok() == Some(path)
        })
}

impl Desktop {
    pub(super) fn app_paste_row(&self, body: Div, cx: &mut Context<Self>) -> Div {
        let en = self.state.settings.language == 1;
        let Some((token, _)) = &self.state.paste else {
            return body;
        };
        let token = token.clone();
        let session = self.state.session;
        let label = match (en, self.state.settings.file_shortcuts) {
            (true, true) => {
                "Switch to your target app within 3 seconds. Files will replace the clipboard."
            }
            (true, false) => "Enable custom file shortcuts in File sharing first.",
            (false, true) => "点击后请在 3 秒内切到目标应用，文件将替换剪贴板内容。",
            (false, false) => "请先在「文件共享」中开启自定义文件快捷键。",
        };
        body.child(
            row(label).child(
                Button::new("paste-into-app")
                    .label(if en {
                        "Paste into app…"
                    } else {
                        "粘贴到应用…"
                    })
                    .disabled(!allowed(&self.state, session) || self.integration.paste.is_some())
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if !allowed(&app.runtime.snapshot(), session) {
                            return;
                        }
                        let token = token.clone();
                        app.message = "请在 3 秒内切到需要粘贴文件的应用".into();
                        cx.notify();
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(Duration::from_secs(3)).await;
                            let _ = this.update(cx, |app, cx| {
                                if app.state.session == session {
                                    app.paste_into_app(token, cx);
                                }
                            });
                        })
                        .detach();
                    })),
            ),
        )
    }

    pub(crate) fn paste_into_app(&mut self, token: String, cx: &mut Context<Self>) {
        let session = self.state.session;
        let view = self.runtime.snapshot();
        if !allowed(&self.state, session)
            || !allowed(&view, session)
            || self.integration.paste.is_some()
        {
            return;
        }
        let Some((_, count)) = view.paste.filter(|(id, _)| id == &token) else {
            self.message = "粘贴请求已过期，请重新复制".into();
            cx.notify();
            return;
        };
        let Some(target) = platform::target() else {
            self.message = "未找到可粘贴的前台应用，请切到目标窗口后重试".into();
            cx.notify();
            return;
        };
        let directory = view.settings.directory.clone();
        let task = cx.background_executor().spawn(async move {
            let root = destination(&directory);
            (root, directory)
        });
        let started = Instant::now();
        cx.spawn(async move |this, cx| {
            let (root, directory) = task.await;
            let (tx, rx) = flume::bounded(1);
            let Ok(root) = root else {
                let _ = this.update(cx, |app, cx| {
                    app.message = "无法为粘贴新建接收文件夹".into();
                    cx.notify();
                });
                return;
            };
            let submitted = this.update(cx, |app, cx| {
                let current = app.runtime.snapshot();
                if !allowed(&current, session)
                    || current.settings.directory != directory
                    || current.paste.as_ref().map(|p| &p.0) != Some(&token)
                    || platform::target() != Some(target)
                    || app.state.session != session
                    || app.integration.paste.is_some()
                    || started.elapsed() >= TIMEOUT
                {
                    app.message = CHANGED.into();
                    cx.notify();
                    return false;
                }
                app.action(Action::PasteIntoApp(token, root.clone(), tx), cx);
                if !app.message.is_empty() {
                    return false;
                }
                app.integration.paste = Some(Pending {
                    started,
                    session,
                    directory,
                });
                true
            });
            if !matches!(submitted, Ok(true)) {
                let _ = fs::remove_dir(root);
                return;
            }
            let mut target_unchanged = true;
            let paths = loop {
                if started.elapsed() >= TIMEOUT {
                    break None;
                }
                tokio::select! {
                    result = rx.recv_async() => break result.ok(),
                    _ = cx.background_executor().timer(Duration::from_millis(400)) => {
                        // Even if focus returns before the transfer completes,
                        // a task switch revokes this one-shot automatic paste.
                        target_unchanged &= platform::target() == Some(target);
                    }
                }
            };
            // Let the user release the shortcut before issuing ordinary paste.
            let remaining = Duration::from_millis(300).saturating_sub(started.elapsed());
            cx.background_executor().timer(remaining).await;
            let paths = cx
                .background_executor()
                .spawn(async move {
                    let valid = paths.filter(|paths| valid_receipt(&root, count, paths));
                    if valid.is_none() {
                        let _ = fs::remove_dir(&root);
                    }
                    valid
                })
                .await;
            for attempt in 0..=4 {
                let retry = this.update(cx, |app, cx| {
                    let Some(paste) = app
                        .integration
                        .paste
                        .as_ref()
                        .filter(|p| p.started == started)
                    else {
                        return false;
                    };
                    let view = app.runtime.snapshot();
                    if !target_unchanged
                        || !allowed(&view, paste.session)
                        || paste.directory != view.settings.directory
                        || platform::target() != Some(target)
                    {
                        app.message = CHANGED.into();
                    } else if let Some(paths) = &paths
                        && started.elapsed() < TIMEOUT
                    {
                        match platform::paste(target, paths.clone()) {
                            // Only retry before publication. Never repeat a
                            // synthetic paste, even when a key event failed.
                            Err("无法写入系统剪贴板")
                                if attempt < 4 && platform::target() == Some(target) =>
                            {
                                return true;
                            }
                            Err(e) => app.message = e.into(),
                            Ok(()) => {}
                        }
                    } else {
                        app.message =
                            "未及时确认全部文件，已停止自动粘贴。请检查接收文件夹。".into();
                    }
                    app.integration.paste = None;
                    cx.notify();
                    false
                });
                if !matches!(retry, Ok(true)) {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(125))
                    .await;
            }
        })
        .detach();
    }

    pub(super) fn check_paste(&mut self, _: &mut Context<Self>) {
        self.integration.paste.take_if(|p| {
            !allowed(&self.state, p.session) || self.state.settings.directory != p.directory
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{destination, valid_receipt};
    use std::{fs, path::MAIN_SEPARATOR_STR};

    #[test]
    fn require_distinct_confirmed_paths_under_this_grants_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let directory = tmp.path().join("Receive");
        let root = destination(&directory).unwrap();
        let other = destination(&directory).unwrap();
        let first = root.join("first.txt");
        let second = root.join("sub").join("second.txt");
        fs::create_dir(root.join("sub")).unwrap();
        fs::write(&first, "a").unwrap();
        fs::write(&second, "b").unwrap();
        fs::write(other.join("third.txt"), "c").unwrap();
        assert!(!valid_receipt(&root, 1, &[other.join("third.txt")]));
        // PathBuf::join resolves `..` under Windows verbatim roots. Keep the
        // raw components so the validator sees the same input on both OSes.
        let mut traversal = root.join("sub").into_os_string();
        traversal.push(MAIN_SEPARATOR_STR);
        traversal.push("..");
        traversal.push(MAIN_SEPARATOR_STR);
        traversal.push("first.txt");
        assert!(!valid_receipt(&root, 1, &[traversal.into()]));
        assert!(!valid_receipt(&root, 2, std::slice::from_ref(&first)));
        assert!(!valid_receipt(&root, 2, &[first.clone(), first.clone()]));
        assert!(valid_receipt(&root, 2, &[first, second]));
    }
}
