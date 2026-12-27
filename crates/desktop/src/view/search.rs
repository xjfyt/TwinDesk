//! Window-local settings search, following TwinDesk's shared/ui-search.js.
//! Index only static UI labels. Never index peers, transfers or clipboard data.
use super::*;
use crate::shortcuts::Shortcut;
use gpui_kit::component::input::{Input, InputEvent, InputState};

const KEY: &str = if cfg!(target_os = "macos") {
    "⌘K"
} else {
    "Ctrl+K"
};

// Label, optional group or file tab, and synonyms not in the displayed label.
// The page list comes from the sidebar, including platform visibility rules.
#[rustfmt::skip]
const SETTINGS: &[(Page, &str, &str, &str)] = &[
    (Page::Connection, "网线或 USB4 网络直连", "", "有线 雷电 网桥 ethernet direct thunderbolt"),
    (Page::Connection, "扫码配对", "扫码配对", "手机 平板 二维码 QR code scan pair"),
    (Page::Connection, "已配对", "已配对", "配对码 解绑 忘记 pair unpair forget"),
    (Page::Connection, "附近", "", "ip 端口 搜索 局域网 发现 lan discovery port address"),
    (Page::Devices, "当前键鼠目标", "当前键鼠目标", "主设备 立即接管 返回本机 take home"),
    (Page::Devices, "调整方位", "当前键鼠目标", "拓扑 拖动布局 交换位置 topology arrange layout"),
    (Page::Devices, "同侧分区", "当前键鼠目标", "上下 左右 半边 穿屏 触边 split edge same side"),
    (Page::Devices, "剪贴板发送目标", "剪贴板发送目标", "自动发送 分组 暂停 仅主设备 仅平板 clipboard target automatic pause"),
    (Page::Devices, "平板共享范围", "平板共享范围", "安卓 独立权限 剪贴板 图片 文件 收发 tablet clipboard files permissions"),
    (Page::Devices, "共享方向", "共享方向", "收发 权限 共享状态 设备列表 鼠标 位置 permissions direction device list"),
    (Page::Devices, "设备诊断", "共享方向", "单台设备 主设备 额外电脑 平板 手机文件 连接状态 网络采样 延迟 键鼠权限 peer diagnostics device rtt"),
    (Page::Devices, "多设备连接", "多设备连接", "多机协作 mesh multi-device"),
    (Page::Devices, "平板协作", "手机与平板", "android 安卓 反控 触控板 adb usb tablet"),
    (Page::Devices, "额外设备", "额外设备", "第三台电脑 多设备 键鼠互切 multi device switch"),
    (Page::Devices, "手机文件", "手机与平板", "相册 手机导入 照片 photo import phone"),
    #[cfg(windows)]
    (Page::Mouse, "屏幕", "屏幕", "电脑布局 方位 左右 偏移 多屏 指定显示器 蓝牙键鼠 手柄控制指针 layout arrangement display bluetooth gamepad xinput"),
    #[cfg(not(windows))]
    (Page::Mouse, "屏幕", "屏幕", "电脑布局 方位 左右 偏移 多屏 指定显示器 蓝牙键鼠 layout arrangement display bluetooth"),
    (Page::Mouse, "触边切换", "触边切换", "切屏 穿屏 阻力 停留 边缘 edge delay resistance"),
    (Page::Mouse, "停留本机", "停留本机", "全屏 排除应用 fullscreen apps"),
    (Page::Mouse, "操作手感", "操作手感", "指针 滚动 速度 灵敏度 cursor scroll speed sensitivity"),
    (Page::Mouse, "收回控制", "收回控制", "摇动 返回本机 shake return home"),
    (Page::Mouse, "允许对方控制本机", "共享", "双向 远程控制 remote control"),
    (Page::Keyboard, "双击切屏与紧急停止", "", "快捷键 按键 hotkey shortcut escape"),
    (Page::Keyboard, "修饰键", "", "按键映射 交换 command ctrl alt remap swap"),
    #[cfg(not(target_os = "linux"))]
    (Page::Keyboard, "文件快捷键", "", "复制 粘贴 copy paste hotkey"),
    (Page::Clipboard, "同步系统剪贴板中的文件", "", "文件复制 文件粘贴 文件同步 copy paste files"),
    (Page::Clipboard, "同步时机", "", "立即同步 切换电脑时 instant switch"),
    (Page::Clipboard, "同步图片", "", "截图 screenshot image"),
    (Page::Clipboard, "保留期限", "", "记录 过期 自动清理 retention recent history expiry"),
    (Page::Clipboard, "发到最近", "", "收藏 文字 对方历史 favorite history"),
    (Page::Clipboard, "隐私与记录", "", "最近 历史 收藏 敏感 history favorites privacy"),
    (Page::Files, "发送文件", "", "文件传输 发送文件夹 send transfer folder"),
    (Page::Files, "本次最近接收", "", "所在文件夹 定位 show folder received"),
    (Page::Files, "文件暂存架", "", "多设备发送 批量 暂存架发给 多选 接收设备 shelf delivery recipients"),
    (Page::Files, "离线待发箱", "离线待发箱", "待发送 队列 offline queue"),
    (Page::Files, "在电脑间拖动文件", "设置", "拖放 拖拽 drag drop"),
    (Page::Files, "接收对方的文件", "", "接收权限 receive"),
    (Page::Files, "保存到", "", "选择接收目录 接收文件夹 保存位置 下载路径 receive save directory download"),
    #[cfg(not(target_os = "linux"))]
    (Page::Files, "使用自定义文件快捷键", "设置", "启用 快捷键 custom shortcuts"),
    (Page::Folders, "共享文件夹", "", "目录同步 文件同步 folder sync"),
    (Page::Media, "平板屏幕预览", "", "投屏 安卓 平板 只读 镜像 录屏 android tablet screen mirror preview"),
    (Page::Media, "平板 Deck · 本机音量", "", "平板 音量 静音 快捷键 快捷面板 android tablet deck volume mute"),
    (Page::Media, "平板正在播放", "", "安卓 媒体 切歌 播放 暂停 上一首 下一首 android now playing playback track"),
    (Page::Media, "影音共享", "", "屏幕共享 摄像头 系统声音 麦克风 投屏 音频 screen share camera audio microphone mirror"),
    #[cfg(any(target_os = "macos", windows))]
    (Page::Notifications, "定时勿扰", "", "quiet hours dnd schedule 夜间 暂停横幅 应用静音"),
    (Page::Chat, "随手发", "", "Drop 平板 android tablet 消息 聊天 短消息 文字 文本 链接 chat messages text links"),
    (Page::Activity, "活动", "", "动态 事件 历史记录 时间线 预览与搜索 recent events activity history timeline preview"),
    (Page::Overview, "任务接续", "", "网页 继续 视频链接 browser web handoff resume"),
    (Page::Overview, "网络唤醒", "", "唤醒电脑 wol wake lan"),
    (Page::Overview, "本机授权", "", "控制音量 锁屏 休眠 lock sleep"),
    (Page::Overview, "概览", "", "电量 设备状态 音量 电源 battery status power volume"),
    (Page::Notifications, "发送通知预览", "", "消息 提醒 messages alerts"),
    (Page::Diagnostics, "系统权限", "系统权限", "原生助手 授权 helper permissions"),
    (Page::Diagnostics, "连接诊断", "连接诊断", "心跳往返 传输速率 鼠标间隔 队列峰值 网络波动 RTT UDP P95 P99"),
    #[cfg(windows)]
    (Page::Diagnostics, "检查修饰键", "修饰键", "Windows Ctrl Alt Shift Win 按键卡住 键盘 自检 stuck modifiers control"),
    #[cfg(target_os = "macos")]
    (Page::Diagnostics, "输入监控", "系统权限", "辅助功能 mac accessibility input monitoring"),
    (Page::Diagnostics, "诊断", "", "网络诊断 延迟 性能 卡顿 弱网 鼠标间隔 抖动 ping rtt udp latency performance mouse gaps jitter p99"),
    (Page::General, "界面语言", "外观", "中文 英文 english chinese"),
    (Page::General, "外观", "外观", "深色 暗色 浅色 主题 颜色 dark mode light theme color"),
    (Page::General, "登录时启动 TwinDesk", "启动与窗口", "开机 自启动 后台 托盘 login startup tray"),
    (Page::General, "自动重新连接", "启动与窗口", "自动重连 reconnect"),
    (Page::General, "共享触控板手势", "跨屏输入", "trackpad gestures"),
    (Page::General, "切换对方的输入法", "跨屏输入", "ime input source"),
    #[cfg(target_os = "macos")]
    (Page::General, "用 Touch ID 解锁已配对的电脑", "生物识别", "指纹 unlock"),
    (Page::General, "系统集成", "系统集成", "右键菜单 分享菜单 context menu"),
    (Page::General, "软件更新", "软件更新", "升级 回退 下载 upgrade rollback releases"),
    (Page::General, "本机名称", "关于", "改名 设备名称 显示名 device name hostname rename"),
    (Page::General, "关于", "关于", "版本 version"),
];

