//! Isolated, one-purpose child per selected stream. Capture pipes carry JPEG
//! packets or PCM only. The playback pipe accepts only fixed-size PCM blocks.
use super::*;
use std::{
    io::{Read, Write},
    path::PathBuf,
    process::{Child, Stdio},
    thread,
};

pub(super) struct Worker {
    child: Child,
    playback: Option<Sender<Vec<u8>>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) fn path() -> PathBuf {
    let helper = crate::settings::helper();
    if !helper.is_absolute() {
        return PathBuf::new();
    }
    helper.with_file_name(if cfg!(windows) {
        "TwinDesk-media.exe"
    } else {
        "TwinDesk-media"
    })
}

fn start(args: &[&str]) -> std::io::Result<Worker> {
    let mut cmd = std::process::Command::new(path());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let child = cmd
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(Worker {
        child,
        playback: None,
    })
}

fn packet(reader: &mut impl Read, pcm: bool) -> Option<Vec<u8>> {
    let n = if pcm {
        BLOCK
    } else {
        let mut size = [0; 4];
        reader.read_exact(&mut size).ok()?;
        u32::from_le_bytes(size) as usize
    };
    if !(1..=MAX_BYTES).contains(&n) {
        return None;
    }
    let mut buf = vec![0; n];
    reader.read_exact(&mut buf).ok()?;
    Some(buf)
}

impl Worker {
    pub(super) fn list(tx: Sender<Sample>) -> std::io::Result<Self> {
        let mut worker = start(&["list"])?;
        let mut stdout = worker.child.stdout.take().unwrap();
        thread::spawn(move || {
            let items = packet(&mut stdout, false)
                .and_then(|bytes| serde_json::from_slice::<Vec<Source>>(&bytes).ok());
            let _ = tx.send(Sample::List(items));
        });
        Ok(worker)
    }

    pub(super) fn capture(
        id: String,
        source: &Source,
        tx: Sender<Sample>,
    ) -> std::io::Result<Self> {
        // The source is selected from our own list, never deserialized from a peer.
        let kind = match source.kind {
            Kind::Screen => "screen",
            Kind::Window => "window",
            Kind::Extend => "extend",
            Kind::Camera => "camera",
            Kind::Mic => "mic",
            Kind::Sound => "sound",
        };
        let pcm = source.kind.audio();
        let mut worker = start(&[kind, &source.key, &std::process::id().to_string()])?;
        let mut stdout = worker.child.stdout.take().unwrap();
        thread::spawn(move || {
            while let Some(bytes) = packet(&mut stdout, pcm) {
                if tx.send(Sample::Data(id.clone(), bytes)).is_err() {
                    return;
                }
            }
            let _ = tx.send(Sample::Failed(id));
        });
        Ok(worker)
    }

    pub(super) fn play(id: String, tx: Sender<Sample>) -> std::io::Result<Self> {
        let mut worker = start(&["play"])?;
        let mut pipe = worker.child.stdin.take().unwrap();
        let (output, input) = flume::bounded::<Vec<u8>>(4);
        worker.playback = Some(output);
        thread::spawn(move || {
            while let Ok(bytes) = input.recv() {
                if pipe.write_all(&bytes).is_err() {
                    let _ = tx.send(Sample::Failed(id));
                    break;
                }
            }
        });
        Ok(worker)
    }

    pub(super) fn write(&self, samples: Vec<u8>) {
        if let Some(tx) = &self.playback {
            let _ = tx.try_send(samples);
        }
    }

    pub(super) fn ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }
}
