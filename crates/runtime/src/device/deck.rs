//! Output-only adapter for TD-164. The tablet never gets a device session,
//! status stream, helper handle or the ability to choose a system command.
use super::{
    Action, Status,
    native::{Event, Helper},
};
use flume::{Receiver, Sender};
use std::{thread, time::Instant};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Volume {
    Down,
    Up,
    Mute,
    Unmute,
}

pub(crate) struct Output {
    pub requests: Sender<(Volume, Instant)>,
    pub replies: Receiver<bool>,
}

impl Output {
    // Started lazily on the first authorized tap. Spawn, waits, and child
    // teardown all happen off the session router. Dropping Output revokes it.
    pub fn open() -> Option<Self> {
        let (requests, rx) = flume::bounded(1);
        let (tx, replies) = flume::bounded(1);
        thread::Builder::new()
            .name("tablet-volume".into())
            .spawn(move || {
                let Ok(helper) = Helper::open(false, false) else {
                    return;
                };
                while let Ok((button, until)) = rx.recv() {
                    // Never reuse a helper after a timeout or unexpected event:
                    // the private protocol reuses numeric request IDs.
                    let Some(ok) = adjust(&helper, &rx, button, until) else {
                        break;
                    };
                    if tx.try_send(ok).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { requests, replies })
    }
}

fn adjust(
    helper: &Helper,
    rx: &Receiver<(Volume, Instant)>,
    button: Volume,
    until: Instant,
) -> Option<bool> {
    let valid = || !rx.is_disconnected() && Instant::now() < until;
    // The router never queues another tap while an operation is pending.
    // A closed request channel cancels the wait, including on disconnect.
    let event = || {
        flume::Selector::new()
            .recv(rx, |_| None)
            .recv(&helper.events, Result::ok)
            .wait_deadline(until)
            .ok()
            .flatten()
    };
    if !valid() || !helper.audio(true) {
        return None;
    }
    let Event::Audio {
        volume,
        muted,
        adjusting: true,
    } = event()?
    else {
        return None;
    };
    let action = match button {
        Volume::Down => Action::Quieter,
        Volume::Up => Action::Louder,
        Volume::Mute => Action::Mute,
        Volume::Unmute => Action::Unmute,
    };
    let status = Status {
        volume,
        muted,
        ..Status::default()
    };
    if !valid() || !helper.execute(action, status) {
        return None;
    }
    let Event::Done(ok) = event()? else {
        return None;
    };
    Some(ok)
}
