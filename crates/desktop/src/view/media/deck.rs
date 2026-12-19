//! TD-164. Consent belongs to this one tablet worker and connection.
use super::*;
use twindesk_runtime::{device, tablet_deck::Status};

impl Desktop {
    pub(super) fn tablet_deck(
        &self,
        extra: &twindesk_runtime::View,
        dark: bool,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let main = &self.state;
        let worker = self
            .file_peer
            .as_ref()
            .filter(|_| device::SUPPORTED && main.tablet_active)?;
        let name = extra.peer.as_ref().filter(|_| extra.tablet)?;
        let deck = &extra.tablet_deck;
        let stop = deck.requested();
        let enabled = stop || tablet::local(main, extra);
        let primary = main.session;
        let epoch = extra.session;
        let channel = worker.updates.clone();
        let action = deck.action(lang.0);
        let label = if stop {
            lang.text("撤销授权", "Revoke access")
        } else {
            lang.text("允许本次调节", "Allow this session")
        };
        let control = button("tablet-deck", label)
            .disabled(!enabled)
            .on_click(cx.listener(move |app, _, _, cx| {
                let main = app.runtime.snapshot();
                if let Some(worker) = app
                    .file_peer
                    .as_ref()
                    .filter(|worker| channel.same_channel(&worker.updates))
                    && let extra = worker.snapshot()
                    && extra.tablet
                    && extra.peer.is_some()
                    && extra.session == epoch
                    && (stop || (main.session == primary && tablet::local(&main, &extra)))
                {
                    app.message = worker
                        .submit(Command::Act(epoch, Action::TabletDeck(action)))
                        .err()
                        .map(|e| e.to_string())
                        .unwrap_or_default();
                } else {
                    app.message = lang
                        .text(
                            "连接已改变，请重新操作。",
                            "Connection changed. Please try again.",
                        )
                        .to_owned();
                }
                cx.notify();
            }));
        let help = if !enabled {
            lang.text(
                "请将键鼠切回本机并结束演示，再允许平板调节本机音量。",
                "Return control here and end presentation mode to allow volume controls.",
            )
        } else {
            match deck.status {
                Status::Off => lang.text(
                    "平板可用 Deck 调节本机音量、静音或取消静音。切换平板键鼠控制或断开后需重新允许。",
                    "Allow the tablet to adjust, mute or unmute this computer’s output. Access ends on disconnect or when sharing input with the tablet.",
                ),
                Status::Waiting => lang.text(
                    "等待平板响应，最多 30 秒。",
                    "Waiting up to 30 seconds for the tablet.",
                ),
                Status::Ready => lang.text(
                    "请在平板上打开 Deck，点按可调节本机音量（每次 5%）、静音或取消静音。",
                    "Open Deck on the tablet to adjust volume in 5% steps, mute or unmute this computer.",
                ),
                Status::OutputError => lang.text(
                    "未能调节音量。请检查本机声音输出设备后重试，或撤销授权。",
                    "Volume control failed. Check this computer’s sound output and retry, or revoke access.",
                ),
                Status::Expired => lang.text(
                    "平板未响应，授权已失效。请检查平板「通用 → 模块」中的 Deck。更改后需重启应用并重新连接。",
                    "Access expired. Check Deck under General → Modules on the tablet. Restart the app and reconnect after changes.",
                ),
                Status::Busy => lang.text(
                    "通道繁忙，未授权。请稍后重试。",
                    "Connection busy. Access was not granted. Try again shortly.",
                ),
            }
        };
        Some(titled(
            lang.text("平板 Deck · 本机音量", "Tablet Deck · Computer volume"),
            card(dark)
                .child(
                    line()
                        .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                        .child(control),
                )
                .child(hint(dark, help).pb(px(10.))),
        ))
    }
}
