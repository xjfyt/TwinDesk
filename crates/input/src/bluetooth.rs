//! Optional auxiliary lane for an already authenticated desktop session.
//! Only a public rendezvous tag goes over the air. Fresh contributions travel
//! on the paired connection, never via discovery, helper arguments or disk.
use super::{Mode, Worker};
use anyhow::{Context, Result, ensure};
use aws_lc_rs::{
    aead::{self, Aad, LessSafeKey, Nonce, UnboundKey},
    digest::{SHA256, digest},
    hkdf::{HKDF_SHA256, Salt},
    rand::{SecureRandom, SystemRandom},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use zeroize::{Zeroize, Zeroizing};

const MAX: usize = 4096;
const TIMEOUT: Duration = Duration::from_secs(18);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Bluetooth {
    #[default]
    Off,
    Waiting,
    Connecting,
    Ready,
    Failed,
}

struct Offer {
    secret: [u8; 32],
    mac: bool,
}

impl Drop for Offer {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

impl Offer {
    fn tag(&self) -> String {
        B64.encode(&digest(&SHA256, &self.secret).as_ref()[..12])
    }
}

struct Cipher {
    key: LessSafeKey,
    seq: u64,
}

impl Cipher {
    fn next(&mut self) -> Result<Nonce> {
        self.seq = self.seq.checked_add(1).context("蓝牙序号已用尽")?;
        let mut nonce = [0; 12];
        nonce[4..].copy_from_slice(&self.seq.to_be_bytes());
        Ok(Nonce::assume_unique_for_key(nonce))
    }
}

struct Stream {
    host: bool,
    tag: String,
    dev: Option<String>,
    tx: Cipher,
    rx: Cipher,
    bytes: Vec<u8>,
    queued: usize,
    started: Instant,
    proved: bool,
}

impl Stream {
    fn new(local: &Offer, peer: &Offer) -> Result<Self> {
        ensure!(
            !(local.mac && peer.mac) && local.secret != peer.secret,
            "蓝牙需要一端使用 Windows"
        );
        let host = local.mac || (!peer.mac && local.secret < peer.secret);
        let (server, client) = if host { (local, peer) } else { (peer, local) };
        let prk = Salt::new(HKDF_SHA256, &server.secret).extract(&client.secret);
        let derive = |host: bool| -> Result<Cipher> {
            let mut key = Zeroizing::new([0; 32]);
            prk.expand(&[b"TwinDesk BLE input v1", &[host as u8]], HKDF_SHA256)
                .ok()
                .context("蓝牙密钥派生失败")?
                .fill(key.as_mut())
                .ok()
                .context("蓝牙密钥派生失败")?;
            let key = UnboundKey::new(&aead::AES_256_GCM, key.as_ref())
                .ok()
                .context("蓝牙密钥无效")?;
            Ok(Cipher {
                key: LessSafeKey::new(key),
                seq: 0,
            })
        };
        Ok(Self {
            host,
            tag: server.tag(),
            dev: None,
            tx: derive(host)?,
            rx: derive(!host)?,
            bytes: Vec::new(),
            queued: 0,
            started: Instant::now(),
            proved: false,
        })
    }

    // GATT transports an ordered stream, not whole messages. Authenticate the
    // length as well as the body. A gap or duplicate retires both cipher states.
    fn seal(&mut self, message: &Value) -> Result<Value> {
        let dev = self.dev.as_ref().context("蓝牙尚未连接")?;
        let mut body = serde_json::to_vec(message)?;
        let length = body.len() + 16;
        ensure!(
            length <= MAX && self.queued + length + 2 <= MAX * 2,
            "蓝牙发送拥堵"
        );
        let prefix = (length as u16).to_be_bytes();
        let nonce = self.tx.next()?;
        let tag = self
            .tx
            .key
            .seal_in_place_separate_tag(nonce, Aad::from(prefix), &mut body)
            .ok()
            .context("蓝牙加密失败")?;
        let data = [prefix.as_slice(), &body, tag.as_ref()].concat();
        self.queued += data.len();
        Ok(json!({"cmd":"bleSend","dev":dev,"data":B64.encode(data)}))
    }

    fn receive(&mut self, data: &str) -> Result<Vec<Value>> {
        ensure!(data.len() <= 16384, "蓝牙分片过大");
        self.bytes.extend(B64.decode(data)?);
        let mut messages = Vec::new();
        let mut start = 0;
        while self.bytes.len() >= start + 2 {
            let prefix = [self.bytes[start], self.bytes[start + 1]];
            let length = u16::from_be_bytes(prefix) as usize;
            ensure!(
                (17..=MAX).contains(&length) && messages.len() < 128,
                "蓝牙帧长度无效"
            );
            let end = start + 2 + length;
            if end > self.bytes.len() {
                break;
            }
            let nonce = self.rx.next()?;
            let plain = self
                .rx
                .key
                .open_in_place(nonce, Aad::from(prefix), &mut self.bytes[start + 2..end])
                .ok()
                .context("蓝牙帧认证失败")?;
            messages.push(serde_json::from_slice(plain)?);
            start = end;
        }
        self.bytes.drain(..start);
        Ok(messages)
    }
}

#[derive(Default)]
pub(super) struct Lane {
    local: Option<Offer>,
    remote: Option<Offer>,
    stream: Option<Stream>,
}

impl Lane {
    pub fn expired(&self) -> bool {
        self.stream
            .as_ref()
            .is_some_and(|s| !s.proved && s.started.elapsed() >= TIMEOUT)
    }
}

impl Worker {
    pub(super) fn bluetooth(&mut self, enabled: bool) -> Result<()> {
        if !enabled {
            return self.end_bluetooth(false);
        }
        if self.ble.local.is_some()
            || !self.ready()
            || !self.ordinary_desktop()
            || self.path.is_none()
            || self.route.is_some()
            || cfg!(target_os = "linux")
        {
            return Ok(());
        }
        let mut secret = [0; 32];
        SystemRandom::new()
            .fill(&mut secret)
            .ok()
            .context("无法生成蓝牙会话密钥")?;
        self.send(json!({"t":"kvm.ble","offer":B64.encode(secret),"os":super::OS}))?;
        self.ble.local = Some(Offer {
            secret,
            mac: cfg!(target_os = "macos"),
        });
        self.pair_bluetooth()
    }

    pub(super) fn ble_offer(&mut self, message: &Value) -> Result<()> {
        if self.path.is_none() || cfg!(target_os = "linux") {
            return Ok(());
        }
        if message["off"] == true {
            self.ble.remote = None;
            if self.ble.stream.is_some() {
                self.end_bluetooth(false)?;
            }
            return Ok(());
        }
        if self.ble.remote.is_some() || !matches!(message["os"].as_str(), Some("mac" | "win")) {
            return Ok(());
        }
        let Some(secret) = message["offer"]
            .as_str()
            .filter(|s| s.len() == 44)
            .and_then(|s| B64.decode(s).ok())
            .and_then(|s| s.try_into().ok())
        else {
            return Ok(());
        };
        self.ble.remote = Some(Offer {
            secret,
            mac: message["os"] == "mac",
        });
        if self.ble.local.is_some() {
            self.pair_bluetooth()?;
        }
        Ok(())
    }

    fn pair_bluetooth(&mut self) -> Result<()> {
        if let (Some(local), Some(peer)) = (&self.ble.local, &self.ble.remote) {
            let Ok(stream) = Stream::new(local, peer) else {
                return self.end_bluetooth(true);
            };
            let command = if stream.host {
                json!({"cmd":"bleStart","info":stream.tag,"id":"bleStart"})
            } else {
                json!({"cmd":"bleScan","on":true})
            };
            self.ble.stream = Some(stream);
            self.native(command)?;
            self.controls.bluetooth = Bluetooth::Connecting;
        } else {
            self.controls.bluetooth = Bluetooth::Waiting;
        }
        self.publish_controls();
        Ok(())
    }

    pub(super) fn end_bluetooth(&mut self, failed: bool) -> Result<()> {
        let active = self.ble.local.take().is_some();
        let mut result = Ok(());
        if self.route.as_ref().is_some_and(|r| r.bluetooth) {
            result = self.home(true, None);
        }
        if let Some(stream) = self.ble.stream.take() {
            if stream.host {
                result = result.and(self.native(json!({"cmd":"bleStop"})));
            } else {
                result = result.and(self.native(json!({"cmd":"bleScan","on":false})));
                if let Some(dev) = stream.dev {
                    result = result.and(self.native(json!({"cmd":"bleClose","dev":dev})));
                }
            }
        }
        if active {
            result = result.and(self.send(json!({"t":"kvm.ble","off":true})));
        }
        self.controls.bluetooth = if failed {
            Bluetooth::Failed
        } else {
            Bluetooth::Off
        };
        self.publish_controls();
        result
    }

    pub(super) fn routed_event(&mut self, message: Value) -> Result<()> {
        let Some(route) = &self.route else {
            return Ok(());
        };
        if !route.bluetooth {
            return self.send(message);
        }
        let packet = self.ble.stream.as_mut().and_then(|s| s.seal(&message).ok());
        match packet {
            Some(packet) => self.native(packet),
            None => self.end_bluetooth(true),
        }
    }

    pub(super) fn ble_event(&mut self, message: &Value) -> Result<()> {
        let Some(stream) = &mut self.ble.stream else {
            return Ok(());
        };
        let kind = message["event"].as_str().unwrap_or_default();
        if (message["id"] == "bleStart" && message["ok"] != true)
            || (kind == "ble.state"
                && matches!(
                    message["state"].as_str(),
                    Some("off" | "unsupported" | "unauthorized")
                ))
        {
            return self.end_bluetooth(true);
        }
        let Some(dev) = message["dev"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 512)
        else {
            return Ok(());
        };
        if stream.dev.is_none() {
            if kind == "ble.found" && !stream.host && message["info"] == stream.tag {
                stream.dev = Some(dev.to_owned());
                self.native(json!({"cmd":"bleScan","on":false}))?;
                return self.native(json!({"cmd":"bleOpen","dev":dev,"hello":"{}"}));
            }
            // Only the authenticated probe below establishes trust. Do not let
            // an unrelated hello or open select the device.
            if stream.host && kind == "ble.data" {
                stream.dev = Some(dev.to_owned());
            } else {
                return Ok(());
            }
        }
        if stream.dev.as_deref() != Some(dev) {
            return Ok(());
        }
        match kind {
            "ble.opened" if !stream.host && !stream.proved => {
                let probe = stream.seal(&json!({"t":"probe"}))?;
                self.native(probe)?;
            }
            "ble.close" | "ble.gone" => return self.end_bluetooth(true),
            "ble.sent" => {
                stream.queued = stream
                    .queued
                    .saturating_sub(message["bytes"].as_u64().unwrap_or(0) as usize);
            }
            "ble.data" => {
                let Ok(messages) = stream.receive(message["data"].as_str().unwrap_or_default())
                else {
                    return self.end_bluetooth(true);
                };
                for frame in messages {
                    let Some(stream) = &mut self.ble.stream else {
                        break;
                    };
                    let t = frame["t"].as_str().unwrap_or_default();
                    if !stream.proved {
                        if t != "probe" {
                            return self.end_bluetooth(true);
                        }
                        stream.proved = true;
                        if stream.host {
                            let probe = stream.seal(&json!({"t":"probe"}))?;
                            self.native(json!({"cmd":"bleHold","advertise":false}))?;
                            self.native(probe)?;
                        }
                        self.controls.bluetooth = Bluetooth::Ready;
                        self.publish_controls();
                    } else if self.route.as_ref().is_some_and(|r| {
                        r.bluetooth
                            && (t == "kvm.keepalive"
                                || (r.mode == Mode::Driven
                                    && (t.starts_with("k.") || t == "kvm.caps")))
                    }) {
                        self.wire_from(frame, true)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[test]
fn fragments_are_ordered_authenticated_and_directional() {
    let a = Offer {
        secret: [1; 32],
        mac: false,
    };
    let b = Offer {
        secret: [2; 32],
        mac: false,
    };
    let mut sender = Stream::new(&a, &b).unwrap();
    sender.dev = Some("test".into());
    let mut receiver = Stream::new(&b, &a).unwrap();
    let frame = json!({"t":"k.mm", "dx":5, "dy":-7});
    let encoded = sender.seal(&frame).unwrap();
    let data = encoded["data"].as_str().unwrap();
    let bytes = B64.decode(data).unwrap();
    assert!(
        receiver
            .receive(&B64.encode(&bytes[..3]))
            .unwrap()
            .is_empty()
    );
    assert_eq!(receiver.receive(&B64.encode(&bytes[3..])).unwrap(), [frame]);
    assert!(receiver.receive(data).is_err());
    assert!(sender.receive(data).is_err());
}