#[derive(Clone, Copy)]
pub(super) struct Hit {
    tab: usize,
    label: &'static str,
    section: &'static str,
}

impl Hit {
    fn page(self) -> Page {
        TABS[self.tab].0
    }

    pub(super) fn file_tab(self) -> sharing::Tab {
        match self.section {
            "离线待发箱" => sharing::Tab::Outbox,
            "设置" => sharing::Tab::Settings,
            _ => sharing::Tab::Transfer,
        }
    }

    pub(super) fn section_index(self, sections: &Sections) -> usize {
        // A page shortcut or ungrouped result starts at the top. A mobile
        // invitation lives in a different group from a primary QR code.
        if self.section.is_empty() {
            return 0;
        }
        sections
            .iter()
            .position(|s| s.0 == self.section)
            .or_else(|| {
                (self.section == "扫码配对")
                    .then(|| sections.iter().position(|s| s.0 == "手机与平板"))
                    .flatten()
            })
            .or_else(|| sections.iter().position(|s| s.0 == "多设备连接"))
            .unwrap_or(0)
    }
}

fn matches(query: &str) -> Vec<Hit> {
    let query = query.trim();
    // Empty input lists pages. A lone # or / browses just that category.
    let include_pages = !query.starts_with('#');
    let include_settings = !query.is_empty() && !query.starts_with('/');
    let query = query
        .strip_prefix(['#', '/'])
        .unwrap_or(query)
        .trim_start()
        .to_lowercase();
    let mut hits = Vec::new();
    for (tab, (page, name, ..)) in TABS.into_iter().enumerate() {
        if !visible_page(page) {
            continue;
        }
        let mut add = |label: &'static str, section, aliases: &str| {
            let english = i18n::english(label).unwrap_or(label).to_lowercase();
            let title = label.to_lowercase();
            let words = format!(
                "{title} {english} {aliases} {section} {name} {}",
                i18n::english(name).unwrap_or("")
            )
            .to_lowercase();
            if query.split_whitespace().all(|word| words.contains(word)) {
                let rank =
                    if label == name && (query.is_empty() || title == query || english == query) {
                        0
                    } else if title.contains(&query) || english.contains(&query) {
                        1
                    } else {
                        2
                    };
                hits.push((
                    rank,
                    Hit {
                        tab,
                        label,
                        section,
                    },
                ));
            }
        };
        if include_pages {
            let aliases = SETTINGS
                .iter()
                .find(|s| s.0 == page && s.1 == name)
                .map_or("", |s| s.3);
            add(name, "", aliases);
        }
        if include_settings {
            for &(_, label, section, terms) in
                SETTINGS.iter().filter(|s| s.0 == page && s.1 != name)
            {
                add(label, section, terms);
            }
        }
    }
    hits.sort_by_key(|(rank, _)| *rank);
    hits.into_iter().map(|(_, hit)| hit).collect()
}

