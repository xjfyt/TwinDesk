mod deck;
mod preview;
mod tablet;
use super::*;
pub(super) use tablet::local as tablet_local;
use twindesk_runtime::{
    InputAction,
    media::{Action as Media, AudioCodec, DisplayStatus, Frame, Kind, Notice, Quality, View},
};

#[derive(Clone, Copy)]
struct Language(bool);

impl Language {
    fn text(self, zh: &'static str, en: &'static str) -> &'static str {
        if self.0 { en } else { zh }
    }

    fn kind(self, kind: Kind) -> &'static str {
        match kind {
            Kind::Screen => self.text("屏幕", "Screen"),
            Kind::Window => self.text("单个窗口", "Window"),
            Kind::Camera => self.text("摄像头", "Camera"),
            Kind::Extend => self.text("扩展显示器", "Extended display"),
            Kind::Sound => self.text("系统声音", "System audio"),
            Kind::Mic => self.text("麦克风", "Microphone"),
        }
    }

    fn waiting_for_frame(self) -> &'static str {
        self.text(
            "等待首帧。若一直没有画面，请在发送端检查屏幕录制或摄像头权限。",
            "Waiting for video. If no picture appears, check screen recording or camera permissions on the sender.",
        )
    }

    fn display_status(self, status: Option<DisplayStatus>) -> &'static str {
        match status {
            None => self.text("先检测本机驱动。已安装 VddSwitch 的设备可直接使用其虚拟屏。", "Check the local driver. An existing VddSwitch display can be used directly."),
            Some(DisplayStatus::Missing) => self.text("未找到 MttVDD。安装会添加持久显示设备，停止共享后仍保留。需要管理员确认。", "MttVDD not found. Installation requires administrator approval and adds a persistent display that remains after sharing stops."),
            Some(DisplayStatus::Active) => self.text("已就绪。连接后刷新列表，选择带 MttVDD 标记的屏幕共享。停止共享后保留该屏幕。", "Ready. Connect and refresh the list to share a display marked MttVDD. The display remains after sharing stops."),
            Some(DisplayStatus::Inactive) => self.text("驱动已启动，但没有独立屏幕。请在 Windows 显示设置中选择扩展模式，再刷新。", "The driver is running without an independent display. Select Extend in Windows display settings, then refresh."),
            Some(DisplayStatus::Disabled) => self.text("驱动已停用。若由 VddSwitch 管理，请在该应用选择「开启虚拟屏」以保持开启，然后刷新。", "The driver is disabled. If managed by VddSwitch, choose its always-on mode, then refresh."),
            Some(DisplayStatus::Restart) => self.text("Windows 需要重启才能启用驱动。重启后请重新检测。", "Windows requires a restart to activate the driver. Check again after restarting."),
            Some(DisplayStatus::Multiple) => self.text("检测到多个 MttVDD 设备。请按显示器名称选择已有屏幕，不要重复安装。", "Several MttVDD adapters found. Select an existing display by name."),
            Some(DisplayStatus::Problem) => self.text("MttVDD 未正常启动。请在 Windows 设备管理器中查看设备状态。", "MttVDD failed to start. Check its status in Windows Device Manager."),
            Some(DisplayStatus::Unknown) => self.text("无法确认驱动状态。请稍后重新检测，或使用已有屏幕。", "Driver status unavailable. Retry later or use an existing display."),
        }
    }
}

#[derive(Default)]
struct DisplayCheck {
    offline: Option<DisplayStatus>,
    checking: bool,
    opened: bool,
}

fn can_install(state: &twindesk_runtime::View) -> bool {
    state.mode == Mode::Home
        && !state.alternate_input
        && (state.peer.is_none() || state.media.ready)
        && !state.media.listing
        && !state.media.active
        && state.media.streams.is_empty()
}

// Keep one texture per viewer and release it explicitly on replacement,
// page switches and close. Playing a long stream must not grow the atlas.
struct Texture(std::sync::Weak<Frame>, Arc<RenderImage>);

fn picture(view: &View, lang: Language, window: &mut Window, cx: &mut App) -> Div {
    let panel = div().size_full().overflow_hidden().bg(rgb(0x101012));
    let Some(frame) = &view.frame else {
        return panel
            .flex()
            .items_center()
            .justify_center()
            .p(px(18.))
            .text_color(rgb(0xf0f1f3))
            .child(lang.waiting_for_frame());
    };
    frame_picture(panel, frame, "media-texture", window, cx)
}

fn frame_picture(
    panel: Div,
    frame: &Arc<Frame>,
    key: &'static str,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let texture = window.use_keyed_state(key, cx, |_, cx| {
        cx.on_release(|state: &mut Option<Texture>, cx| {
            if let Some(Texture(_, previous)) = state.take() {
                cx.drop_image(previous, None);
            }
        })
        .detach();
        None::<Texture>
    });
    let image = texture.update(cx, |state, _| {
        let key = Arc::downgrade(frame);
        if let Some(Texture(old, image)) = state.as_ref()
            && old.ptr_eq(&key)
        {
            return image.clone();
        }
        let image = Arc::new(RenderImage::new([frame.as_ref().clone()]));
        if let Some(Texture(_, previous)) = state.replace(Texture(key, image.clone())) {
            let _ = window.drop_image(previous);
        }
        image
    });
    panel.child(img(image).size_full().object_fit(ObjectFit::Contain))
}

