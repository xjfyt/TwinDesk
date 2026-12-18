//! Isolated, one-purpose child per selected stream. Capture pipes carry JPEG
//! packets or PCM only. Outputs receive fixed-size PCM blocks or NV12 frames.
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
    video: Option<Sender<Arc<Frame>>>,
    profile: Option<Sender<u8>>,
    last_profile: Option<u8>,
    restore_on_close: bool,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if self.restore_on_close {
            if self.profile.take().is_some() {
                // The Windows temporary display helper owns a driver handle.
                // EOF starts its bounded cleanup even during PnP arrival. A
                // hard kill here could strand the display. Windows reaps the
                // process after both the handle and the helper have exited.
                return;
            }
            self.request_restore();
        }
        if self.video.take().is_some() || self.restore_on_close {
            // Give the writer a bounded opportunity to send black and close
            // the OBS mapping on EOF. Never wait indefinitely on a driver.
            let until = Instant::now()
                + Duration::from_millis(if self.restore_on_close { 280 } else { 180 });
            while Instant::now() < until {
                if self.ended() {
                    return;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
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
    spawn(&path(), args)
}

/// Local-only check for the disconnected media page. Run on a background
/// executor. The helper does not enumerate any window titles in this mode.
pub fn display_status() -> DisplayStatus {
    if !cfg!(windows) {
        return DisplayStatus::Unknown;
    }
    let Ok(mut worker) = start(&["display-status"]) else {
        return DisplayStatus::Unknown;
    };
    let until = Instant::now() + Duration::from_secs(4);
    while !worker.ended() {
        if Instant::now() >= until {
            return DisplayStatus::Unknown;
        }
        thread::sleep(Duration::from_millis(25));
    }
    packet(worker.child.stdout.as_mut().unwrap(), false)
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(DisplayStatus::Unknown)
}

fn spawn(program: &std::path::Path, args: &[&str]) -> std::io::Result<Worker> {
    let mut cmd = std::process::Command::new(program);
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
        video: None,
        profile: None,
        last_profile: None,
        restore_on_close: false,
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
    pub(super) fn move_window(
        source: &Source,
        target: &Source,
        token: Uuid,
        temporary: bool,
        tx: Sender<Sample>,
    ) -> std::io::Result<Self> {
        let command = if temporary { "move-temp" } else { "move" };
        let mut worker = start(&[command, &source.key, &target.key])?;
        worker.restore_on_close = temporary;
        let mut stdout = worker.child.stdout.take().unwrap();
        thread::spawn(move || {
            let result = match packet(&mut stdout, false).as_deref() {
                Some([1]) if temporary => {
                    if tx.send(Sample::Moved(token, MoveEvent::Held)).is_err() {
                        return;
                    }
                    match packet(&mut stdout, false).as_deref() {
                        Some([2]) => MoveEvent::Done,
                        Some([3]) => MoveEvent::Skipped,
                        _ => MoveEvent::Failed,
                    }
                }
                Some([1]) => MoveEvent::Done,
                _ => MoveEvent::Failed,
            };
            let _ = tx.send(Sample::Moved(token, result));
        });
        Ok(worker)
    }

    pub(super) fn request_restore(&mut self) {
        self.child.stdin.take();
    }

    pub(super) fn outputs(token: Uuid, tx: Sender<Sample>) -> std::io::Result<Option<Self>> {
        #[cfg(target_os = "linux")]
        {
            let mut devices = outputs::loopbacks();
            let Ok(mut worker) = spawn(
                std::path::Path::new("/usr/bin/pactl"),
                &["list", "short", "sinks"],
            ) else {
                tx.try_send(Sample::Outputs(token, Some(devices)))
                    .map_err(|_| std::io::ErrorKind::WouldBlock)?;
                return Ok(None);
            };
            let stdout = worker.child.stdout.take().unwrap();
            thread::spawn(move || {
                let mut list = Vec::new();
                if stdout.take(128 * 1024).read_to_end(&mut list).is_ok() {
                    devices.extend(outputs::pulse_targets(&list));
                }
                let _ = tx.send(Sample::Outputs(token, Some(devices)));
            });
            Ok(Some(worker))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let mut worker = start(&["outputs"])?;
            let mut stdout = worker.child.stdout.take().unwrap();
            thread::spawn(move || {
                let items = packet(&mut stdout, false)
                    .and_then(|bytes| serde_json::from_slice::<Vec<Source>>(&bytes).ok());
                let _ = tx.send(Sample::Outputs(token, items));
            });
            Ok(Some(worker))
        }
    }

    pub(super) fn route(id: Uuid, device: &Source, tx: Sender<Sample>) -> std::io::Result<Self> {
        #[cfg(target_os = "linux")]
        let mut worker = match device.kind {
            Kind::Camera if outputs::loopbacks().contains(device) => spawn(
                std::path::Path::new("/usr/bin/ffmpeg"),
                &[
                    "-nostdin",
                    "-loglevel",
                    "error",
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "nv12",
                    "-video_size",
                    "1280x720",
                    "-framerate",
                    "10",
                    "-i",
                    "pipe:0",
                    "-pix_fmt",
                    "yuv420p",
                    "-f",
                    "v4l2",
                    &device.key,
                ],
            )?,
            Kind::Mic => spawn(
                std::path::Path::new("/usr/bin/pacat"),
                &[
                    "--playback",
                    "--raw",
                    "--rate=48000",
                    "--channels=2",
                    "--format=s16le",
                    "--latency-msec=40",
                    &format!("--device={}", device.key),
                ],
            )?,
            _ => return Err(std::io::ErrorKind::NotFound.into()),
        };
        #[cfg(not(target_os = "linux"))]
        let mut worker = match device.kind {
            Kind::Camera if cfg!(windows) && device.key == "obs" => {
                start(&["route-camera", "obs"])?
            }
            Kind::Mic => start(&["route-mic", &device.key])?,
            _ => return Err(std::io::ErrorKind::NotFound.into()),
        };
        if device.kind.audio() {
            return Ok(worker.audio_pipe(id, tx));
        }
        let mut pipe = worker.child.stdin.take().unwrap();
        let (output, input) = flume::bounded::<Arc<Frame>>(1);
        worker.video = Some(output);
        thread::spawn(move || {
            while let Ok(frame) = input.recv() {
                if input.is_disconnected() {
                    break;
                }
                let bytes = outputs::nv12(&frame);
                if input.is_disconnected() {
                    break;
                }
                if pipe.write_all(&bytes).is_err() {
                    let _ = tx.send(Sample::Failed(id));
                    return;
                }
            }
            #[cfg(target_os = "linux")]
            {
                let mut blank = vec![128; 1280 * 720 * 3 / 2];
                blank[..1280 * 720].fill(16);
                let _ = pipe.write_all(&blank);
            }
        });
        Ok(worker)
    }

    pub(super) fn video(&self, frame: Arc<Frame>) {
        if let Some(tx) = &self.video {
            let _ = tx.try_send(frame);
        }
    }

    pub(super) fn list(token: Uuid, tx: Sender<Sample>) -> std::io::Result<Self> {
        let mut worker = start(&["list"])?;
        let mut stdout = worker.child.stdout.take().unwrap();
        thread::spawn(move || {
            let items = packet(&mut stdout, false)
                .and_then(|bytes| serde_json::from_slice::<SourceList>(&bytes).ok());
            let _ = tx.send(Sample::List(token, items));
        });
        Ok(worker)
    }

    pub(super) fn capture(id: Uuid, source: &Source, tx: Sender<Sample>) -> std::io::Result<Self> {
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
        worker.restore_on_close = source.requests_display();
        if !pcm {
            let mut pipe = worker.child.stdin.take().unwrap();
            let (profile, changes) = flume::bounded::<u8>(2);
            worker.profile = Some(profile);
            thread::spawn(move || {
                while let Ok(tier) = changes.recv() {
                    if pipe.write_all(&[tier]).is_err() {
                        return;
                    }
                }
            });
        }
        let mut stdout = worker.child.stdout.take().unwrap();
        thread::spawn(move || {
            while let Some(bytes) = packet(&mut stdout, pcm) {
                // Never let the pipe accumulate stale frames when the media
                // worker is backlogged. Life-cycle events still use send.
                if tx
                    .try_send(Sample::Data(id, bytes, Instant::now()))
                    .is_err()
                    && tx.is_disconnected()
                {
                    return;
                }
            }
            let _ = tx.send(Sample::Failed(id));
        });
        Ok(worker)
    }

    pub(super) fn play(id: Uuid, tx: Sender<Sample>) -> std::io::Result<Self> {
        Ok(start(&["play"])?.audio_pipe(id, tx))
    }

    fn audio_pipe(mut self, id: Uuid, tx: Sender<Sample>) -> Self {
        let mut pipe = self.child.stdin.take().unwrap();
        let (output, input) = flume::bounded::<Vec<u8>>(4);
        self.playback = Some(output);
        thread::spawn(move || {
            while let Ok(bytes) = input.recv() {
                if pipe.write_all(&bytes).is_err() {
                    let _ = tx.send(Sample::Failed(id));
                    break;
                }
            }
        });
        self
    }

    pub(super) fn write(&self, samples: Vec<u8>) -> bool {
        self.playback
            .as_ref()
            .is_some_and(|tx| tx.try_send(samples).is_ok())
    }

    pub(super) fn quality(&mut self, tier: u8) {
        // Retry a dropped profile change on the next statistics tick.
        if self.last_profile != Some(tier)
            && let Some(profile) = &self.profile
            && profile.try_send(tier).is_ok()
        {
            self.last_profile = Some(tier);
        }
    }

    pub(super) fn ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }
}