struct Panel {
    input: Entity<InputState>,
    _changed: Subscription,
    previous: Option<FocusHandle>,
    scroll: ScrollHandle,
    hits: Vec<Hit>,
    selected: usize,
}

pub(crate) struct Search {
    _keys: Subscription,
    panel: Option<Panel>,
    jump: Cell<Option<Hit>>,
}

impl Search {
    pub(crate) fn new(window: &Window, cx: &mut Context<Desktop>) -> Self {
        let id = window.window_handle().window_id();
        let app = cx.weak_entity();
        // The window can have no focused descendant. Intercept only our own
        // window's shortcut and palette navigation, never system-wide keys.
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            let key = &event.keystroke;
            let m = key.modifiers;
            if window.window_handle().window_id() != id {
                return;
            }
            let toggle = key.key.eq_ignore_ascii_case("k")
                && m.number_of_modifiers() == 1
                && m.secondary(cx);
            let navigate = (!m.modified()
                && matches!(key.key.as_str(), "down" | "up" | "enter" | "escape" | "tab"))
                || (key.key == "tab" && m.shift && m.number_of_modifiers() == 1);
            if !toggle && !navigate {
                return;
            }
            let _ = app.update(cx, |app, cx| {
                if toggle {
                    if [Shortcut::Copy, Shortcut::Paste, Shortcut::Emergency]
                        .iter()
                        .any(|s| app.shortcuts.recording(*s).is_some())
                    {
                        return;
                    }
                    app.toggle_search(window, cx);
                } else if let Some(panel) = app.search.panel.as_mut() {
                    if panel.input.read(cx).is_composing() {
                        return;
                    }
                    let count = panel.hits.len();
                    match key.key.as_str() {
                        "escape" => app.toggle_search(window, cx),
                        "enter" => {
                            if let Some(&hit) = panel.hits.get(panel.selected) {
                                app.open_hit(hit, window, cx);
                            }
                        }
                        _ if count > 0 => {
                            let step = if key.key == "up" || m.shift {
                                count - 1
                            } else {
                                1
                            };
                            panel.selected = (panel.selected + step) % count;
                            panel.scroll.scroll_to_item(panel.selected);
                            cx.notify();
                        }
                        _ => {}
                    }
                } else {
                    return;
                }
                window.prevent_default();
                cx.stop_propagation();
            });
        });
        Self {
            _keys: keys,
            panel: None,
            jump: Cell::new(None),
        }
    }

    pub(crate) fn dismiss(&mut self) -> bool {
        self.panel.take().is_some()
    }

    pub(super) fn take_jump(&self, page: Page) -> Option<Hit> {
        self.jump.take().filter(|hit| hit.page() == page)
    }
}

