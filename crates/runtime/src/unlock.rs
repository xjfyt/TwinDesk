//! The Mac side of TwinDesk 3.3.5's unlock protocol. A remote frame alone
//! never opens a Touch ID dialog. Only a locally requested challenge may sign.
use super::{State, Unlock, settings};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use flume::{Receiver, Sender};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};
use twindesk_input::touch_id::Signer;

const INDEX: &str = "touch-id.json";
const TTL: Duration = Duration::from_secs(60);

pub(super) enum Request {
    Wire(Value),
    Local(Option<String>),
    Decline(String),
    Enabled(bool),
}

fn read(dir: &Path) -> Option<(String, String)> {
    let path = dir.join(INDEX);
    if fs::symlink_metadata(&path).ok()?.len() > 2048 {
        return None;
    }
    let (peer, key): (String, String) = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    key.strip_prefix("rust-")
        .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))?;
    Some((peer, key))
}

pub(super) fn forget(dir: &Path) {
    if let Some((_, key)) = read(dir) {
        let _ = fs::remove_file(dir.join(INDEX));
        std::thread::spawn(move || {
            if let Ok(signer) = Signer::open(&settings::helper()) {
                let _ = signer.remove(&key);
            }
        });
    }
}

fn field<'a>(m: &'a Value, key: &str, n: usize) -> Result<&'a str> {
    m[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= n && !s.chars().any(char::is_control))
        .context("对方的解锁请求无效")
}

fn challenge(m: &Value) -> Result<String> {
    let user = field(m, "user", 128)?;
    let nonce = field(m, "nonce", 80)?;
    ensure!(
        nonce.len() >= 32
            && nonce
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
        "解锁请求无效"
    );
    Ok(STANDARD.encode(format!("twindesk-unlock-v1\n{user}\n{nonce}")))
}

struct Pending {
    rid: String,
    key: String,
    until: Instant,
}

pub(super) fn run(
    peer: String,
    bus: &State,
    enabled: bool,
    commands: Receiver<Request>,
    wire: Sender<Value>,
) -> Result<()> {
    let dir = settings::profile_dir()?;
    serve(&dir, peer, bus, enabled, commands, wire)
}

