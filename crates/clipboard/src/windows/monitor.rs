//! Coalesced wake-ups only. The listener never opens the clipboard and
//! does not own any content. The existing worker still verifies each sequence.
use super::Owner;
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
    sync::Arc,
    thread::{self, JoinHandle},
};
use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    System::{
        DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener},
        Threading::{CreateEventW, INFINITE, SetEvent},
    },
    UI::WindowsAndMessaging::{
        MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW,
        QS_ALLINPUT, WM_CLIPBOARDUPDATE, WM_QUIT,
    },
};

pub(crate) struct Monitor {
    pub changes: flume::Receiver<()>,
    worker: Option<(Arc<OwnedHandle>, JoinHandle<()>)>,
}

impl Monitor {
    pub fn start() -> Self {
        let (tx, changes) = flume::bounded(1);
        let worker = spawn(tx);
        // Failure disconnects the receiver. The session then falls back
        // to periodic checks, without spinning or repeatedly spawning threads.
        Self { changes, worker }
    }
}

fn spawn(tx: flume::Sender<()>) -> Option<(Arc<OwnedHandle>, JoinHandle<()>)> {
    // SAFETY: an unnamed manual-reset event with default security.
    let raw = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: the new event is valid and has no other owner.
    let stop = Arc::new(unsafe { OwnedHandle::from_raw_handle(raw) });
    let signal = stop.clone();
    let worker = thread::Builder::new()
        .name("clipboard-events".into())
        .spawn(move || listen(tx, &signal))
        .ok()?;
    Some((stop, worker))
}

fn listen(tx: flume::Sender<()>, stop: &OwnedHandle) {
    let Ok(window) = Owner::new() else {
        return;
    };
    let hwnd = window.0.cast();
    // SAFETY: the STATIC message-only window is created, registered and
    // destroyed on this thread. The stop event outlives every wait.
    unsafe {
        if AddClipboardFormatListener(hwnd) == 0 {
            return;
        }
        // Close the race between the initial sequence sample and registration.
        let _ = tx.try_send(());
        let handle = stop.as_raw_handle();
        let mut message = MSG::default();
        'listen: while MsgWaitForMultipleObjectsEx(
            1,
            &handle,
            INFINITE,
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        ) == WAIT_OBJECT_0 + 1
        {
            // Return to the stop event even during a continuous stream of copies.
            for _ in 0..64 {
                if PeekMessageW(&mut message, ptr::null_mut(), 0, 0, PM_REMOVE) == 0 {
                    break;
                }
                if message.message == WM_QUIT {
                    break 'listen;
                }
                if message.hwnd == hwnd && message.message == WM_CLIPBOARDUPDATE {
                    let _ = tx.try_send(());
                }
            }
        }
        RemoveClipboardFormatListener(hwnd);
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if let Some((stop, worker)) = self.worker.take() {
            // SAFETY: our Arc retains the live event until the wait returns.
            unsafe {
                SetEvent(stop.as_raw_handle());
            }
            let _ = worker.join();
        }
    }
}

#[test]
fn registration_and_shutdown_do_not_need_a_real_copy() {
    let monitor = Monitor::start();
    let changes = monitor.changes.clone();
    let result = changes.recv_timeout(std::time::Duration::from_secs(4));
    // Noninteractive CI sessions may deny a window/listener. That must
    // disconnect promptly and enable fallback rather than blocking.
    assert!(!matches!(result, Err(flume::RecvTimeoutError::Timeout)));
    drop(monitor);
    assert!(changes.is_disconnected());
}
