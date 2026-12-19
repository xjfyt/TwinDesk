//! A one-frame window. The tablet never receives another credit until
//! this worker has decoded the previous frame. No local capture or storage.
use super::media::{Frame, decode_frame};
use flume::{Receiver, Sender};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    #[default]
    Off,
    Waiting,
    Streaming,
    Denied,
    Error,
    Timeout,
    Ended,
}

#[derive(Clone, Default)]
pub struct View {
    pub status: Status,
    pub frame: Option<Arc<Frame>>,
    pub interval_ms: u32,
    ticket: Option<Uuid>,
}

pub struct Action {
    ticket: Option<Uuid>,
    owner: Option<Receiver<()>>,
}
impl Action {
    pub(crate) fn stop(&self) -> bool {
        self.owner.is_none()
    }
}

impl View {
    pub fn active(&self) -> bool {
        self.ticket.is_some()
    }
    pub fn request(&self) -> (Action, Sender<()>) {
        let (tx, rx) = flume::bounded(0);
        (
            Action {
                ticket: self.ticket,
                owner: Some(rx),
            },
            tx,
        )
    }
    pub fn stop(&self) -> Action {
        Action {
            ticket: self.ticket,
            owner: None,
        }
    }
}

pub(crate) struct Packet {
    ticket: Uuid,
    seq: u64,
    encoded: String,
}
pub(crate) struct Decoded {
    ticket: Uuid,
    seq: u64,
    image: Option<Arc<Frame>>,
}

pub(crate) fn decode(rx: Receiver<Packet>, tx: Sender<Decoded>) {
    while let Ok(p) = rx.recv() {
        let mut data = p.encoded.into_bytes();
        let image = base64_simd::STANDARD
            .decode_inplace(&mut data)
            .ok()
            .and_then(|bytes| decode_frame(bytes, 960, 960))
            .map(Arc::new);
        if tx
            .send(Decoded {
                ticket: p.ticket,
                seq: p.seq,
                image,
            })
            .is_err()
        {
            break;
        }
    }
}

#[derive(Default)]
pub(crate) struct Preview {
    pub view: View,
    pub owner: Option<Receiver<()>>,
    pub deadline: Option<Instant>,
    decoding: Option<u64>,
    received: u64,
    ack: Option<Value>,
}

impl Preview {
    pub fn close(&mut self, tx: &Sender<Value>, status: Status) -> anyhow::Result<()> {
        let Some(ticket) = self.view.ticket else {
            return Ok(());
        };
        *self = Self::default();
        self.view.status = status;
        // If revocation cannot enter the wire, end the isolated tablet session.
        tx.try_send(json!({"t":"td.preview.close","id":ticket.simple().to_string()}))?;
        Ok(())
    }
    pub fn act(&mut self, a: Action, tx: &Sender<Value>) -> anyhow::Result<()> {
        if a.ticket != self.view.ticket {
            return Ok(());
        }
        let Some(owner) = a.owner else {
            return self.close(tx, Status::Off);
        };
        if self.view.active() || owner.is_disconnected() {
            return Ok(());
        }
        let ticket = Uuid::new_v4();
        if tx
            .try_send(json!({"t":"td.preview.open","id":ticket.simple().to_string()}))
            .is_err()
        {
            self.view.status = Status::Error;
            return Ok(());
        }
        self.view.ticket = Some(ticket);
        self.view.status = Status::Waiting;
        self.owner = Some(owner);
        self.deadline = Some(Instant::now() + Duration::from_secs(60));
        Ok(())
    }

    pub fn incoming(
        &mut self,
        mut m: Value,
        work: &Sender<Packet>,
        tx: &Sender<Value>,
    ) -> anyhow::Result<bool> {
        let Some(ticket) = self.view.ticket else {
            return Ok(false);
        };
        if m["id"] != ticket.simple().to_string() {
            return Ok(false);
        }
        if m["t"] == "td.preview.state" {
            match m["state"].as_str() {
                Some("started") => {
                    self.deadline = Some(Instant::now() + Duration::from_secs(15));
                    if self.view.status == Status::Streaming {
                        return Ok(false);
                    }
                    self.view.status = Status::Streaming;
                }
                Some(status @ ("ended" | "denied" | "error")) => {
                    *self = Self::default();
                    self.view.status = match status {
                        "denied" => Status::Denied,
                        "error" => Status::Error,
                        _ => Status::Ended,
                    };
                }
                _ => return Ok(false),
            }
            return Ok(true);
        }
        if m["t"] != "td.preview.frame" || self.view.status != Status::Streaming {
            return Ok(false);
        }
        let Some(seq) = m["seq"].as_u64().filter(|s| *s > self.received) else {
            return Ok(false);
        };
        let Value::String(encoded) = m["data"].take() else {
            return Ok(false);
        };
        if self.decoding.is_some()
            || self.ack.is_some()
            || encoded.len() > 256 * 1024
            || work
                .try_send(Packet {
                    ticket,
                    seq,
                    encoded,
                })
                .is_err()
        {
            self.close(tx, Status::Error)?;
            return Ok(true);
        }
        self.received = seq;
        self.decoding = Some(seq);
        self.deadline = Some(Instant::now() + Duration::from_secs(15));
        Ok(false)
    }

