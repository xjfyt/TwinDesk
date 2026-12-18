//! The wire manifest and the pointer travel through different workers. A
//! local, single-use tag binds the helper's drag to the accepted crossing.
use super::{Event, Mode, Worker};
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(super) struct Incoming {
    tag: String,
    pub wire_id: Option<String>,
    pub waiting: Option<Instant>,
}

// Only call with an edge/return from the local native helper.
pub(super) fn local_paths(m: &Value) -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    let (items, parse) = (&m["drag"]["uris"], local_uri);
    #[cfg(not(target_os = "linux"))]
    let (items, parse) = (&m["drag"]["paths"], |s: &str| {
        let path = PathBuf::from(s);
        (path.is_absolute()
            && path.file_name().is_some()
            && !s.contains('\0')
            && !path
                .components()
                .any(|p| p == std::path::Component::ParentDir))
        .then_some(path)
    });
    let Some(items) = items.as_array().filter(|a| (1..=10_000).contains(&a.len())) else {
        return Vec::new();
    };
    items
        .iter()
        .map(|v| parse(v.as_str()?))
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

// Validate before any filesystem access. Older Linux helpers stripped hosts
// and invalid escapes, so their decoded "paths" field is not accepted.
#[cfg(any(target_os = "linux", test))]
fn local_uri(uri: &str) -> Option<PathBuf> {
    let (host, path) = uri.strip_prefix("file://")?.split_once('/')?;
    if !(host.is_empty() || host.eq_ignore_ascii_case("localhost"))
        || path.contains(['?', '#'])
        || path.len() > 12288
    {
        return None;
    }
    let mut bytes = path.bytes();
    let mut out = vec![b'/'];
    while let Some(next) = bytes.next() {
        let byte = if next == b'%' {
            let mut hex = || char::from(bytes.next()?).to_digit(16);
            let decoded = (hex()? * 16 + hex()?) as u8;
            if decoded == b'/' {
                return None;
            }
            decoded
        } else {
            next
        };
        if byte.is_ascii_control() || byte == b'\\' {
            return None;
        }
        out.push(byte);
    }
    let path = String::from_utf8(out).ok()?;
    let path = path.strip_suffix('/').unwrap_or(&path);
    if path.len() >= 4096
        || path.is_empty()
        || path[1..].split('/').any(|p| matches!(p, "" | "." | ".."))
    {
        return None;
    }
    Some(path.into())
}

#[test]
fn xdnd_retains_local_names_and_rejects_ambiguous_uris() {
    assert_eq!(
        local_uri("file:///tmp/%E5%9B%BE%20%23.png"),
        Some(PathBuf::from("/tmp/图 #.png"))
    );
    assert_eq!(
        local_uri("file://localhost/tmp/folder/"),
        Some(PathBuf::from("/tmp/folder"))
    );
    for uri in [
        "file://host/tmp/file",
        "file:////server/share",
        "file:///",
        "file:///tmp/%00x",
        "file:///tmp/%2e%2e/x",
        "file:///tmp/%2Fx",
        "file:///tmp/ab%",
        "file:///tmp/%FF",
        "file:///tmp/a?x",
        "https://example.org/x",
    ] {
        assert!(local_uri(uri).is_none(), "{uri}");
    }
}

impl Worker {
    pub(super) fn expect_drag(&mut self, m: &Value) -> Result<()> {
        // The Linux inbox only accepts a drop from the active remote driver.
        if cfg!(target_os = "linux") && self.mode() != Mode::Driven {
            return Ok(());
        }
        let Some(count) = m["drag"]["count"]
            .as_u64()
            .filter(|n| (1..=10_000).contains(n))
        else {
            return Ok(());
        };
        let tag = Uuid::new_v4().to_string();
        // 3.3.5 announces only the count. Rust peers also bind the wire ID.
        self.drag_event(Event::DragHelper(json!({
            "event":"dragExpected", "tag":tag, "count":count,
            "wireId":m["drag"]["id"].as_str().filter(|id| id.len() <= 64)
        })))?;
        self.incoming_drag = Some(Incoming {
            tag,
            wire_id: None,
            waiting: Some(Instant::now() + Duration::from_secs(3)),
        });
        Ok(())
    }