struct Viewer {
    desktop: WeakEntity<Desktop>,
    session: u64,
    id: String,
}
struct ViewerHandle(AnyWindowHandle);
impl Global for ViewerHandle {}

impl Viewer {
    fn open(id: String, cx: &mut Context<Desktop>) {
        if let Some(handle) = cx.try_global::<ViewerHandle>().map(|h| h.0)
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        let desktop = cx.entity();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(960.), px(540.)), cx)),
            window_min_size: Some(size(px(360.), px(240.))),
            titlebar: Some(TitlebarOptions {
                title: Some("TwinDesk".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            #[cfg(windows)]
            crate::taskbar::set_icons(window);
            cx.set_global(ViewerHandle(window.window_handle()));
            cx.new(|cx| {
                cx.observe_in(
                    &desktop,
                    window,
                    |viewer: &mut Viewer, desktop, window, cx| {
                        if viewer.live(desktop.read(cx)) {
                            cx.notify();
                        } else {
                            window.remove_window();
                        }
                    },
                )
                .detach();
                cx.observe_release_in(&desktop, window, |_, _, window, _| window.remove_window())
                    .detach();
                Viewer {
                    desktop: desktop.downgrade(),
                    session: desktop.read(cx).state.session,
                    id,
                }
            })
        })
        .detach_and_log_err(cx);
    }

    fn live(&self, app: &Desktop) -> bool {
        self.session == app.state.session
            && app
                .state
                .media
                .streams
                .iter()
                .any(|s| s.id == self.id && !s.sending && !s.kind.audio() && s.live)
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(desktop) = self.desktop.upgrade() else {
            return div();
        };
        let app = desktop.read(cx);
        if !self.live(app) {
            return div();
        }
        let media = app.state.media.clone();
        let lang = Language(app.state.settings.language == 1);
        let mut controls = line().px(px(12.)).child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(app.state.peer.clone().unwrap_or_default()),
        );
        if window.viewport_size().width >= px(620.)
            && let Some(frame) = &media.frame
            && let Some(stats) = media
                .streams
                .iter()
                .find(|s| s.id == self.id)
                .and_then(|s| s.playback)
        {
            let (w, h) = frame.buffer().dimensions();
            controls = controls.child(
                div()
                    .text_size(px(12.))
                    .opacity(0.8)
                    .child(format!("{w} × {h} · {} fps", stats.fps)),
            );
        }
        if app.state.mode == Mode::Driving {
            controls = controls.child(lang.text("正在控制对方", "Controlling peer"));
        } else if app.state.mode == Mode::Home
            && app.state.controls.can_take
            && media.frame.is_some()
            && media
                .streams
                .iter()
                .any(|s| s.id == self.id && s.kind != Kind::Camera)
        {
            controls = controls.child(
                button("viewer-control", lang.text("键鼠控制", "Take control")).on_click(
                    cx.listener(|viewer, _, _, cx| {
                        let _ = viewer.desktop.update(cx, |app, cx| {
                            if viewer.live(app)
                                && app.state.mode == Mode::Home
                                && app.state.controls.can_take
                                && app.state.media.frame.is_some()
                            {
                                app.action(Action::Input(InputAction::Take), cx);
                            }
                        });
                    }),
                ),
            );
        }
        controls = controls.child(
            button("viewer-stop", lang.text("停止接收", "Stop viewing")).on_click(cx.listener(
                |viewer, _, _, cx| {
                    let _ = viewer.desktop.update(cx, |app, cx| {
                        if viewer.live(app) {
                            app.action(Action::Media(Media::Stop(viewer.id.clone())), cx);
                        }
                    });
                },
            )),
        );
        div().v_flex().size_full().child(controls).child(
            div()
                .flex_1()
                .min_h_0()
                .child(picture(&media, lang, window, cx)),
        )
    }
}

