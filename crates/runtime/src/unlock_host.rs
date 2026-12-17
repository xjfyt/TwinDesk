//! Windows: bind one Mac key to the authenticated peer and current console
//! user. Only the signed-in desktop has this worker. Setup needs two local
//! clicks; the wire and the input pipe cannot issue management commands.
use super::{State, Unlock, settings};
use anyhow::{Context, Result, ensure};
use aws_lc_rs::{
    rand::{SecureRandom, SystemRandom},
    signature,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use flume::{Receiver, Sender};
use serde_json::{Value, json};
use std::{
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use twindesk_input::{
    Command,
    professional::{self, Biometric},
};
use twindesk_session::link;
use zeroize::Zeroizing;

const TTL: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_secs(2);

pub(super) enum Request {
    Wire(Value),
    Local(Option<String>),
    Enabled(bool),
    Service(bool),
    Reply(Value),
}

fn field<'a>(m: &'a Value, name: &str, limit: usize) -> Result<&'a str> {
    m[name]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= limit && !s.chars().any(char::is_control))
        .context("生物识别消息无效")
}

fn valid(s: &str) -> bool {
    (8..=64).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn random() -> Result<Zeroizing<[u8; 32]>> {
    let mut bytes = Zeroizing::new([0; 32]);
    SystemRandom::new()
        .fill(&mut *bytes)
        .map_err(|_| anyhow::anyhow!("无法准备登记"))?;
    Ok(bytes)
}

struct Enrollment {
    rid: String,
    user: String,
    nonce: String,
    secret: Zeroizing<[u8; 32]>,
    start: Instant,
    prepared: Option<(String, tempfile::TempPath)>,
}

impl Enrollment {
    fn prepare(&mut self, m: &Value, peer: &str, name: &str) -> Result<()> {
        ensure!(
            self.start.elapsed() < TTL
                && self.prepared.is_none()
                && m["rid"] == self.rid
                && m["kind"] == "mac",
            "登记请求已失效"
        );
        let id = field(m, "key", 64)?;
        let public = field(m, "pub", 128)?;
        let sig = field(m, "sig", 128)?;
        let wrapped = field(m, "wrapped", 1000)?;
        let point = STANDARD.decode(public)?;
        ensure!(
            valid(id)
                && point.len() == 65
                && point[0] == 4
                && STANDARD.decode(wrapped)?.len() == 125,
            "Mac 密钥格式不正确"
        );
        let challenge = format!("twindesk-unlock-v1\n{}\n{}", self.user, self.nonce);
        signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, point)
            .verify(challenge.as_bytes(), &STANDARD.decode(sig)?)
            .map_err(|_| anyhow::anyhow!("Mac 签名不匹配"))?;
        let expires = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + 165;
        let data = Zeroizing::new(serde_json::to_vec(&json!({
            "user":self.user, "peer":peer, "name":name, "nonce":self.nonce, "sig":sig,
            "key":id, "pub":public, "kind":"mac", "wrapped":wrapped,
            "k":STANDARD.encode(*self.secret), "expires":expires,
        }))?);
        self.prepared = Some((
            id.to_owned(),
            link::stage_enrollment(&settings::profile_dir()?, &data)?,
        ));
        Ok(())
    }
}

struct Setup {
    key: String,
    rid: Option<String>,
    result: Receiver<Result<()>>,
    // Disconnecting drops the file, invalidating an outstanding local dialog.
    _stage: Option<tempfile::TempPath>,
}

struct Host<'a> {
    bus: &'a State,
    peer: String,
    name: String,
    wire: Sender<Value>,
    input: Sender<Command>,
    enabled: bool,
    online: bool,
    held: Option<String>,
    registered: Option<String>,
    locked: bool,
    next: Instant,
    enroll: Option<Enrollment>,
    setup: Option<Setup>,
    asking: Option<Instant>,
    challenge: Option<String>,
    signing: Option<String>,
}