    pub(super) fn arm_drag(&mut self, wire_id: String, mut command: Value) -> Result<()> {
        let ready = self.ready();
        let Some(drag) = self.incoming_drag.as_mut().filter(|d| {
            ready
                && d.wire_id.is_none()
                && command["cmd"] == "dragStart"
                && command["drag"] == d.tag
                && d.waiting.is_some_and(|until| Instant::now() < until)
        }) else {
            return self.drag_event(Event::DragHelper(json!({
                "event":"dragEnded", "drag":command["drag"], "result":"none"
            })));
        };
        drag.wire_id = Some(wire_id);
        // On Windows home lets the physical button-up through Capture.Stop's
        // swallow list. On macOS wait for the panel to own the drag first.
        command["home"] = json!(self.route.is_none());
        drag.waiting = cfg!(target_os = "macos").then(|| Instant::now() + Duration::from_secs(2));
        if !cfg!(target_os = "linux") {
            self.native(command)?;
        }
        if cfg!(any(windows, target_os = "linux")) {
            self.flush_drag()?;
        }
        Ok(())
    }

    pub(super) fn tick_drag(&mut self) -> Result<()> {
        if self
            .incoming_drag
            .as_ref()
            .and_then(|d| d.waiting)
            .is_some_and(|t| Instant::now() >= t)
        {
            // While the panel is starting, button-up and modifier releases
            // can be buffered behind it. Never discard them and keep driving.
            let held = self.route.as_ref().is_some_and(|r| r.mode == Mode::Driven);
            self.cancel_drag()?;
            if held {
                self.home(true, None)?;
            }
            self.status("等待跨屏拖放启动超时");
        }
        Ok(())
    }

    pub(super) fn native_drag_event(&mut self, message: Value) -> Result<()> {
        if let Some(drag) = &mut self.incoming_drag
            && message["drag"] == drag.tag
        {
            match message["event"].as_str() {
                Some("dragStarted") => {
                    drag.waiting = None;
                    self.flush_drag()?;
                }
                Some("dragEnded" | "dragDone" | "dragState" | "dragWrite") => {
                    // OLE can report "dropped" before its async copy reads
                    // the files. Forget the held button without cancelling it.
                    self.forget_drag();
                }
                _ => {}
            }
        }
        self.drag_event(Event::DragHelper(message))
    }

    pub(super) fn drag_command(&mut self, mut message: Value) -> Result<()> {
        if self.helper.is_none() {
            return Ok(());
        }
        match message["cmd"].as_str() {
            Some("dragCancel") => {
                if self
                    .incoming_drag
                    .as_ref()
                    .is_some_and(|d| message["drag"] == d.tag)
                {
                    return self.clear_drag();
                }
                // Swift's cancel is untagged: a late cancel would end a new
                // drag. Windows checks the ID and can still be copying.
                if !cfg!(windows) {
                    return Ok(());
                }
            }
            Some("dragDrop" | "dragFile" | "dragWritten") => {}
            _ => return Ok(()),
        }
        if let Some(object) = message.as_object_mut() {
            object.remove("id");
        }
        self.native(message)
    }

    fn forget_drag(&mut self) -> Option<Incoming> {
        let drag = self.incoming_drag.take()?;
        if let Some(r) = self.route.as_mut().filter(|r| r.mode == Mode::Driven) {
            r.discard_drag_input();
        }
        Some(drag)
    }

    pub(super) fn clear_drag(&mut self) -> Result<()> {
        if let Some(drag) = self.forget_drag()
            && drag.wire_id.is_some()
            && !cfg!(target_os = "linux")
        {
            self.native(json!({"cmd":"dragCancel", "drag":drag.tag}))?;
        }
        Ok(())
    }

    pub(super) fn cancel_drag(&mut self) -> Result<()> {
        self.clear_drag().and(self.drag_event(Event::DragCancel))
    }
}