fn serve(
    dir: &Path,
    peer: String,
    bus: &State,
    mut enabled: bool,
    commands: Receiver<Request>,
    wire: Sender<Value>,
) -> Result<()> {
    let mut key = read(dir).filter(|(id, _)| id == &peer).map(|(_, key)| key);
    let mut enroll: Option<(Value, Instant)> = None;
    let mut pending: Option<Pending> = None;
    let mut requested: Option<Instant> = None;
    let mut signed: Option<String> = None;
    let send = |msg| {
        wire.send_timeout(msg, Duration::from_millis(200))
            .map_err(|_| anyhow::anyhow!("连接已结束"))
    };
    let hi = |on: bool, key: &Option<String>| {
        send(json!({"t":"unlock.hi","on":on,"key":key.as_deref().unwrap_or("")}))
    };
    let notice = |s: &str| bus.edit(|v| v.unlock.notice = s.to_owned());
    let alive = || {
        !commands.is_disconnected() && !wire.is_disconnected() && {
            let v = bus.view.lock().unwrap();
            v.settings.touch_id && v.mode == twindesk_core::Mode::Home
        }
    };
    if enabled {
        hi(true, &key)?;
    }
    while !commands.is_disconnected() && !wire.is_disconnected() {
        if enroll.as_ref().is_some_and(|(_, t)| t.elapsed() >= TTL) {
            enroll = None;
            bus.edit(|v| v.unlock.request = None);
            notice("登记请求已过期");
        }
        if requested.is_some_and(|t| t.elapsed() >= TTL) {
            requested = None;
            signed = None;
            notice("解锁请求已过期");
        }
        if pending.as_ref().is_some_and(|p| p.until <= Instant::now()) {
            remove(pending.take());
            notice("登记未确认");
        }
        let Ok(request) = commands.recv_timeout(Duration::from_millis(500)) else {
            continue;
        };
        let handle = || -> Result<()> {
            let m = match request {
                Request::Enabled(on) => {
                    enabled = on;
                    enroll = None;
                    requested = None;
                    signed = None;
                    remove(pending.take());
                    bus.edit(|v| v.unlock = Unlock::default());
                    return if on { hi(true, &key) } else { hi(false, &None) };
                }
                _ if !enabled => return Ok(()),
                Request::Decline(id) => {
                    if enroll.as_ref().is_some_and(|(msg, _)| msg["rid"] == id) {
                        enroll = None;
                        bus.edit(|v| v.unlock.request = None);
                        notice("已拒绝登记");
                        send(json!({"t":"unlock.no","rid":id,"why":"declined"}))?;
                    }
                    return Ok(());
                }
                Request::Local(None)
                    if alive()
                        && requested.is_none()
                        && pending.is_none()
                        && enroll.is_none()
                        && bus.view.lock().unwrap().unlock.ready =>
                {
                    let k = key.as_deref().context("请先在对方电脑上登记本机")?;
                    requested = Some(Instant::now());
                    notice("等待对方确认锁屏状态…");
                    return send(json!({"t":"unlock.want","key":k}));
                }
                Request::Local(Some(id)) if alive() && pending.is_none() => {
                    let (msg, at) = enroll.take().context("登记已取消")?;
                    bus.edit(|v| v.unlock.request = None);
                    ensure!(msg["rid"] == id && at.elapsed() < TTL, "登记请求已更换");
                    let data = challenge(&msg)?;
                    let signer = Signer::open(&settings::helper())?;
                    let (new, public) = signer.create(&alive)?;
                    let result = (|| -> Result<()> {
                        let wrapped = match msg.get("wrap") {
                            Some(_) => signer.wrap(&new, field(&msg, "wrap", 64)?, &alive)?,
                            None => String::new(),
                        };
                        let name = bus.view.lock().unwrap().name.clone();
                        let (sig, _) = signer.sign(
                            &new,
                            &data,
                            "允许已配对的电脑使用此 Mac 的 Touch ID 解锁",
                            "",
                            &alive,
                        )?;
                        ensure!(alive() && at.elapsed() < TTL, "登记已取消");
                        send(
                            json!({"t":"unlock.key","rid":id,"key":new,"pub":public,"sig":sig,
                                    "kind":"mac","name":name,"wrapped":wrapped}),
                        )
                    })();
                    if result.is_err() {
                        let _ = signer.remove(&new);
                        let _ = send(json!({"t":"unlock.no","rid":id,"why":"declined"}));
                        return result;
                    }
                    pending = Some(Pending {
                        rid: id,
                        key: new,
                        until: Instant::now() + Duration::from_secs(200),
                    });
                    notice("等待对方确认登记…");
                    return Ok(());
                }
                Request::Local(_) => return Ok(()),
                Request::Wire(m) => m,
            };
            match m["t"].as_str() {
                Some("unlock.enroll")
                    if pending.is_none() && enroll.is_none() && requested.is_none() =>
                {
                    let rid = field(&m, "rid", 40)?.to_owned();
                    challenge(&m)?;
                    enroll = Some((m, Instant::now()));
                    bus.edit(|v| {
                        v.unlock.request = Some(rid);
                        v.unlock.notice = "对方请求登记此 Mac，仅在你刚发起登记时确认。".into();
                    });
                }
                Some("unlock.saved")
                    if pending
                        .as_ref()
                        .is_some_and(|p| m["key"] == p.key && m["rid"] == p.rid) =>
                {
                    let p = pending.take().unwrap();
                    if m["ok"] != true {
                        remove(Some(p));
                        notice("对方未完成登记");
                        return Ok(());
                    }
                    let save = (|| -> Result<()> {
                        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
                        serde_json::to_writer(&mut tmp, &(&peer, &p.key))?;
                        tmp.persist(dir.join(INDEX))?;
                        Ok(())
                    })();
                    if save.is_err() {
                        remove(Some(p));
                        notice("无法保存登记，请在对方电脑移除后重试");
                        return Ok(());
                    }
                    if let Some(old) = key.replace(p.key) {
                        let _ = Signer::open(&settings::helper())?.remove(&old);
                    }
                    hi(true, &key)?;
                    notice("已登记 Touch ID");
                }
                Some("unlock.forget") if key.as_ref().is_some_and(|k| m["key"] == *k) => {
                    forget(dir);
                    key = None;
                    requested = None;
                    signed = None;
                    bus.edit(|v| v.unlock = Unlock::default());
                }
                Some("unlock.state") => {
                    if m["on"] == false {
                        enroll = None;
                        requested = None;
                        signed = None;
                        remove(pending.take());
                        bus.edit(|v| v.unlock = Unlock::default());
                        return Ok(());
                    }
                    let ready = m["on"] == true
                        && m["set"] == true
                        && m["locked"] == true
                        && key.as_ref().is_some_and(|k| m["key"] == *k);
                    if !ready && signed.is_none() {
                        requested = None;
                    }
                    bus.edit(|v| v.unlock.ready = ready);
                }
                Some("unlock.ask") if signed.is_none() && requested.is_some() && alive() => {
                    let k = key.as_deref().context("请重新登记")?;
                    let nonce = field(&m, "nonce", 80)?;
                    let data = challenge(&m)?;
                    let wrapped = match m.get("wrapped") {
                        None => "",
                        _ => field(&m, "wrapped", 1000)?,
                    };
                    let signer = Signer::open(&settings::helper())?;
                    let result = signer.sign(k, &data, "解锁当前已配对的电脑", wrapped, &alive);
                    if let Ok((sig, secret)) = result
                        && alive()
                        && requested.unwrap().elapsed() < TTL
                    {
                        signed = Some(nonce.to_owned());
                        send(
                            json!({"t":"unlock.sign","key":k,"nonce":nonce,"sig":sig,"k":secret}),
                        )?;
                        notice("等待解锁结果…");
                    } else {
                        requested = None;
                        send(json!({"t":"unlock.no","nonce":nonce,"why":"declined"}))?;
                        notice("已取消 Touch ID 验证");
                    }
                }
                Some("unlock.done" | "unlock.end") if requested.is_some() => {
                    let ok = m["ok"] == true && signed.as_ref().is_some_and(|s| m["nonce"] == *s);
                    requested = None;
                    signed = None;
                    notice(if ok {
                        "对方已确认解锁"
                    } else {
                        "对方未确认解锁"
                    });
                }
                _ => {}
            }
            Ok(())
        };
        if let Err(e) = handle() {
            notice(&e.to_string());
        }
    }
    remove(pending);
    Ok(())
}