impl Desktop {
    fn toggle_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.search.panel.take() {
            if let Some(focus) = panel.previous {
                focus.focus(window, cx);
            }
        } else {
            let previous = window.focused(cx);
            let label = if self.state.settings.language == 1 {
                "Search   ·   # settings   / pages"
            } else {
                "搜索   ·   # 设置   / 页面"
            };
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(label)
                    .validate(|s, _| s.len() <= 1024)
            });
            let changed = cx.subscribe(&input, |app, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(panel) = app.search.panel.as_mut()
                    && panel.input == input
                {
                    panel.hits = matches(&input.read(cx).value());
                    panel.selected = 0;
                    panel.scroll.set_offset(point(px(0.), px(0.)));
                    cx.notify();
                }
            });
            input.update(cx, |field, cx| field.focus(window, cx));
            self.search.panel = Some(Panel {
                input,
                _changed: changed,
                previous,
                scroll: ScrollHandle::new(),
                hits: matches(""),
                selected: 0,
            });
        }
        cx.notify();
    }

    fn open_hit(&mut self, hit: Hit, window: &mut Window, cx: &mut Context<Self>) {
        window.blur(cx);
        self.jump_to_section(hit.page(), hit.section, cx);
    }

    pub(super) fn jump_to_section(
        &mut self,
        page: Page,
        section: &'static str,
        cx: &mut Context<Self>,
    ) {
        if !visible_page(page) {
            return;
        }
        let Some(tab) = TABS.iter().position(|item| item.0 == page) else {
            return;
        };
        let hit = Hit {
            tab,
            label: TABS[tab].1,
            section,
        };
        self.search.jump.set(Some(hit));
        self.quick_history = false;
        if hit.page() == Page::Files {
            self.delivery_selection.clear();
            self.outbox_selection = Default::default();
            self.discard_outbox = None;
        }
        self.navigate(page, cx);
        cx.notify();
    }

    pub(super) fn search_button(&self, cx: &mut Context<Self>) -> Button {
        let label = if self.state.settings.language == 1 {
            "Search"
        } else {
            "搜索"
        };
        button("search-settings", format!("{label}  {KEY}"))
            .on_click(cx.listener(|app, _, window, cx| app.toggle_search(window, cx)))
    }

    pub(super) fn search_overlay(&self, dark: bool, cx: &mut Context<Self>) -> Option<Div> {
        let panel = self.search.panel.as_ref()?;
        let en = self.state.settings.language == 1;
        let mut list = div()
            .id("search-results")
            .v_flex()
            .min_h_0()
            .track_scroll(&panel.scroll)
            .overflow_y_scroll();
        if panel.hits.is_empty() {
            list = list.child(
                hint(
                    dark,
                    if en {
                        "No matches. Try “USB”, “clipboard” or “dark mode”."
                    } else {
                        "没有匹配项，试试「USB」「剪贴板」或「深色」。"
                    },
                )
                .p(px(16.)),
            );
        }
        for (i, &hit) in panel.hits.iter().enumerate() {
            let page = TABS[hit.tab].1;
            let selected = panel.selected == i;
            let scope = if page == hit.label {
                if en { "Page" } else { "页面" }
            } else {
                tr(page)
            };
            list = list.child(
                div()
                    .id(("search-hit", i))
                    .aria_selected(selected)
                    .h_flex()
                    .flex_none()
                    .h(px(36.))
                    .rounded(px(7.))
                    .px(px(10.))
                    .gap(px(10.))
                    .cursor_pointer()
                    .when(selected, |el| {
                        el.bg(rgba(0x0a84ff30)).font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!selected, |el| el.hover(|s| s.bg(rgba(0x80808020))))
                    .child(nav_icon(hit.tab, dark))
                    .child(div().flex_1().min_w_0().truncate().child(tr(hit.label)))
                    .child(hint(dark, scope))
                    .on_click(cx.listener(move |app, _, window, cx| app.open_hit(hit, window, cx))),
            );
        }
        let palette =
            div()
                .v_flex()
                .w_full()
                .max_w(px(510.))
                .max_h_full()
                .p(px(12.))
                .gap(px(8.))
                .rounded(px(15.))
                .shadow_lg()
                .bg(rgb(if dark { 0x272729 } else { 0xffffff }))
                .on_mouse_down_out(cx.listener(|app, _, window, cx| app.toggle_search(window, cx)))
                .child(
                    div()
                        .h_flex()
                        .gap(px(10.))
                        .child(Input::new(&panel.input).cleanable(true).aria_label(if en {
                            "Search settings"
                        } else {
                            "搜索设置"
                        }))
                        .child(button("close-search", "Esc").ghost().on_click(
                            cx.listener(|app, _, window, cx| app.toggle_search(window, cx)),
                        )),
                )
                .child(list)
                .child(
                    hint(
                        dark,
                        if en {
                            "↑ ↓  Select     Enter  Open     Esc  Close"
                        } else {
                            "↑ ↓  选择     Enter  打开     Esc  关闭"
                        },
                    )
                    .px(px(8.)),
                );
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(66.))
                .pb(px(28.))
                .bg(rgba(0x00000050))
                .child(palette),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Page, SETTINGS, TABS, i18n, matches, sharing, visible_page};

    #[test]
    fn searches_both_languages_and_ranks_exact_page_names_first() {
        assert!(matches(" ANDROID 平板 ")[0].page() == Page::Devices);
        assert_eq!(matches("dark MODE")[0].section, "外观");
        assert_eq!(
            matches("文件 粘贴 clipboard")[0].label,
            "同步系统剪贴板中的文件"
        );
        assert_eq!(matches("剪贴板")[0].label, "剪贴板");
        assert_eq!(matches("clipboard")[0].label, "剪贴板");
        assert_eq!(matches("hostname")[0].section, "关于");
        assert_eq!(matches("主设备 立即接管")[0].section, "当前键鼠目标");
        assert_eq!(matches("共享方向")[0].section, "共享方向");
        assert!(matches("诊断")[0].page() == Page::Diagnostics);
        assert_eq!(matches("平板 诊断")[0].section, "共享方向");
        assert_eq!(matches("device diagnostics")[0].label, "设备诊断");
        assert!(matches("timeline")[0].page() == Page::Activity);
        assert!(matches("drop messages")[0].page() == Page::Chat);
        assert_eq!(
            !matches("quiet hours").is_empty(),
            cfg!(any(target_os = "macos", windows))
        );
        assert!(matches("no such setting 76543210").is_empty());
    }

    #[test]
    fn prefixes_filter_pages_and_settings_before_matching() {
        let pages = matches(" / ");
        assert_eq!(pages.len(), matches("").len());
        assert!(
            pages
                .iter()
                .all(|h| visible_page(h.page()) && h.label == TABS[h.tab].1)
        );
        let settings = matches("#");
        assert!(!settings.is_empty());
        assert!(
            settings
                .iter()
                .all(|h| visible_page(h.page()) && h.label != TABS[h.tab].1)
        );

        assert_eq!(matches("/clipboard").len(), 1);
        assert_eq!(matches(" / 剪贴板 ")[0].label, "剪贴板");
        assert_eq!(matches("#同步图片")[0].label, "同步图片");
        assert_eq!(matches(" # DARK mode ")[0].section, "外观");
        assert!(matches("/dark mode").is_empty());
        assert_eq!(!matches("/UAC").is_empty(), cfg!(windows));
        assert_eq!(!matches("#xinput").is_empty(), cfg!(windows));
    }

    #[test]
    fn diagnostics_search_targets_the_visible_group() {
        let sections = vec![
            ("主连接快照", super::div()),
            ("系统权限", super::div()),
            ("修饰键", super::div()),
            ("连接诊断", super::div()),
        ];
        assert_eq!(matches("系统权限")[0].section_index(&sections), 1);
        assert_eq!(matches("队列峰值")[0].section_index(&sections), 3);
        let check = matches("Ctrl 卡住");
        assert_eq!(!check.is_empty(), cfg!(windows));
        #[cfg(windows)]
        {
            assert_eq!(check[0].label, "检查修饰键");
            assert_eq!(check[0].section_index(&sections), 2);
        }
    }

    #[test]
    fn connection_shortcuts_land_on_the_available_pairing_section() {
        let mut sections = vec![
            ("附近", super::div()),
            ("多设备连接", super::div()),
            ("手机与平板", super::div()),
        ];
        assert_eq!(matches("USB4")[0].section_index(&sections), 0);
        let qr = matches("QR code")[0];
        assert_eq!(qr.section_index(&sections), 2);
        sections.insert(1, ("扫码配对", super::div()));
        assert_eq!(qr.section_index(&sections), 1);
        assert!(matches("now playing")[0].page() == Page::Media);
        assert_eq!(matches("保留期限")[0].label, "保留期限");
    }

    #[test]
    fn indexes_only_visible_tabs_and_resolves_file_subpages() {
        let pages = matches(" ");
        assert_eq!(
            pages.len(),
            TABS.iter().filter(|t| visible_page(t.0)).count()
        );
        assert_eq!(!matches("UAC").is_empty(), cfg!(windows));
        assert_eq!(!matches("xinput").is_empty(), cfg!(windows));
        assert!(matches("拖放")[0].file_tab() == sharing::Tab::Settings);
        assert!(matches("接收目录")[0].file_tab() == sharing::Tab::Transfer);
        assert!(matches("offline")[0].file_tab() == sharing::Tab::Outbox);
        assert!(matches("发送文件")[0].file_tab() == sharing::Tab::Transfer);
        for &(page, label, ..) in SETTINGS {
            if visible_page(page) {
                assert!(
                    i18n::english(label).is_some(),
                    "missing translation: {label}"
                );
                assert!(
                    matches(label)
                        .iter()
                        .any(|r| r.page() == page && r.label == label)
                );
            }
        }
    }
}