impl Host<'_> {
    fn notice(&self, text: &str) {
        self.bus.edit(|v| v.unlock.notice = text.into());
    }

    fn send(&self, m: Value) {
        let _ = self.wire.send_timeout(m, Duration::from_millis(150));
    }

    fn service(&self, op: Biometric) {
        let _ = self.input.try_send(Command::Biometric(op));
    }

    fn active(&self) -> bool {
        let v = self.bus.view.lock().unwrap();
        self.online && self.enabled && v.via_service && v.settings.touch_id
    }

    fn key(&self) -> Option<&str> {
        self.registered
            .as_deref()
            .filter(|&k| self.active() && self.held.as_deref() == Some(k))
    }

    fn publish(&self) {
        let on = self.active();
        let key = self.key();
        self.service(Biometric::Reach(key.map(str::to_owned)));
        self.send(
            json!({"t":"unlock.state","on":on,"set":key.is_some(),"key":key,
            "locked":on && self.locked,"name":self.name}),
        );
        self.bus.edit(|v| {
            v.unlock.enrolled = self.registered.is_some();
            v.unlock.ready = on
                && (self.held.is_some() || self.registered.is_some())
                && self.setup.is_none()
                && self.enroll.as_ref().is_none_or(|e| e.prepared.is_some());
            v.unlock.request = self
                .enroll
                .as_ref()
                .and_then(|e| e.prepared.as_ref().map(|_| e.rid.clone()))
                .or_else(|| self.registered.as_ref().map(|key| format!("remove:{key}")));
        });
    }

    fn setup(
        &mut self,
        key: String,
        stage: Option<tempfile::TempPath>,
        rid: Option<String>,
    ) -> Result<()> {
        let path = stage.as_ref().map(|s| s.to_path_buf());
        let remove = rid.is_none().then(|| key.clone());
        let (tx, result) = flume::bounded(1);
        let state = self.bus.clone();
        {
            let mut v = state.view.lock().unwrap();
            ensure!(
                !v.professional.busy && !v.settings.driven && v.mode == twindesk_core::Mode::Home,
                "请在本机操作"
            );
            v.professional.busy = true;
        }
        thread::spawn(move || {
            let status = professional::manage_key(path.as_deref(), remove.as_deref());
            state.edit(|v| v.professional.busy = false);
            let _ = tx.try_send(status);
        });
        self.setup = Some(Setup {
            key,
            rid,
            result,
            _stage: stage,
        });
        self.notice("请在本机确认 Windows 提示…");
        self.publish();
        Ok(())
    }

    fn local(&mut self, confirm: Option<String>) -> Result<()> {
        let v = self.bus.view.lock().unwrap();
        ensure!(
            v.mode == twindesk_core::Mode::Home
                && !v.settings.driven
                && !v.professional.busy
                && !self.locked,
            "请先在本机收回控制"
        );
        let name = v.peer.clone().context("设备已断开")?;
        drop(v);
        ensure!(self.active() && self.setup.is_none(), "请先连接登录服务");
        if let Some(key) = self.registered.clone() {
            ensure!(confirm == Some(format!("remove:{key}")), "请重新确认移除");
            return self.setup(key, None, None);
        }
        if let Some(rid) = confirm {
            let mut e = self.enroll.take().context("登记已过期")?;
            ensure!(e.start.elapsed() < TTL && rid == e.rid, "请重新登记");
            let (key, stage) = e.prepared.take().context("请先在 Mac 确认")?;
            return self.setup(key, Some(stage), Some(rid));
        }
        ensure!(
            self.enroll.is_none() && self.held.is_some(),
            "请先在 Mac 上开启 Touch ID"
        );
        let e = Enrollment {
            rid: URL_SAFE_NO_PAD.encode(&random()?[..12]),
            nonce: URL_SAFE_NO_PAD.encode(*random()?),
            user: professional::account()?,
            secret: random()?,
            start: Instant::now(),
            prepared: None,
        };
        self.send(
            json!({"t":"unlock.enroll","rid":e.rid,"nonce":e.nonce,"user":e.user,
            "name":self.name,"wrap":STANDARD.encode(*e.secret)}),
        );
        self.enroll = Some(e);
        self.notice(&format!("请在「{name}」的通用设置中确认登记（60 秒内）"));
        self.publish();
        Ok(())
    }

    fn receive(&mut self, m: Value) -> Result<()> {
        match m["t"].as_str() {
            Some("unlock.hi") => {
                if m["on"] == false {
                    self.held = None;
                    self.enroll = None;
                    self.cancel_challenge();
                    self.notice("Mac 已关闭 Touch ID");
                    self.publish();
                    return Ok(());
                }
                let key = m["key"].as_str().unwrap_or("");
                if !key.is_empty() && !valid(key) {
                    return Ok(());
                }
                if self.held.as_deref() != Some(key) {
                    self.cancel_challenge();
                }
                self.held = Some(key.to_owned());
                self.publish();
            }
            _ if !self.active() => {}
            Some("unlock.key") if self.enroll.as_ref().is_some_and(|e| m["rid"] == e.rid) => {
                let name = self
                    .bus
                    .view
                    .lock()
                    .unwrap()
                    .peer
                    .clone()
                    .context("连接已中断")?;
                self.enroll
                    .as_mut()
                    .unwrap()
                    .prepare(&m, &self.peer, &name)?;
                self.notice("Mac 已确认。请在本机完成登记。");
                self.publish();
            }
            Some("unlock.no") if self.enroll.as_ref().is_some_and(|e| m["rid"] == e.rid) => {
                self.enroll = None;
                self.notice("对方已取消登记");
                self.publish();
            }
            Some("unlock.want")
                if self.asking.is_none()
                    && self.locked
                    && self.key().is_some_and(|k| m["key"] == k) =>
            {
                self.service(Biometric::Challenge(self.registered.clone().unwrap()));
                self.asking = Some(Instant::now());
            }
            Some("unlock.sign")
                if self.locked
                    && self.asking.is_some_and(|at| at.elapsed() < TTL)
                    && self.challenge.as_ref().is_some_and(|n| m["nonce"] == *n)
                    && self.key().is_some_and(|k| m["key"] == k) =>
            {
                let sig = field(&m, "sig", 128)?.to_owned();
                let secret = field(&m, "k", 64)?.to_owned();
                ensure!(STANDARD.decode(&secret)?.len() == 32, "解锁密钥格式无效");
                let nonce = self.challenge.take().unwrap();
                self.service(Biometric::Sign {
                    key: self.registered.clone().unwrap(),
                    nonce: nonce.clone(),
                    sig,
                    wrapped_key: secret,
                });
                self.signing = Some(nonce);
            }
            Some("unlock.no") if self.challenge.as_ref().is_some_and(|n| m["nonce"] == *n) => {
                let nonce = self.challenge.take().unwrap();
                self.service(Biometric::Decline(nonce));
                self.asking = None;
            }
            _ => {}
        }
        Ok(())
    }

    fn cancel_challenge(&mut self) {
        if let Some(nonce) = self.challenge.take() {
            self.service(Biometric::Decline(nonce));
        }
        self.asking = None;
        self.signing = None;
    }

    fn reply(&mut self, m: Value) {
        if !self.active() {
            return;
        }
        match m["id"].as_str() {
            Some("bio.info") => {
                let key = m["keys"]
                    .as_array()
                    .and_then(|keys| {
                        keys.iter().find(|k| {
                            k["peer"] == self.peer
                                && k["kind"] == "mac"
                                && k["id"].as_str().is_some_and(valid)
                        })
                    })
                    .and_then(|k| k["id"].as_str())
                    .map(str::to_owned);
                let locked = m["locked"] == true;
                if key != self.registered || self.locked != locked {
                    if key != self.registered || (!locked && self.signing.is_none()) {
                        self.cancel_challenge();
                    }
                    self.registered = key;
                    self.locked = locked;
                    self.publish();
                }
            }
            Some("bio.ask") if self.asking.is_some() && self.key().is_some() => {
                if m["ok"] == true
                    && let Some(nonce) = m["nonce"].as_str().filter(|n| valid(n))
                {
                    self.challenge = Some(nonce.into());
                    self.send(json!({"t":"unlock.ask","nonce":nonce,"user":m["user"],
                        "name":self.name,"why":"lock","wrapped":m["wrapped"]}));
                } else {
                    self.asking = None;
                    self.send(json!({"t":"unlock.done","ok":false}));
                }
            }
            Some("bio.sign") if self.signing.is_some() => {
                let nonce = self.signing.take();
                self.asking = None;
                self.send(
                    json!({"t":"unlock.done","nonce":nonce,"ok":m["ok"]==true,"how":"windows"}),
                );
                self.next = Instant::now();
            }
            _ => {}
        }
    }

    fn tick(&mut self) {
        if self
            .enroll
            .as_ref()
            .is_some_and(|e| e.start.elapsed() >= TTL)
        {
            if let Some(e) = self.enroll.take()
                && let Some((key, _)) = e.prepared
            {
                self.send(json!({"t":"unlock.saved","rid":e.rid,"key":key,"ok":false}));
            }
            self.notice("登记已过期");
            self.publish();
        }
        if self.asking.is_some_and(|t| t.elapsed() >= TTL) {
            self.cancel_challenge();
            self.send(json!({"t":"unlock.end","ok":false}));
        }
        if let Some(op) = &self.setup
            && let Ok(result) = op.result.try_recv()
        {
            if let Some(rid) = &op.rid {
                self.send(json!({"t":"unlock.saved","rid":rid,"key":op.key,"ok":result.is_ok()}));
            } else if result.is_ok() {
                self.send(json!({"t":"unlock.forget","key":op.key}));
            }
            match result {
                Ok(()) => self.notice(if op.rid.is_some() {
                    "已登记 Mac，可恢复对方控制权限"
                } else {
                    "已移除登记"
                }),
                Err(e) => self.notice(&e.to_string()),
            }
            self.setup = None;
            self.next = Instant::now();
            self.publish();
        }
        if self.next <= Instant::now() && self.active() {
            self.next = Instant::now() + POLL;
            self.service(Biometric::Info);
        }
    }
}

