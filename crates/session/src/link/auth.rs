//! v1 numeric comparison, followed by the same hello exchange as a reconnect.
use super::{
    Control, Event, Phase,
    binary::Format,
    fx::Endpoint,
    lane::{self, Lane},
    store::{Pin, Store, sha256},
    wire::{Interrupted, Socket, direct_local, error, kind, recv, send, tcp},
};
use crate::{OS, display_name, valid_id};
use anyhow::{Context, Result, anyhow, bail, ensure};
use aws_lc_rs::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    net::{Ipv4Addr, SocketAddrV4},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::time::{Instant, timeout};

const PAIR_TIMEOUT: Duration = Duration::from_secs(60);
const HELLO_TIMEOUT: Duration = Duration::from_secs(4);

pub(super) struct Remote {
    pub name: String,
    pub id: String,
    pub lane: Option<Lane>,
    pub files: Option<Endpoint>,
    pub binary: Format,
}

fn field<'a>(msg: &'a Value, key: &str) -> &'a str {
    msg[key].as_str().unwrap_or_default()
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("无法生成安全随机数"))?;
    Ok(bytes)
}

fn lower_hex(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

// The commitment and SAS use decoded bytes. The bearer-token digest instead
// hashes the literal text sent in hello, exactly as in shared/protocol.js.
fn sas(fp: &[u8; 32], guest: &[u8], host: &[u8]) -> String {
    let mut hash = digest::Context::new(&digest::SHA256);
    hash.update(b"macshare-sas-v1");
    hash.update(fp);
    hash.update(guest);
    hash.update(host);
    let hash = hash.finish();
    let n = u32::from_be_bytes(hash.as_ref()[..4].try_into().expect("SHA-256"));
    format!("{:06}", n % 1_000_000)
}

#[derive(Default)]
pub(super) struct Attempts(VecDeque<(Ipv4Addr, Instant)>);

impl Attempts {
    // Reserve an attempt on start, so dropped sockets, cancellations and bad
    // reveals all count. Bound the tracking table independently of address count.
    fn allow(&mut self, ip: Ipv4Addr) -> bool {
        if ip.is_loopback() {
            return true;
        }
        self.0
            .retain(|(_, at)| at.elapsed() < Duration::from_secs(600));
        if self.0.iter().filter(|(addr, _)| *addr == ip).count() >= 5 {
            return false;
        }
        if self.0.len() >= 512 {
            self.0.pop_front();
        }
        self.0.push_back((ip, Instant::now()));
        true
    }
}

async fn refuse(socket: &mut Socket, code: &str, reason: &'static str) -> anyhow::Error {
    let _ = send(socket, &error(code, reason)).await;
    anyhow!(reason)
}

async fn check_version(socket: &mut Socket, msg: &Value) -> Result<()> {
    if msg["v"] != 1 {
        return Err(refuse(socket, "version_mismatch", "双方协议版本不兼容").await);
    }
    Ok(())
}

pub(super) async fn host(
    socket: &mut Socket,
    control: &Control<'_>,
    store: &mut Store,
    attempts: &mut Attempts,
    ip: Ipv4Addr,
    first: Value,
) -> Result<Remote> {
    check_version(socket, &first).await?;
    // Both pair.start and a returning phone's hello must use the selected
    // route. Never show a code for an unrelated inbound connection.
    let phone_os = if let Some(phone) = control.phone {
        let os = match field(&first, "os") {
            "android" => "android",
            "ios" if !phone.tablet => "ios",
            _ => return Err(refuse(socket, "pair_refused", "仅接受已邀请的手机").await),
        };
        if phone.target.ip != ip
            || field(&first, "id") != phone.target.id
            || (phone.wired && kind(&first) != "hello")
        {
            return Err(refuse(socket, "pair_refused", "仅接受已邀请的手机").await);
        }
        Some(os)
    } else {
        None
    };
    let hello = if kind(&first) == "pair.start" {
        if store.is_machine() {
            return Err(refuse(socket, "pair_refused", "机器节点仅接受已配对设备").await);
        }
        control.phase.set(Phase::Pair);
        if !attempts.allow(ip) {
            return Err(refuse(socket, "pair_refused", "配对失败次数过多，请稍后重试").await);
        }
        match timeout(PAIR_TIMEOUT, pair_host(socket, control, store, &first)).await {
            Ok(result) => result?,
            Err(_) => return Err(refuse(socket, "pair_timeout", "配对超时").await),
        }
        attempts.0.retain(|(addr, _)| *addr != ip);
        control.phase.set(Phase::Login);
        timeout(HELLO_TIMEOUT, recv(socket, false))
            .await
            .context("等待对方登录超时")??
    } else {
        first
    };
    if kind(&hello) != "hello" || hello.get("resume").is_some() {
        return Err(refuse(socket, "bad_message", "需要使用配对凭据登录").await);
    }
    check_version(socket, &hello).await?;
    let id = field(&hello, "id");
    if control.phone.is_some_and(|phone| id != phone.target.id)
        || phone_os.is_some_and(|os| field(&hello, "os") != os)
    {
        return Err(refuse(socket, "bad_message", "手机身份与配对请求不一致").await);
    }
    let token = field(&hello, "token");
    let peer = store.peer().filter(|peer| peer.id == id);
    let authenticated = peer.and_then(|peer| peer.token_hash).is_some_and(|hash| {
        token.len() == 64 && lower_hex(token) && bool::from(hash.ct_eq(&sha256(token.as_bytes())))
    });
    if !authenticated {
        return Err(refuse(socket, "bad_token", "配对凭据无效").await);
    }
    let mut welcome =
        json!({"t":"welcome","v":1,"macId":store.id(),"macName":control.name,"os":OS});
    if control.phone.is_some_and(|p| p.tablet) {
        welcome["tdTablet"] = 1.into();
    }
    let binary = if control.phone.is_some() {
        Format::Text
    } else {
        Format::negotiate(&hello, !store.is_machine())
    };
    if binary == Format::Bulk {
        welcome["rustBulk"] = 1.into();
    }
    if binary != Format::Text {
        welcome["rustBin"] = 1.into();
    }
    let mut lane = None;
    if control.phone.is_none()
        && tcp(socket).is_some()
        && let Some(target) = lane::port(&hello["il"])
        && let Some((udp, port)) = lane::bind_on(direct_local(socket)).await
        && let Ok(key) = random::<32>()
        && let Some(active) = Lane::new(udp, ip, target, &key, true)
    {
        welcome["il"] = json!({"v":1,"port":port,"key":hex::encode(key)});
        lane = Some(active);
    }
    let files = if !store.is_machine()
        && let Some(network) = tcp(socket)
        && hello["fx"] == 1
        && let Ok(bytes) = random::<16>()
    {
        let token = hex::encode(bytes);
        welcome["fx"] = json!(token);
        let fx2 = hello["fx2"] == 1;
        if fx2 {
            let port = network.local_addr()?.port();
            welcome["fx2"] = json!({"port":port});
        }
        Some(Endpoint::Host { ip, token, fx2 })
    } else {
        None
    };
    send(socket, &welcome).await?;
    Ok(Remote {
        name: display_name(field(&hello, "name"), peer.map_or("对方设备", |p| &p.name)),
        id: id.to_owned(),
        lane,
        files,
        binary,
    })
}

async fn pair_host(
    socket: &mut Socket,
    control: &Control<'_>,
    store: &mut Store,
    start: &Value,
) -> Result<()> {
    let id = field(start, "id");
    let commit = field(start, "commit");
    if !valid_id(id) || id == store.id() || commit.len() != 64 || !lower_hex(commit) {
        return Err(refuse(socket, "bad_message", "配对请求无效").await);
    }
    if store.peer().is_some_and(|p| p.id != id) {
        return Err(refuse(socket, "pair_refused", "已配对其他设备，请先忘记原配对").await);
    }
    let nm = random::<16>()?;
    send(
        socket,
        &json!({
            "t": "pair.nonce", "nonce": hex::encode(nm), "os": OS, "macName": control.name
        }),
    )
    .await?;
    // No human interaction precedes the reveal. Don't reserve the one
    // available connection for the full comparison period on a stalled start.
    let reveal = match timeout(HELLO_TIMEOUT, recv(socket, false)).await {
        Ok(result) => result?,
        Err(_) => return Err(refuse(socket, "pair_timeout", "等待配对随机数超时").await),
    };
    let nonce = field(&reveal, "nonce");
    if kind(&reveal) != "pair.reveal" || nonce.len() != 32 || !lower_hex(nonce) {
        return Err(refuse(socket, "bad_message", "对方未正确提供配对随机数").await);
    }
    let nw = hex::decode(nonce).context("配对随机数无效")?;
    if hex::encode(sha256(&nw)) != commit {
        return Err(refuse(socket, "pair_refused", "配对承诺校验失败").await);
    }

    let name = display_name(field(start, "name"), "对方设备");
    let mut confirmation = control
        .show(Event::Code {
            name: name.clone(),
            code: sas(&store.fp, &nw, &nm),
        })
        .await?;
    let (mut local, mut remote) = (false, false);
    while !local || !remote {
        tokio::select! {
            biased;
            // Honour an already queued cancellation before committing a token.
            msg = recv(socket, false) => {
                let msg = msg?;
                if remote || kind(&msg) != "pair.confirm" {
                    return Err(refuse(socket, "bad_message", "配对确认顺序错误").await);
                }
                remote = true;
            }
            result = &mut confirmation, if !local => {
                result.context("配对已取消")?;
                local = true;
                if !remote {
                    control.status("已确认，等待对方确认");
                }
            }
        }
    }

    let token = hex::encode(random::<32>()?);
    store.remember(id, |p| {
        p.name = name;
        p.token_hash = Some(sha256(token.as_bytes()));
    })?;
    send(
        socket,
        &json!({
            "t": "pair.ok", "token": token, "macId": store.id(), "macName": control.name, "os": OS
        }),
    )
    .await
}

pub(super) async fn guest(
    socket: &mut Socket,
    control: &Control<'_>,
    store: &mut Store,
    fp: [u8; 32],
    address: Option<SocketAddrV4>,
) -> Result<Remote> {
    ensure!(fp != store.fp, "不能连接到本机");
    if store.peer().and_then(|p| p.pin.as_ref()).is_none() {
        ensure!(!store.is_machine(), "机器节点仅连接已配对设备");
        control.phase.set(Phase::Pair);
        match timeout(
            PAIR_TIMEOUT,
            pair_guest(socket, control, store, fp, address),
        )
        .await
        {
            Ok(result) => result?,
            Err(_) => {
                let _ = send(socket, &json!({"t": "pair.cancel"})).await;
                bail!("配对超时");
            }
        }
    }
    control.phase.set(Phase::Login);
    let peer = store.peer().context("缺少配对记录")?;
    let pin = peer.pin.as_ref().context("缺少对方证书指纹")?;
    ensure!(pin.fp == fp, "对方证书与配对记录不符");
    let udp = if address.is_some() {
        lane::bind_on(direct_local(socket)).await
    } else {
        None
    };
    let mut hello = json!({
            "t": "hello", "v": 1, "id": store.id(), "name": control.name, "os": OS,
            "token": pin.token,"rustBin":1
    });
    if !store.is_machine() {
        hello["rustBulk"] = 1.into();
        if address.is_some() {
            hello["fx"] = 1.into();
            hello["fx2"] = 1.into();
        }
    }
    if let Some((_, port)) = &udp {
        hello["il"] = json!({"v":1,"port":port});
    }
    send(socket, &hello).await?;
    let welcome = timeout(HELLO_TIMEOUT, recv(socket, false))
        .await
        .map_err(|_| Interrupted)
        .context("等待对方登录响应超时")??;
    ensure!(
        kind(&welcome) == "welcome" && welcome["v"] == 1,
        "对方登录响应无效"
    );
    ensure!(
        field(&welcome, "macId") == peer.id,
        "对方设备身份与配对记录不符"
    );
    let il = &welcome["il"];
    let lane = udp.and_then(|(socket, _)| {
        let key = field(il, "key");
        if key.len() != 64 || !lower_hex(key) {
            return None;
        }
        let secret = hex::decode(key).ok()?.try_into().ok()?;
        Lane::new(socket, *address?.ip(), lane::port(il)?, &secret, false)
    });
    let token = field(&welcome, "fx");
    let files = address
        .filter(|_| !store.is_machine() && token.len() == 32 && lower_hex(token))
        .map(|address| Endpoint::Guest {
            local: direct_local(socket),
            addr: address,
            fp,
            token: token.to_owned(),
            fx2: welcome["fx2"]["port"]
                .as_u64()
                .and_then(|p| u16::try_from(p).ok())
                .filter(|p| *p != 0),
        });
    Ok(Remote {
        id: peer.id.clone(),
        name: display_name(field(&welcome, "macName"), &peer.name),
        binary: Format::negotiate(&welcome, !store.is_machine()),
        lane,
        files,
    })
}

async fn pair_guest(
    socket: &mut Socket,
    control: &Control<'_>,
    store: &mut Store,
    fp: [u8; 32],
    address: Option<SocketAddrV4>,
) -> Result<()> {
    let nw = random::<16>()?;
    send(
        socket,
        &json!({
            "t": "pair.start", "v": 1, "id": store.id(), "name": control.name, "os": OS,
            "commit": hex::encode(sha256(&nw))
        }),
    )
    .await?;
    let reply = timeout(HELLO_TIMEOUT, recv(socket, false))
        .await
        .context("等待配对随机数超时")??;
    let nonce = field(&reply, "nonce");
    ensure!(
        kind(&reply) == "pair.nonce"
            && (32..=128).contains(&nonce.len())
            && nonce.len().is_multiple_of(2)
            && lower_hex(nonce),
        "对方提供的配对随机数无效"
    );
    let nm = hex::decode(nonce).context("配对随机数无效")?;
    send(
        socket,
        &json!({"t": "pair.reveal", "nonce": hex::encode(nw)}),
    )
    .await?;
    let name = display_name(
        field(&reply, "macName"),
        &address.map_or_else(|| "USB".into(), |a| a.to_string()),
    );
    let confirmation = control
        .show(Event::Code {
            name: name.clone(),
            code: sas(&fp, &nw, &nm),
        })
        .await?;
    tokio::select! {
        biased;
        early = recv(socket, false) => {
            early?;
            bail!("对方在本机确认前发送了无效消息");
        }
        result = confirmation => result.context("配对已取消")?,
    }
    send(socket, &json!({"t": "pair.confirm"})).await?;
    control.status("已确认，等待对方确认");
    let ok = recv(socket, false).await?;
    let token = field(&ok, "token");
    let id = field(&ok, "macId");
    ensure!(
        kind(&ok) == "pair.ok" && valid_id(id) && token.len() == 64 && lower_hex(token),
        "对方返回的配对信息无效"
    );
    store.remember(id, |p| {
        p.name = display_name(field(&ok, "macName"), &name);
        p.pin = Some(Pin {
            fp,
            token: token.to_owned(),
            address,
        })
    })
}