fn remove(stage: Option<Pending>) {
    if let Some(p) = stage
        && let Ok(signer) = Signer::open(&settings::helper())
    {
        let _ = signer.remove(&p.key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::View;
    use std::sync::{Arc, Mutex};

    #[test]
    fn enrollment_requires_a_current_local_choice_and_clears_on_service_loss() {
        let profile = tempfile::tempdir().unwrap();
        let bus = State {
            view: Arc::new(Mutex::new(View::default())),
            changed: flume::bounded(1).0,
            history_dirty: flume::bounded(1).0,
        };
        bus.edit(|v| std::sync::Arc::make_mut(&mut v.settings).touch_id = true);
        let (tx, commands) = flume::bounded(8);
        let (wire, rx) = flume::bounded(8);
        let next = || rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let offer = |rid: &str| {
            Request::Wire(json!({
                "t":"unlock.enroll", "user":"sample", "nonce":"a".repeat(43), "rid":rid
            }))
        };
        std::thread::scope(|scope| {
            let run =
                scope.spawn(|| serve(profile.path(), "peer".into(), &bus, true, commands, wire));
            assert_eq!(next()["t"], "unlock.hi");
            tx.send(offer("first")).unwrap();
            tx.send(Request::Decline("stale".into())).unwrap();
            tx.send(Request::Decline("first".into())).unwrap();
            let reply = next();
            assert_eq!(reply["t"], "unlock.no");
            assert_eq!(reply["rid"], "first");
            tx.send(offer("second")).unwrap();
            tx.send(Request::Wire(json!({"t":"unlock.state","on":false})))
                .unwrap();
            tx.send(Request::Decline("second".into())).unwrap();
            tx.send(offer("third")).unwrap();
            tx.send(Request::Decline("third".into())).unwrap();
            assert_eq!(next()["rid"], "third");
            drop(tx);
            run.join().unwrap().unwrap();
        });
        assert!(bus.view.lock().unwrap().unlock.request.is_none());
        assert!(fs::read_dir(profile.path()).unwrap().next().is_none());
    }
}