pub(super) fn run(
    peer: String,
    bus: &State,
    enabled: bool,
    commands: Receiver<Request>,
    wire: Sender<Value>,
    input: Sender<Command>,
) -> Result<()> {
    let name = bus.view.lock().unwrap().name.clone();
    let mut host = Host {
        bus,
        peer,
        name,
        wire,
        input,
        enabled,
        online: false,
        held: None,
        registered: None,
        locked: false,
        next: Instant::now(),
        enroll: None,
        setup: None,
        asking: None,
        challenge: None,
        signing: None,
    };
    while !commands.is_disconnected() && !host.wire.is_disconnected() {
        host.tick();
        let Ok(request) = commands.recv_timeout(Duration::from_millis(250)) else {
            continue;
        };
        let result = match request {
            Request::Wire(m) => host.receive(m),
            Request::Reply(m) => {
                host.reply(m);
                Ok(())
            }
            Request::Local(id) => host.local(id),
            Request::Enabled(_) | Request::Service(_) => {
                match request {
                    Request::Enabled(on) => host.enabled = on,
                    Request::Service(on) => host.online = on,
                    _ => unreachable!(),
                }
                if !host.active() {
                    host.registered = None;
                    host.locked = false;
                    host.enroll = None;
                    host.cancel_challenge();
                    host.setup = None;
                    bus.edit(|v| v.unlock = Unlock::default());
                }
                host.next = Instant::now();
                host.publish();
                Ok(())
            }
        };
        if let Err(error) = result {
            host.notice(&error.to_string())
        }
    }
    Ok(())
}