impl Desktop {
    fn display_card(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let lang = Language(state.settings.language == 1);
        let epoch = state.session;
        let check = window.use_keyed_state(("mtt-check", epoch as usize), cx, |_, _| {
            DisplayCheck::default()
        });
        let local = check.read(cx);
        let status = if state.peer.is_some() {
            state.media.display_status
        } else {
            local.offline
        };
        let busy = local.checking || state.media.listing;
        let mut panel = card(dark);
        let mut row = line().child(literal_details(
            dark,
            lang.text("虚拟显示驱动 · MttVDD", "Virtual display driver · MttVDD"),
            if busy {
                lang.text("正在检测…", "Checking…")
            } else {
                lang.display_status(status)
            },
        ));
        let result = check.clone();
        row = row.child(
            button("mtt-check", lang.text("检测状态", "Check status"))
                .disabled(busy || state.mode != Mode::Home)
                .on_click(cx.listener(move |app, _, _, cx| {
                    if epoch != app.state.session
                        || app.state.mode != Mode::Home
                        || app.state.media.listing
                        || result.read(cx).checking
                    {
                        return;
                    }
                    result.update(cx, |v, _| v.opened = false);
                    if app.state.peer.is_some() {
                        app.action(Action::Media(Media::Refresh), cx);
                        return;
                    }
                    result.update(cx, |v, _| v.checking = true);
                    cx.notify();
                    let weak = result.downgrade();
                    cx.spawn(async move |app, cx| {
                        let status = cx
                            .background_executor()
                            .spawn(async { twindesk_runtime::media::display_status() })
                            .await;
                        let _ = weak.update(cx, |v, _| {
                            v.offline = Some(status);
                            v.checking = false;
                        });
                        let _ = app.update(cx, |_, cx| cx.notify());
                    })
                    .detach();
                })),
        );
        if status == Some(DisplayStatus::Missing) && !busy && !local.opened {
            if crate::display_setup::available() {
                let feedback = check.clone();
                row = row.child(
                    button("mtt-install", lang.text("安装驱动", "Install driver"))
                        .disabled(!can_install(state))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            let now = app.runtime.snapshot();
                            let observed = if now.peer.is_some() {
                                now.media.display_status
                            } else {
                                feedback.read(cx).offline
                            };
                            if epoch != now.session
                                || !can_install(&app.state)
                                || !can_install(&now)
                                || feedback.read(cx).checking
                                || feedback.read(cx).opened
                                || observed != Some(DisplayStatus::Missing)
                            {
                                return;
                            }
                            match crate::display_setup::install() {
                                Ok(()) => feedback.update(cx, |v, _| v.opened = true),
                                Err(err) => {
                                    app.message = if lang.0 {
                                        "Driver setup cancelled or unavailable.".to_owned()
                                    } else {
                                        err
                                    }
                                }
                            }
                            cx.notify();
                        })),
                );
            } else {
                panel = panel.child(literal_hint(
                    dark,
                    lang.text(
                        "未找到驱动安装助手，请使用完整的 Windows 安装包。",
                        "Driver setup helper unavailable. Use the full Windows installer.",
                    ),
                ));
            }
        }
        panel = panel.child(row);
        if local.opened && status == Some(DisplayStatus::Missing) && !busy {
            panel = panel.child(
                literal_hint(
                    dark,
                    lang.text(
                        "已打开安装确认。安装结束后请重新检测状态。",
                        "Setup confirmation opened. Check the driver again after setup finishes.",
                    ),
                )
                .pb(px(10.)),
            );
        }
        panel
    }

    fn media_button(
        &self,
        id: impl Into<ElementId>,
        title: &'static str,
        action: Media,
        cx: &mut Context<Self>,
    ) -> Button {
        let session = self.state.session;
        let stop = matches!(action, Media::Stop(_));
        button(id, title)
            .disabled(!stop && self.state.mode != Mode::Home)
            .on_click(cx.listener(move |app, _, _, cx| {
                if session == app.state.session && (stop || app.state.mode == Mode::Home) {
                    app.action(Action::Media(action.clone()), cx);
                }
            }))
    }

    pub(super) fn media(&self, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let state = &self.state;
        let media = &state.media;
        let lang = Language(state.settings.language == 1);
        let mut body = stack();
        // Keep all three cards on one revision without repeatedly cloning the
        // tablet's transfer and chat state on every preview frame.
        if let Some(worker) = self.file_peer.as_ref().filter(|_| state.tablet_active) {
            let tablet = worker.snapshot();
            body = body
                .children(self.tablet_preview(&tablet, dark, lang, window, cx))
                .children(self.tablet_player(&tablet, dark, lang, cx))
                .children(self.tablet_deck(&tablet, dark, lang, cx));
        }
        if cfg!(windows)
            && (state.peer.is_none() || (media.ready && media.local_helper))
            && media.streams.is_empty()
        {
            body = body.child(self.display_card(dark, window, cx));
        }
        let Some(peer) = &state.peer else {
            return body.child(note(
                lang.text(
                    "请先连接另一台电脑，再选择共享内容。",
                    "Connect to a computer before sharing.",
                ),
                false,
            ));
        };
        if !media.ready {
            return body.child(note(lang.text("等待对方桌面响应。旧版本和登录节点不支持媒体共享。","Waiting for the other desktop. Older versions and login nodes do not support media sharing."),false));
        }
        body = body.child(note(format!("{} · {}",peer,
            if media.active {
                lang.text("正在共享本机内容。切换页面或最小化不会停止共享。","Sharing from this computer. Switching pages or minimizing keeps sharing active.")
            } else {
                lang.text("发送邀请后，对方接受才会开始采集。双方均可随时停止。","Capture starts only after the recipient accepts. Either side can stop at any time.")
            }),media.active));
        if let Some(notice) = media.notice {
            body = body.child(note(
                match notice {
                    Notice::Busy => lang.text("网络繁忙，请重试。", "Network busy. Try again."),
                    Notice::DisplayChanged => lang.text(
                        "屏幕不可用或布局有变化，已停止共享。请检查扩展模式，刷新列表后重新邀请。",
                        "Display unavailable or layout changed. Check extended mode, refresh and invite again.",
                    ),
                    Notice::TemporaryDisplay => lang.text(
                        "临时屏不可用或已断开。需空闲的 SudoVDA 0.2.1，且全局看门狗已关闭。可改选已启用的扩展屏。",
                        "Temporary screen unavailable. Requires idle SudoVDA 0.2.1 with watchdog already off. Try an active display.",
                    ),
                    Notice::MoveFailed => lang.text(
                        "无法移动窗口。请退出最大化，确认窗口和显示器仍可用，再刷新列表。",
                        "Could not move the window. Restore it, check the display and refresh the list.",
                    ),
                    Notice::MoveSkipped => lang.text(
                        "窗口位置或状态已改变，已保留当前位置。",
                        "Window position or state changed. Its current placement was preserved.",
                    ),
                    Notice::Timeout => lang.text(
                        "邀请或连接已超时。",
                        "The invitation or connection timed out.",
                    ),
                    Notice::List => lang.text(
                        "无法列出窗口，请检查屏幕录制权限。",
                        "Cannot list windows. Check screen recording permission.",
                    ),
                    Notice::Invalid => lang.text(
                        "收到无效媒体内容，已停止接收。",
                        "Invalid media received. Playback stopped.",
                    ),
                    Notice::Device => lang.text(
                        "媒体设备不可用，请检查权限、窗口状态或设备占用。",
                        "Media unavailable. Check permissions, window state and device use.",
                    ),
                    Notice::Output => lang.text(
                        "未找到可用输出。请检查本机设备、权限和占用情况，再刷新。",
                        "Output unavailable. Check local devices, permissions and other applications, then refresh.",
                    ),
                },
                true,
            ));
        }
        if state.mode != Mode::Home {
            body = body.child(note(
                if state.mode == Mode::Driving {
                    lang.text(
                        "正在控制对方。请用返回本机快捷键退出控制。",
                        "Controlling peer. Use your return shortcut to release control.",
                    )
                } else {
                    lang.text(
                        "对方正在控制本机。请先取回控制权再操作共享权限。",
                        "The peer controls this computer. Regain control before granting access.",
                    )
                },
                true,
            ));
        }
        if media
            .streams
            .iter()
            .any(|s| s.sending && s.live && s.video.is_some_and(|stats| stats.emergency()))
        {
            body = body.child(note(
                lang.text(
                    "画面持续延迟或丢帧，已临时降至 240p · 2 fps。稳定后逐档恢复。",
                    "Video is lagging or dropping frames. Temporarily using 240p at 2 fps until conditions improve.",
                ),
                true,
            ));
        } else if let Some(level) = media
            .streams
            .iter()
            .filter(|s| s.sending && s.live && !s.kind.audio())
            .map(|s| s.pressure)
            .max()
            && level != 0
        {
            let help = if level == 2 {
                lang.text(
                    "连接拥塞，发送画面暂限 360p · 3 fps，优先处理键鼠和剪贴板。",
                    "Congested link. Video is capped at 360p at 3 fps to prioritize input and clipboard.",
                )
            } else {
                lang.text(
                    "连接波动，发送画面暂限 540p · 6 fps。稳定后逐档恢复。",
                    "Unstable link. Video is capped at 540p at 6 fps and will recover in stages.",
                )
            };
            body = body.child(note(help, true));
        } else if media.streams.iter().any(|s| s.live && s.pressure != 0) {
            body = body.child(note(
                lang.text(
                    "连接不稳。若共享不流畅，可在发送端切到省流档。",
                    "Unstable link. If playback stutters, select Saver on the sender.",
                ),
                true,
            ));
        }
        let mut streams = vec![];
        for (i, s) in media.streams.iter().enumerate() {
            let label = match (s.sending, s.live) {
                (true, true) => lang.text("正在发送", "Sending"),
                (true, false) => lang.text("等待接受", "Waiting"),
                (false, true) if !s.kind.audio() && media.frame.is_none() => {
                    lang.text("等待画面", "Waiting for video")
                }
                (false, true) => lang.text("正在接收", "Receiving"),
                (false, false) => lang.text("对方邀请", "Invitation"),
            };
            let mut title = if s.creates_display {
                lang.text("临时扩展屏 · 整屏共享", "Temporary display · Entire screen")
                    .to_owned()
            } else if s.name.is_empty() {
                lang.kind(s.kind).to_owned()
            } else {
                format!("{} · {}", lang.kind(s.kind), s.name)
            };
            if s.for_app {
                title = format!("{} · {title}", lang.text("提供给应用", "App access"));
            }
            let mut row = line().child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(format!("{label} · {title}")),
            );
            if !s.sending && !s.live && !s.for_app {
                row = row.child(self.media_button(
                    ("media-accept", i),
                    lang.text("接受", "Accept"),
                    Media::Accept(s.id.clone(), s.kind),
                    cx,
                ));
            }
            if !s.sending && !s.live && s.for_app {
                row = row.child(
                    self.media_button(
                        ("media-outputs", i),
                        lang.text("查找输出", "Find outputs"),
                        Media::RefreshOutputs,
                        cx,
                    )
                    .disabled(media.listing || state.mode != Mode::Home),
                );
            }
            if !s.sending && s.live && !s.kind.audio() {
                let id = s.id.clone();
                row = row.child(
                    button("media-open", lang.text("独立窗口", "Pop out")).on_click(cx.listener(
                        move |app, _, _, cx| {
                            if app
                                .state
                                .media
                                .streams
                                .iter()
                                .any(|s| s.id == id && s.live && !s.sending)
                            {
                                Viewer::open(id.clone(), cx);
                            }
                        },
                    )),
                );
            }
            let stop = if s.live && s.creates_display {
                lang.text("停止并移除", "Stop & remove")
            } else if s.live {
                lang.text("停止", "Stop")
            } else if s.sending {
                lang.text("取消", "Cancel")
            } else {
                lang.text("拒绝", "Decline")
            };
            streams.push(row.child(self.media_button(
                ("media-stop", i),
                stop,
                Media::Stop(s.id.clone()),
                cx,
            )));
            if cfg!(windows) && s.sending && s.live && s.kind == Kind::Window {
                let displays = media
                    .sources
                    .iter()
                    .filter(|display| display.move_target())
                    .collect::<Vec<_>>();
                if let Some(display) = &s.temporary_display {
                    streams.push(
                        line()
                            .child(literal_details(
                                dark,
                                display.clone(),
                                lang.text(
                                    "临时移入 · 停止共享时尝试归位",
                                    "Temporary move · returns when sharing stops",
                                ),
                            ))
                            .child(
                                self.media_button(
                                    "media-return-window",
                                    lang.text("立即归位", "Return now"),
                                    Media::RestoreWindow(s.id.clone()),
                                    cx,
                                )
                                .disabled(s.moving || state.mode != Mode::Home),
                            ),
                    );
                } else if displays.len() > 1 {
                    streams.push(line().child(literal_hint(dark,lang.text(
                        "请先退出最大化。临时移入会在停止共享时尝试归位，手动移动后保留新位置。",
                        "Restore the window first. Temporary moves return on stop unless you move it manually."))));
                    for (index, display) in displays.into_iter().enumerate() {
                        let label = if display.kind == Kind::Extend {
                            format!("{} · {}", lang.text("虚拟屏", "Virtual"), display.name)
                        } else {
                            display.name.clone()
                        };
                        let mut item =
                            line().child(div().flex_1().min_w_0().truncate().child(label));
                        for (temporary, title) in [
                            (true, lang.text("临时移入", "Temporary")),
                            (false, lang.text("移到此屏", "Move here")),
                        ] {
                            item = item.child(
                                self.media_button(
                                    ("media-move-window", index * 2 + usize::from(temporary)),
                                    title,
                                    Media::MoveWindow {
                                        id: s.id.clone(),
                                        target: display.clone(),
                                        temporary,
                                    },
                                    cx,
                                )
                                .disabled(state.mode != Mode::Home || media.listing || s.moving),
                            );
                        }
                        streams.push(item);
                    }
                }
            }
            if let Some(stats) = s.audio {
                let codec = match stats.codec {
                    AudioCodec::Pcm => "PCM",
                    AudioCodec::Ima => "IMA ADPCM",
                };
                let text = if stats.kbps == 0 {
                    lang.text("等待音频数据", "Waiting for audio").to_owned()
                } else if stats.saved_percent == 0 {
                    format!("{codec} · {} kb/s", stats.kbps)
                } else {
                    format!(
                        "{codec} · {} kb/s · {} {}%",
                        stats.kbps,
                        lang.text("较 PCM 节省约", "Saved vs PCM ≈"),
                        stats.saved_percent,
                    )
                };
                streams.push(line().child(literal_hint(
                    dark,
                    format!(
                        "{text} · {} {}",
                        lang.text("跳过块数", "Skipped blocks"),
                        stats.skipped
                    ),
                )));
            }
            if let Some(stats) = s.video {
                let target = stats.target();
                let ack = stats
                    .ack_ms
                    .map_or_else(|| "—".into(), |n| format!("{n} ms"));
                let text = if stats.repeated > 0
                    && stats.fps == 0
                    && stats.dropped == 0
                    && stats.kbps == 0
                {
                    format!(
                        "{} {target} · {} · {} {} · 0 kb/s",
                        lang.text("目标", "Target"),
                        lang.text("画面静止", "Still image"),
                        lang.text("省去重复帧", "Duplicates skipped"),
                        stats.repeated,
                    )
                } else {
                    format!(
                        "{} {target}  ·  {} {} fps · {} kb/s · {} {ack} · {} {}",
                        lang.text("目标", "Target"),
                        lang.text("发送", "Sent"),
                        stats.fps,
                        stats.kbps,
                        lang.text("确认", "ACK"),
                        lang.text("丢帧", "Dropped"),
                        stats.dropped
                    )
                };
                streams.push(line().child(literal_hint(dark, text)));
            }
            if let Some(stats) = s.playback
                && let Some(frame) = &media.frame
            {
                let (w, h) = frame.buffer().dimensions();
                let text = format!(
                    "{w} × {h} · {} {} fps · {} {}",
                    lang.text("解码", "Decoded"),
                    stats.fps,
                    lang.text("跳过", "Skipped"),
                    stats.dropped,
                );
                streams.push(line().child(literal_hint(dark, text)));
            }
            if s.for_app && !s.sending && !s.live {
                let help = match s.kind {
                    Kind::Camera if cfg!(windows) => lang.text(
                        "仅支持已安装的 OBS Virtual Camera。请先在 OBS 停止虚拟摄像头，再点「查找输出」。",
                        "Requires OBS Virtual Camera. Stop virtual camera output in OBS, then find outputs."),
                    Kind::Camera => lang.text(
                        "需要已配置的 v4l2loopback 设备、写入权限和 FFmpeg。",
                        "Requires a writable v4l2loopback device and FFmpeg."),
                    _ => lang.text(
                        "请选择虚拟音频线的播放端。在通话应用中选择对应的录音端。选择扬声器会直接外放。",
                        "Choose a virtual cable's playback endpoint. Select its recording endpoint in your call app. Speakers play out loud."),
                };
                streams.push(line().child(literal_hint(dark, help)));
                if media.checked_outputs && !media.outputs.iter().any(|o| o.kind == s.kind) {
                    streams.push(line().child(literal_hint(
                        dark,
                        lang.text(
                            "没有找到匹配的设备。请检查设备配置后重新查找。",
                            "No matching output found. Check device setup and refresh.",
                        ),
                    )));
                }
                for (index, output) in media
                    .outputs
                    .iter()
                    .enumerate()
                    .filter(|(_, o)| o.kind == s.kind)
                {
                    streams.push(
                        line()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(output.name.clone()),
                            )
                            .child(self.media_button(
                                ("media-route", i * 64 + index),
                                lang.text("接受并输出", "Accept & route"),
                                Media::Route(s.id.clone(), output.clone()),
                                cx,
                            )),
                    );
                }
            }
        }
        if !streams.is_empty() {
            if media.streams.iter().any(|s| s.for_app) {
                body = body.child(note(lang.text(
                    "提供给应用后，接收端使用该设备的其他应用也能获取内容。点「停止」可结束输出。",
                    "Other apps using the selected device can access this feed. Stop to end output."),true));
            }
            body = body.child(rows(dark, streams));
        }
        if media.frame.is_none()
            && media
                .streams
                .iter()
                .any(|s| !s.sending && s.live && !s.kind.audio())
        {
            body = body.child(note(lang.waiting_for_frame(), false));
        }
        if media.frame.is_some() {
            body = body.child(
                div()
                    .w_full()
                    .h(px(280.))
                    .flex_none()
                    .child(picture(media, lang, window, cx)),
            );
            if let Some(stream) = media
                .streams
                .iter()
                .find(|s| !s.sending && s.live && !s.kind.audio() && s.kind != Kind::Camera)
            {
                let session = state.session;
                let handle = stream.id.clone();
                body = body.child(card(dark).child(line().child(literal_details(dark,
                    lang.text("边看边控","Remote control"),
                    lang.text("使用已授权的整机键鼠共享，控制范围不限于画面中的窗口。","Uses existing keyboard and mouse permissions for the whole desktop, including other windows.")))
                    .child(button("media-control", lang.text("键鼠控制","Take control"))
                    .disabled(!state.controls.can_take || state.mode != Mode::Home)
                    .on_click(cx.listener(move |app,_,_,cx| {
                        if session == app.state.session && app.state.mode == Mode::Home && app.state.controls.can_take &&
                            app.state.media.frame.is_some() && app.state.media.streams.iter().any(|s| s.id == handle && s.live) {
                            app.action(Action::Input(InputAction::Take),cx);
                        }
                    })))));
            }
        }
        if !media.local_helper {
            return body.child(note(lang.text("本机可接收画面。Linux 可将专门授权的邀请输出到已配置的虚拟设备。","This computer can view video. Linux can route app invitations to configured virtual devices."),false));
        }
        let session = state.session;
        let mut quality = segments(dark);
        for (index, (value, title)) in [
            (Quality::Auto, lang.text("自动", "Auto")),
            (Quality::Saver, lang.text("省流", "Saver")),
            (Quality::Detail, lang.text("清晰", "Detail")),
            (Quality::Smooth, lang.text("流畅", "Smooth")),
            (Quality::FullHd, "1080p"),
        ]
        .into_iter()
        .enumerate()
        {
            if !media.peer_profiles && matches!(value, Quality::Smooth | Quality::FullHd) {
                continue;
            }
            quality = quality.child(
                segment(
                    ("media-quality", index),
                    title,
                    media.quality == value,
                    dark,
                )
                .disabled(state.mode != Mode::Home)
                .on_click(cx.listener(move |app, _, _, cx| {
                    if app.state.session == session && app.state.mode == Mode::Home {
                        app.action(Action::Media(Media::Quality(value)), cx);
                    }
                })),
            );
        }
        let description = match media.quality {
            Quality::Auto => lang.text(
                "按网络和键鼠状态调整，最高 720p · 10 fps。",
                "Adjusts to network and input activity, up to 720p at 10 fps.",
            ),
            Quality::Saver => lang.text(
                "最高 360p · 3 fps，减少流量和处理器占用。",
                "Up to 360p at 3 fps to reduce bandwidth and CPU usage.",
            ),
            Quality::Detail => lang.text(
                "最高 720p · 10 fps，适合阅读文字。网络不稳或跨机控制时会暂时降档。",
                "Up to 720p at 10 fps for text. Steps down on unstable links or during remote control.",
            ),
            Quality::Smooth => lang.text(
                "屏幕与窗口最高 540p · 15 fps，适合滚动演示。拥堵或跨机控制时自动降档。摄像头沿用清晰档。",
                "Up to 540p at 15 fps for scrolling. Adapts to congestion and remote control. Cameras use Detail.",
            ),
            Quality::FullHd => lang.text(
                "屏幕与窗口最高 1080p · 10 fps，适合阅读小字。拥堵或跨机控制时自动降档。摄像头沿用清晰档。",
                "Up to 1080p at 10 fps for fine text. Adapts to congestion and remote control. Cameras use Detail.",
            ),
        };
        body = body.child(
            card(dark)
                .child(literal_row(lang.text("发送画质", "Send quality")).child(quality))
                .child(literal_hint(dark, description).pb(px(10.)))
                .when(!media.peer_profiles, |card| {
                    card.child(
                        literal_hint(
                            dark,
                            lang.text(
                                "对方版本暂不支持流畅和 1080p 档。",
                                "The peer does not support Smooth or 1080p.",
                            ),
                        )
                        .pb(px(10.)),
                    )
                }),
        );
        if media.peer_audio || media.peer_audio_output {
            let mut codecs = segments(dark);
            for (index, (codec, title)) in [
                (AudioCodec::Pcm, lang.text("原音", "Original")),
                (AudioCodec::Ima, lang.text("省流", "Saver")),
            ]
            .into_iter()
            .enumerate()
            {
                codecs = codecs.child(
                    segment(
                        ("media-codec", index),
                        title,
                        media.audio_codec == codec,
                        dark,
                    )
                    .disabled(
                        state.mode != Mode::Home || (codec == AudioCodec::Ima && !media.peer_ima),
                    )
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if app.state.session == session && app.state.mode == Mode::Home {
                            app.action(Action::Media(Media::Audio(codec)), cx);
                        }
                    })),
                );
            }
            let help = match media.audio_codec {
                _ if !media.peer_ima => lang.text(
                    "对方版本仅支持原音 PCM。",
                    "The peer only supports original PCM audio.",
                ),
                AudioCodec::Pcm => lang.text(
                    "48 kHz 立体声 PCM，适合音乐。网络较慢时可随时切到省流。",
                    "48 kHz stereo PCM for music. Switch to Saver at any time on slower links.",
                ),
                AudioCodec::Ima => lang.text(
                    "IMA ADPCM 有损压缩，适合语音。音频数据量约减少 75%，不含传输封装。",
                    "Lossy IMA ADPCM for speech. About 75% less audio data before transport overhead.",
                ),
            };
            body = body.child(
                card(dark)
                    .child(literal_row(lang.text("发送音质", "Audio quality")).child(codecs))
                    .child(literal_hint(dark, help).pb(px(10.))),
            );
        }
        let mut local = vec![];
        for (i, source) in media.sources.iter().enumerate() {
            let kind = source.kind;
            let title = if source.requests_display() {
                lang.text("临时扩展屏 · 实验功能", "Temporary display · Experimental")
                    .to_owned()
            } else if source.name.is_empty() {
                lang.kind(kind).to_owned()
            } else {
                source.name.clone()
            };
            let help = match kind {
                Kind::Screen if source.name.is_empty() => lang.text(
                    "主显示器上的全部内容，包括通知。",
                    "Everything on the primary monitor, including notifications.",
                ),
                Kind::Extend if source.requests_display() => lang.text(
                    "需空闲的 SudoVDA 0.2.1，且全局看门狗已关闭。对方接受后创建并共享整屏，停止时移除。助手崩溃可能需要手动清理。",
                    "Requires idle SudoVDA 0.2.1 with watchdog off. Creates and shares a full display on acceptance. Removed on stop. A crash may require manual cleanup.",
                ),
                Kind::Extend if cfg!(windows) => lang.text(
                    "已启用的虚拟扩展屏。共享整个屏幕，结束后保留显示设置。",
                    "Active virtual display. Shares the entire screen and keeps the current display settings.",
                ),
                Kind::Extend => lang.text(
                    "创建虚拟显示器。把窗口移到该屏幕即可在对方查看。",
                    "Creates a virtual display. Move windows onto it to show them on the peer.",
                ),
                Kind::Camera => lang.text(
                    "仅发送视频，麦克风需另行开启。",
                    "Video only. Share the microphone separately.",
                ),
                Kind::Mic => lang.text(
                    "默认输入设备。建议佩戴耳机。",
                    "Default input. Headphones recommended.",
                ),
                Kind::Sound if cfg!(windows) => lang.text(
                    "发送所有应用的声音，需要 Windows 内部版本 20348 或更高。",
                    "App audio requires Windows build 20348 or newer.",
                ),
                Kind::Sound => lang.text(
                    "发送应用声音，需要屏幕录制权限。",
                    "App audio requires screen recording permission.",
                ),
                Kind::Window if cfg!(target_os = "macos") => lang.text(
                    "邀请仅共享此窗口。移到扩展屏会共享整个新屏幕。",
                    "Invite shares this window only. Move & share shows the entire new display.",
                ),
                _ => lang.kind(kind),
            };
            let busy = media
                .streams
                .iter()
                .any(|s| s.sending && s.kind.audio() == kind.audio());
            let mut item = line().child(literal_details(dark, title, help));
            if media.can_offer_to_app(kind) {
                item = item.child(
                    self.media_button(
                        ("media-app", i),
                        lang.text("提供给对方应用", "Share with peer apps"),
                        Media::OfferToApp(source.clone()),
                        cx,
                    )
                    .disabled(state.mode != Mode::Home || busy),
                );
            }
            if cfg!(target_os = "macos") && kind == Kind::Window {
                item = item.child(
                    self.media_button(
                        ("media-extend", i),
                        lang.text("移到扩展屏并共享", "Move & share"),
                        Media::ExtendWindow(source.clone()),
                        cx,
                    )
                    .disabled(state.mode != Mode::Home || busy),
                );
            }
            local.push(
                item.child(
                    self.media_button(
                        ("media-source", i),
                        if source.requests_display() {
                            lang.text("邀请创建临时屏", "Invite to create")
                        } else {
                            lang.text("邀请", "Invite")
                        },
                        Media::Offer(source.clone()),
                        cx,
                    )
                    .disabled(
                        state.mode != Mode::Home || busy || (kind.audio() && !media.peer_audio),
                    ),
                ),
            );
        }
        if cfg!(windows) {
            body = body.child(literal_hint(dark,lang.text(
                "刷新可查找已启用的虚拟扩展屏。复制模式的屏幕不单独列出。临时屏实验功能仅在检测到空闲的 SudoVDA 时显示。",
                "Refresh to find active Windows virtual displays. Mirrored screens are excluded. The experimental temporary display requires an idle SudoVDA adapter.")));
        }
        body.child(line().child(literal_details(dark,lang.text("共享本机内容","Share from this computer"),
            lang.text("可同时发送一路画面和一路声音。刷新可选择单个窗口或其他显示器。","Send one video and one audio source at a time. Refresh to select a window or another display.")))
            .child(self.media_button("media-refresh",lang.text("刷新列表","Refresh"),Media::Refresh,cx)
                .disabled(media.listing || state.mode != Mode::Home))).child(rows(dark,local))
    }
}

#[cfg(test)]
mod tests {
    use super::{Mode, can_install};

    #[test]
    fn display_setup_requires_an_idle_local_desktop() {
        let mut state = twindesk_runtime::View {
            mode: Mode::Home,
            ..Default::default()
        };
        assert!(can_install(&state));
        state.mode = Mode::Driven;
        assert!(!can_install(&state));
        state.mode = Mode::Home;
        state.alternate_input = true;
        assert!(!can_install(&state));
        state.alternate_input = false;
        state.peer = Some("login".into());
        assert!(!can_install(&state));
        state.media.ready = true;
        assert!(can_install(&state));
        state.media.listing = true;
        assert!(!can_install(&state));
        state.media.listing = false;
        state.media.active = true;
        assert!(!can_install(&state));
    }
}