    pub fn flush(&mut self, tx: &Sender<Value>) -> anyhow::Result<()> {
        if let Some(ack) = self.ack.take() {
            match tx.try_send(ack) {
                Ok(()) => {}
                Err(flume::TrySendError::Full(m)) => self.ack = Some(m),
                Err(flume::TrySendError::Disconnected(_)) => anyhow::bail!("平板连接已关闭"),
            }
        }
        Ok(())
    }

    pub fn decoded(
        &mut self,
        d: Decoded,
        tx: &Sender<Value>,
        pressure: u8,
    ) -> anyhow::Result<bool> {
        if Some(d.ticket) != self.view.ticket || self.decoding != Some(d.seq) {
            return Ok(false);
        }
        self.decoding = None;
        if d.image.is_none() {
            self.close(tx, Status::Error)?;
        } else {
            let delay = match pressure {
                0 => 200,
                1 => 600,
                _ => 1200,
            };
            self.view.frame = d.image;
            self.view.interval_ms = delay;
            self.ack = Some(
                json!({"t":"td.preview.ack","id":d.ticket.simple().to_string(),"seq":d.seq,"delay":delay}),
            );
            self.flush(tx)?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};

    fn jpeg(width: u32) -> String {
        let mut data = Vec::new();
        JpegEncoder::new(&mut data)
            .encode(
                &vec![120; 3 * width as usize],
                width,
                1,
                ExtendedColorType::Rgb8,
            )
            .unwrap();
        base64_simd::STANDARD.encode_to_string(&data)
    }
    fn process(packet: Packet) -> Decoded {
        let (tx, rx) = flume::bounded(1);
        tx.send(packet).unwrap();
        drop(tx);
        let (done, result) = flume::bounded(1);
        decode(rx, done);
        result.try_recv().unwrap()
    }
    #[test]
    fn decoder_limits_dimensions_and_rejects_invalid_data() {
        for (encoded, valid) in [
            (jpeg(960), true),
            (jpeg(961), false),
            ("??".into(), false),
            ("AQID".into(), false),
        ] {
            let frame = process(Packet {
                ticket: Uuid::new_v4(),
                seq: 1,
                encoded,
            });
            assert_eq!(frame.image.is_some(), valid);
        }
    }
    #[test]
    fn only_the_active_lease_can_receive_frames_and_ack_after_decode() -> anyhow::Result<()> {
        let (tx, rx) = flume::bounded(1);
        let (work, packets) = flume::bounded(1);
        let mut p = Preview::default();
        let (request, owner) = p.view.request();
        p.act(request, &tx)?;
        let id = rx.try_recv()?["id"].clone();
        let mut frame = json!({"t":"td.preview.frame","id":id,"seq":1,"data":jpeg(8)});
        assert!(!p.incoming(frame.clone(), &work, &tx)?);
        assert!(!p.incoming(
            json!({"t":"td.preview.state","id":"ab".repeat(16),"state":"started"}),
            &work,
            &tx
        )?);
        assert!(packets.is_empty());
        let started = json!({"t":"td.preview.state","id":id,"state":"started"});
        assert!(p.incoming(started.clone(), &work, &tx)?);
        assert!(!p.incoming(started, &work, &tx)?);
        for (seq, pressure, delay) in [(1, 0, 200), (2, 1, 600), (3, 2, 1200), (4, 0, 200)] {
            frame["seq"] = seq.into();
            assert!(!p.incoming(frame.clone(), &work, &tx)?);
            let result = process(packets.try_recv()?);
            assert!(!p.incoming(frame.clone(), &work, &tx)? && packets.is_empty());
            assert!(rx.is_empty());
            tx.try_send(Value::Null)?;
            assert!(p.decoded(result, &tx, pressure)?);
            assert!(rx.try_recv()?.is_null());
            p.flush(&tx)?;
            assert_eq!(
                rx.try_recv()?,
                json!({"t":"td.preview.ack","id":id,"seq":seq,"delay":delay})
            );
            assert!(p.view.frame.is_some());
        }
        frame["seq"] = 5.into();
        p.incoming(frame, &work, &tx)?;
        let late = process(packets.try_recv()?);
        drop(owner);
        assert!(p.owner.as_ref().unwrap().is_disconnected());
        p.close(&tx, Status::Off)?;
        assert_eq!(rx.try_recv()?["id"], id);
        let (request, _owner) = p.view.request();
        p.act(request, &tx)?;
        assert_ne!(rx.try_recv()?["id"], id);
        assert!(!p.decoded(late, &tx, 0)? && rx.is_empty() && p.view.frame.is_none());
        Ok(())
    }
    #[test]
    fn abandoned_requests_and_overlapping_frames_do_not_keep_capture_alive() -> anyhow::Result<()> {
        let (tx, rx) = flume::bounded(1);
        let (work, _packets) = flume::bounded(1);
        let mut p = Preview::default();
        let (request, owner) = p.view.request();
        drop(owner);
        p.act(request, &tx)?;
        assert!(rx.is_empty());
        let (request, owner) = p.view.request();
        p.act(request, &tx)?;
        let id = rx.try_recv()?["id"].clone();
        p.incoming(
            json!({"t":"td.preview.state","id":id,"state":"started"}),
            &work,
            &tx,
        )?;
        for seq in 1..=2 {
            p.incoming(
                json!({"t":"td.preview.frame","id":id,"seq":seq,"data":jpeg(2)}),
                &work,
                &tx,
            )?;
        }
        assert!(owner.is_disconnected() && !p.view.active());
        assert_eq!(rx.try_recv()?["t"], "td.preview.close");
        Ok(())
    }
}
