//! Clipboard for one explicitly authorized Android tablet. The companion
//! router supplies only clip frames and its own local focus notification.
use flume::{Receiver, Sender};
use serde_json::{Value, json};
use twindesk_clipboard as clip;

pub(super) fn command(frame: Value) -> Option<clip::Command> {
    match frame.get("t")?.as_str()? {
        // Android Clip.kt implements the original PNG framing. Do not
        // negotiate desktop-only file, history, queue or flow extensions.
        "clip.policy" => Some(clip::Command::Wire(json!({
            "t":"clip.policy", "accept":frame["accept"] == true, "images":frame["images"] == true,
        }))),
        "clip" | "clip.image.part" => Some(clip::Command::Wire(frame)),
        "clip.image" if frame["flow"] != 1 => Some(clip::Command::Wire(frame)),
        _ => None,
    }
}

pub(super) fn run(
    settings: clip::Settings,
    local_id: String,
    outgoing: Sender<Value>,
    incoming: Receiver<clip::Command>,
    events: Sender<clip::Event>,
) -> anyhow::Result<()> {
    if incoming.is_disconnected() || events.is_disconnected() || outgoing.is_disconnected() {
        return Ok(());
    }
    clip::run_tablet(local_id, settings, incoming, events, outgoing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_invitation_discards_buffered_switch_without_starting_clipboard() {
        let (send, incoming) = flume::bounded(1);
        send.try_send(clip::Command::Switch).unwrap();
        drop(send);
        let (outgoing, wire) = flume::bounded(1);
        let (events, status) = flume::bounded(1);
        run(
            crate::Preferences::default().clipboard(),
            "test".into(),
            outgoing,
            incoming,
            events,
        )
        .unwrap();
        assert!(wire.is_disconnected() && wire.is_empty());
        assert!(status.is_disconnected() && status.is_empty());
    }

    #[test]
    fn android_frames_cannot_pull_history_or_enable_desktop_extensions() {
        for kind in [
            "clip.queue",
            "clip.request",
            "clip.latest",
            "clip.switch",
            "fclip.offer",
        ] {
            assert!(command(json!({"t":kind})).is_none());
        }
        let Some(clip::Command::Wire(policy)) = command(json!({
            "t":"clip.policy", "accept":true, "images":true,
            "files":true, "queue":true, "queueHistoryOnly":true, "imageFlow":1
        })) else {
            panic!("expected a clipboard policy");
        };
        assert_eq!(
            policy,
            json!({"t":"clip.policy", "accept":true, "images":true})
        );
        for kind in ["clip", "clip.image", "clip.image.part"] {
            assert!(matches!(
                command(json!({"t":kind})),
                Some(clip::Command::Wire(_))
            ));
        }
        assert!(command(json!({"t":"local.tablet.switch"})).is_none());
    }
}
