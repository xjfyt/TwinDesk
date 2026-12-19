//! Desktop release checks, verified downloads and explicit Windows installer handoff.
#[cfg(windows)]
mod install;
#[cfg(windows)]
pub(crate) mod probe;
mod release;
mod transfer;

use super::{
    Desktop,
    i18n::tr,
    view::{card, row},
};
use gpui_kit::{
    component::{
        Disableable, Sizable, StyledExt,
        button::{Button, ButtonVariants},
    },
    *,
};
use release::{Catalog, Package};
use std::{path::PathBuf, time::Duration};
use tokio::sync::oneshot;
use twindesk_runtime::transfer_size;

const RELEASES: &str = "https://github.com/xjfyt/TwinDesk/releases";
const CURRENT: &str = match option_env!("TWINDESK_BUILD_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};
const INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone)]
enum Job {
    Check { automatic: bool },
    Download(Package),
}

enum Outcome {
    Checked(Catalog),
    Downloaded((PathBuf, String)),
}

enum Event {
    Progress(u64),
    Finished(Result<Outcome>),
}

struct Running {
    job: Job,
    stop: Option<oneshot::Sender<()>>,
    done: oneshot::Receiver<()>,
    bytes: u64,
}

impl Running {
    fn cancel(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

#[derive(Default)]
pub(super) struct Updates {
    schedule: Option<Task<()>>,
    running: Option<Running>,
    catalog: Option<Catalog>,
    // Keep the version bound to the verified bytes even after a catalog
    // refresh or a manual download of a previous release.
    downloaded: Option<(PathBuf, String, release::Version)>,
    installing: bool,
    background_download: bool,
    message: Option<(&'static str, Option<Job>)>,
    stopping: bool,
}

impl Updates {
    pub(super) fn new(cx: &mut Context<Desktop>) -> Self {
        // The first snapshot may precede preference loading. Observe confirmed
        // settings, including changes made while this page isn't visible.
        cx.observe_self(Desktop::sync_update_schedule).detach();
        cx.spawn(async move |this, cx| {
            let _ = this.update(cx, Desktop::sync_update_schedule);
        })
        .detach();
        cx.on_app_quit(|app, _| {
            app.updates.stopping = true;
            app.updates.schedule = None;
            let running = app.updates.running.take();
            async move {
                if let Some(mut running) = running {
                    running.cancel();
                    let _ = running.done.await;
                }
            }
        })
        .detach();
        Self::default()
    }

    fn finish(&mut self, result: Result<Outcome>) {
        let Some(task) = self.running.take() else {
            return;
        };
        match result {
            Ok(Outcome::Checked(catalog)) => self.catalog = Some(catalog),
            Ok(Outcome::Downloaded((path, hash))) => {
                if let Job::Download(package) = task.job {
                    self.downloaded = Some((path, hash, package.version));
                }
            }
            Err(transfer::CANCELLED) => self.message = Some((transfer::CANCELLED, None)),
            Err(message) => self.message = Some((message, Some(task.job))),
        }
    }
}

impl Desktop {
    fn sync_update_schedule(&mut self, cx: &mut Context<Self>) {
        if self.updates.background_download
            && (!self.state.settings.auto_download || !self.state.settings.auto_update)
            && let Some(task) = &mut self.updates.running
        {
            task.cancel();
        }
        let enabled =
            !self.updates.stopping && self.state.port != 0 && self.state.settings.auto_update;
        if enabled == self.updates.schedule.is_some() {
            return;
        }
        if !enabled {
            self.updates.schedule = None;
            if let Some(task) = &mut self.updates.running
                && matches!(task.job, Job::Check { automatic: true })
            {
                task.cancel();
            }
            return;
        }
        self.updates.schedule = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(INTERVAL).await;
                if this
                    .update(cx, |app, cx| {
                        app.start_update(Job::Check { automatic: true }, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        self.start_update(Job::Check { automatic: true }, cx);
    }

    fn start_update(&mut self, job: Job, cx: &mut Context<Self>) {
        if self.updates.stopping || self.updates.installing || self.updates.running.is_some() {
            return;
        }
        if matches!(job, Job::Check { .. }) {
            self.updates.catalog = None;
        } else {
            // A failed replacement download must not leave an older package
            // wired to the install button.
            self.updates.downloaded = None;
        }
        self.updates.message = None;
        self.updates.background_download = false;
        let (stop, cancel) = oneshot::channel();
        let (finished, done) = oneshot::channel();
        // At most one progress event in flight, leaving a slot for completion.
        let (tx, rx) = flume::bounded(2);
        let work = job.clone();
        let worker = std::thread::Builder::new()
            .name("TwinDesk update".into())
            .spawn(move || {
                let result = transfer::run(work, cancel, &tx);
                let _ = tx.try_send(Event::Finished(result));
                let _ = finished.send(());
            });
        if worker.is_err() {
            self.updates.message = Some(("无法启动更新任务，请重试", Some(job)));
            cx.notify();
            return;
        }
        self.updates.running = Some(Running {
            job,
            stop: Some(stop),
            done,
            bytes: 0,
        });
        cx.spawn(async move |this, cx| {
            loop {
                let event = rx
                    .recv_async()
                    .await
                    .unwrap_or(Event::Finished(Err("更新任务中断，请重试")));
                let finished = matches!(event, Event::Finished(_));
                if this
                    .update(cx, |app, cx| {
                        match event {
                            Event::Progress(bytes) => {
                                if let Some(task) = &mut app.updates.running {
                                    task.bytes = bytes;
                                }
                            }
                            Event::Finished(result) => {
                                let download = app.updates.running.as_ref().is_some_and(|task| {
                                    matches!(task.job, Job::Check { automatic: true })
                                        && task.stop.is_some()
                                }) && app.state.settings.auto_download
                                    && app.state.settings.auto_update
                                    && !app.updates.stopping;
                                app.updates.finish(result);
                                if download
                                    && let Some(package) = app
                                        .updates
                                        .catalog
                                        .as_ref()
                                        .and_then(|list| list.update.clone())
                                {
                                    app.start_update(Job::Download(package), cx);
                                    app.updates.background_download = app.updates.running.is_some();
                                }
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                    || finished
                {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn updates(&self, dark: bool, _window: &mut Window, cx: &mut Context<Self>) -> Div {
        let updates = &self.updates;
        let english = self.state.settings.language == 1;
        let busy = updates.running.is_some() || updates.installing;
        let hint = |label: &'static str| {
            div()
                .text_size(px(12.))
                .text_color(rgb(if dark { 0xb5b5ba } else { 0x606069 }))
                .child(tr(label))
        };
        let channel = if release::Version::parse(CURRENT).is_some_and(release::Version::stable) {
            "仅接收正式版更新"
        } else {
            "接收 Beta 和正式版更新"
        };
        let mut versions = card(dark)
            .child(
                row(format!("TwinDesk {CURRENT}")).child(
                    Button::new("check-beta")
                        .small()
                        .label(tr("检查更新"))
                        .disabled(busy)
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.start_update(Job::Check { automatic: false }, cx)
                        })),
                ),
            )
            .child(hint(channel))
            .child(self.toggle("启动时和每 12 小时检查更新", flag!(auto_update), cx));
        if self.state.settings.auto_update {
            versions = versions.child(self.toggle(
                "自动下载并校验新版，安装前询问",
                flag!(auto_download),
                cx,
            ));
        }
        if let Some(list) = &updates.catalog {
            let description = match (list.newer, list.update.is_some()) {
                (false, _) if english => format!("Up to date · Latest {}", list.latest),
                (true, false) if english => {
                    format!("No compatible package or checksums for {}", list.latest)
                }
                (true, true) if english => format!("Version {} is available", list.latest),
                (false, _) => format!("已是最新版本 · 最新发布 {}", list.latest),
                (true, false) => format!("新版本 {} 暂无适用安装包或校验清单", list.latest),
                (true, true) => format!("发现新版本 {}", list.latest),
            };
            let mut latest = row(description);
            if let Some(package) = list.update.clone() {
                latest = latest.child(
                    Button::new("download-beta")
                        .small()
                        .primary()
                        .label(format!(
                            "{} · {}",
                            tr("后台下载"),
                            transfer_size(package.size)
                        ))
                        .disabled(busy)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.start_update(Job::Download(package.clone()), cx)
                        })),
                );
            }
            versions = versions.child(latest);
            if let Some(package) = list.previous.clone() {
                versions = versions.child(
                    row(format!("{} {}", tr("手动回退至"), package.version)).child(
                        Button::new("download-previous-beta")
                            .small()
                            .label(tr("下载旧版"))
                            .disabled(busy)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.start_update(Job::Download(package.clone()), cx)
                            })),
                    ),
                );
            }
        }
        if let Some(task) = &updates.running {
            let status = match &task.job {
                Job::Check { .. } => "正在检查 GitHub 发布记录…".into(),
                Job::Download(package) => format!(
                    "{} {} · {} / {}",
                    tr("正在下载并核验"),
                    package.version,
                    transfer_size(task.bytes),
                    transfer_size(package.size)
                ),
            };
            versions = versions.child(
                row(status).child(
                    Button::new("cancel-update")
                        .small()
                        .label(if task.stop.is_some() {
                            tr("取消")
                        } else {
                            tr("取消中…")
                        })
                        .disabled(task.stop.is_none())
                        .on_click(cx.listener(|app, _, _, cx| {
                            if let Some(task) = &mut app.updates.running {
                                task.cancel();
                                cx.notify();
                            }
                        })),
                ),
            );
        }
        if let Some((message, retry)) = &updates.message {
            let mut notice = row(*message);
            if let Some(job) = retry {
                let (label, retry) = match job {
                    Job::Check { .. } => {
                        (tr("重试检查").to_owned(), Job::Check { automatic: false })
                    }
                    Job::Download(package) => (
                        format!("{} {}", tr("重试下载"), package.version),
                        job.clone(),
                    ),
                };
                notice = notice.child(Button::new("retry-update").small().label(label).on_click(
                    cx.listener(move |app, _, _, cx| app.start_update(retry.clone(), cx)),
                ));
            }
            versions = versions.child(notice);
        }
        if let Some(download) = &updates.downloaded {
            let path = download.0.clone();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            versions = versions.child(
                row(if english {
                    format!("SHA-256 verified · {name}")
                } else {
                    format!("SHA-256 已通过 · {name}")
                })
                .child(
                    Button::new("reveal-beta")
                        .small()
                        .label(tr("打开下载位置"))
                        .on_click(cx.listener(move |_, _, _, cx| cx.reveal_path(&path))),
                ),
            );
            #[cfg(windows)]
            {
                use install::Gate;
                let gate = self.install_gate(download.2);
                if gate == Gate::LegacyService {
                    versions = versions.child(
                        row("此旧版安装包需要先移除登录服务").child(
                            Button::new("install-service")
                                .small()
                                .label(tr("登录与 UAC"))
                                .on_click(cx.listener(|app, _, _, cx| {
                                    app.page = super::Page::Professional;
                                    cx.notify();
                                })),
                        ),
                    );
                } else if gate == Gate::ServiceBusy {
                    versions = versions.child(row("请等待登录与 UAC 操作完成"));
                } else if gate == Gate::Connected {
                    versions = versions.child(hint(
                        "请先结束活动任务、取回键鼠并关闭手机文件和额外连接，旧版安装包还需断开主连接",
                    ));
                } else {
                    if self.state.peer.is_some() {
                        versions = versions.child(hint(
                            "安装时会暂时断开主连接，两端重新启动后按原设置自动重连。",
                        ));
                    }
                    if gate == Gate::Managed {
                        versions = versions.child(hint(
                            "在安装向导中确认后，向导会暂时停止本机正在运行的登录服务，更新后自动恢复。",
                        ));
                    }
                    versions = versions.child(
                        row("确认来源后启动安装向导").child(
                            Button::new("install-package")
                                .small()
                                .disabled(busy)
                                .label(tr(if updates.installing {
                                    "正在校验…"
                                } else {
                                    "安装并退出"
                                }))
                                .on_click(cx.listener(|app, _, _, cx| app.install_package(cx))),
                        ),
                    );
                }
            }
        }
        let install = if cfg!(windows) {
            "安装向导启动后 TwinDesk 将退出。安装结束时可重新启动。需要回退时请下载上一个版本并安装。"
        } else if cfg!(target_os = "linux") {
            "退出 TwinDesk，将所选版本的 tar.gz 解压到新目录，运行其中的 TwinDesk/TwinDesk。请保留 helpers 子目录。"
        } else {
            "退出 TwinDesk，解压 ZIP 后替换「应用程序」中的旧版本。重开后请在「诊断」检查辅助功能和输入监控。"
        };
        div()
            .v_flex()
            .gap(px(10.))
            .child(versions)
            .child(hint(
                "自动下载默认关闭。安装包保存在下载目录的 TwinDesk 文件夹中，仍需本机确认安装。",
            ))
            .child(tr("安装与回退"))
            .child(
                card(dark).child(
                    row("更多版本和发布说明").child(
                        Button::new("beta-releases")
                            .small()
                            .label(tr("查看 GitHub 发布记录"))
                            .on_click(cx.listener(|_, _, _, cx| cx.open_url(RELEASES))),
                    ),
                ),
            )
            .child(hint(
                "当前安装包未经发行签名和公证。SHA-256 仅核对文件完整性，请确认来源后再安装。",
            ))
            .child(hint(install))
    }
}
