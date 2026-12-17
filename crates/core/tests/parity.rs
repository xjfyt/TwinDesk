use std::{fs, path::Path};
use twindesk_core::{
    clipboard::{Latest, Stamp},
    transfer::{Frame, Incoming, drag_path, stream},
};

#[test]
fn clipboard_causality_legacy_and_echo() {
    let mut win = Latest::new("win".into());
    let mut mac = Latest::new("mac".into());
    let a = win.copied(20000);
    assert!(mac.accept(10000, Some(a.clone()), None));
    let b = mac.copied(10001);
    assert!(b.ts > a.ts);
    assert!(win.accept(20001, Some(b.clone()), None));
    assert!(!mac.accept(10002, Some(b), None));
    assert!(!mac.accept(10003, Some(a), None));
    assert!(mac.accept(30000, None, None));
    assert!(!mac.accept(30001, Some(win.copied(21000)), None));
    assert!(mac.accept(30002, Some(win.copied(29999)), None));
    assert!(mac.accept(
        30003,
        Some(Stamp {
            ts: 999999999,
            o: "win".into()
        }),
        None
    ));
    assert_eq!(mac.copied(30004).ts, 630004);
}

#[test]
fn chunk_transfer_is_atomic_and_handles_empty_and_partial_final_chunks() {
    for length in [0, 65536, 160001] {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("文档.bin");
        let content: Vec<u8> = (0..length).map(|n| n as u8).collect();
        let mut incoming = Some(Incoming::start("id".into(), length, target.clone()).unwrap());
        stream(content.as_slice(), "id", length, |frame| {
            assert!(!target.exists());
            let bytes = serde_json::to_vec(&frame)?;
            incoming = incoming
                .take()
                .unwrap()
                .receive(serde_json::from_slice(&bytes)?)?;
            Ok(())
        })
        .unwrap();
        assert!(incoming.is_none());
        assert_eq!(fs::read(target).unwrap(), content);
    }
}

#[test]
fn cancelled_or_unverified_transfer_leaves_no_files_and_never_overwrites() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("data");
    let start = || Incoming::start("test".into(), 3, target.clone()).unwrap();
    let chunk = |seq| {
        serde_json::from_value(serde_json::json!({
            "t":"file.chunk","id":"test","seq":seq,"data":"YWJj"
        }))
        .unwrap()
    };
    let end = |digest: &str| Frame::End {
        id: "test".into(),
        sha256: digest.into(),
    };
    let valid = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert!(start().receive(chunk(1)).is_err());
    assert!(start().receive(end(valid)).is_err());
    let partial = || start().receive(chunk(0)).unwrap().unwrap();
    drop(partial());
    assert!(partial().receive(end("bad")).is_err());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    fs::write(&target, "existing").unwrap();
    assert!(partial().receive(end(valid)).is_err());
    assert_eq!(fs::read_to_string(target).unwrap(), "existing");
}

#[test]
fn drag_paths_do_not_escape_the_manifest_root() {
    assert_eq!(
        drag_path("照片/1.png").unwrap(),
        Path::new("照片").join("1.png")
    );
    for path in [
        "/a",
        "C:/a",
        "../a",
        "a/../b",
        "a//b",
        "a\\b",
        "d/name:stream",
        "a/\0b",
    ] {
        assert!(drag_path(path).is_err());
    }
}
