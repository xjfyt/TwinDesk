//! TwinDesk Windows service. Only local input commands are
//! eligible. The ordinary helper owns Explorer, the clipboard and local paths.
use anyhow::{Context, Result, ensure};
use flume::{Receiver, Sender};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{ffi::OsString, io::Read, os::windows::ffi::OsStringExt, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient},
    time::timeout,
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY},
    Storage::FileSystem::SECURITY_IDENTIFICATION,
    System::Com::CoTaskMemFree,
    UI::Shell::{FOLDERID_ProgramData, SHGetKnownFolderPath},
};
use zeroize::Zeroizing;

const MAX_LINE: usize = 262144;
const PIPE: &str = r"\\.\pipe\TwinDesk.kvm";
type Pipe = BufReader<NamedPipeClient>;

fn key() -> Result<Zeroizing<[u8; 32]>> {
    let mut path = std::ptr::null_mut();
    // Windows owns the folder location; never take it from the environment.
    let root = unsafe {
        let hr = SHGetKnownFolderPath(&FOLDERID_ProgramData, 0, std::ptr::null_mut(), &mut path);
        ensure!(hr >= 0 && !path.is_null(), "未找到 ProgramData");
        let mut len = 0;
        while *path.add(len) != 0 {
            len += 1;
        }
        let name = OsString::from_wide(std::slice::from_raw_parts(path, len));
        CoTaskMemFree(path.cast());
        PathBuf::from(name)
    };
    let mut bytes = Zeroizing::new([0u8; 64]);
    let mut file = std::fs::File::open(root.join(r"TwinDesk\kvm.key"))?;
    ensure!(file.metadata()?.len() == 64, "服务密钥长度无效");
    file.read_exact(&mut *bytes)?;
    let mut key = Zeroizing::new([0u8; 32]);
    hex::decode_to_slice(bytes.as_slice(), &mut *key)?;
    Ok(key)
}

async fn write(pipe: &mut Pipe, value: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= MAX_LINE, "服务消息过长");
    bytes.push(b'\n');
    timeout(Duration::from_millis(500), pipe.get_mut().write_all(&bytes)).await??;
    Ok(())
}

// Older agents shared stdout and stderr. In particular HideCursor writes a
// diagnostic just before "edge". Never skip unknown lines or a damaged frame
// containing a JSON object: it could have been a key-up or a release.
fn legacy_diagnostic(line: &[u8]) -> bool {
    line.len() <= 1024
        && (line.starts_with(b"[cursor] ")
            || line.starts_with(b"[drag] agent: ")
            || line.starts_with(b"[inject] ")
            || line.starts_with(b"[caption] ")
            || line.starts_with(b"Cursor hiding disabled: "))
        && !line.contains(&b'{')
        && !line.contains(&b'}')
}

async fn read(
    pipe: &mut (impl tokio::io::AsyncBufRead + Unpin),
    bytes: &mut Vec<u8>,
) -> Result<Value> {
    let mut skipped = 0;
    loop {
        // read_until preserves partial lines if another select branch wins.
        let remaining = MAX_LINE + 1 - bytes.len();
        pipe.take(remaining as u64).read_until(b'\n', bytes).await?;
        ensure!(bytes.last() == Some(&b'\n'), "服务消息中断");
        if legacy_diagnostic(bytes) {
            ensure!(skipped < 16, "服务诊断消息过多");
            skipped += 1;
            bytes.clear();
            continue;
        }
        let value: Value = serde_json::from_slice(bytes)?;
        ensure!(value.is_object(), "服务消息格式无效");
        bytes.clear();
        return Ok(value);
    }
}

async fn connect() -> Result<Pipe> {
    let mut options = ClientOptions::new();
    options.security_qos_flags(SECURITY_IDENTIFICATION);
    // The service may report Running before its first console-session tick.
    let client = loop {
        match options.open(PIPE) {
            Ok(client) => break client,
            Err(e)
                if matches!(
                    e.raw_os_error().map(|e| e as u32),
                    Some(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY)
                ) =>
            {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => return Err(e.into()),
        }
    };
    let mut pipe = BufReader::new(client);
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let mut mac = Hmac::<Sha256>::new_from_slice(&*key()?)?;
    mac.update(nonce.as_bytes());
    write(&mut pipe, &json!({"cmd":"hello", "nonce":nonce})).await?;
    let mut ready = false;
    let mut proof = Some(mac);
    let mut bytes = Vec::new();
    // The official agent may announce itself before the service answers.
    while !ready || proof.is_some() {
        let msg = read(&mut pipe, &mut bytes).await?;
        match msg["event"].as_str() {
            Some("hello") => {
                let tag = hex::decode(msg["proof"].as_str().context("服务未提供证明")?)?;
                proof.take().context("重复的服务证明")?.verify_slice(&tag)?;
            }
            Some("ready") => ready = true,
            _ => {}
        }
    }
    Ok(pipe)
}

pub(super) fn run(
    input: Receiver<Value>,
    output: Sender<Value>,
    local: Sender<Value>,
    events: Receiver<Value>,
) -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(relay(input, output, local, events))
}

enum Next {
    Command(Value),
    Local(Value),
    Agent(Value),
}

pub(super) fn machine(input: Receiver<Value>, output: Sender<Value>) -> Result<()> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        let mut pipe = timeout(Duration::from_secs(3), connect()).await??;
        let mut bytes = Vec::new();
        while !input.is_disconnected() {
            tokio::select! {
                cmd = input.recv_async() => {
                    let cmd = cmd?;
                    if input.is_disconnected() { break; }
                    if matches!(cmd["cmd"].as_str(), Some("kvmConfig" | "capture" | "place" |
                            "armReturn" | "inject" | "releaseAll" | "keepalive" | "ping" | "caps")) {
                        write(&mut pipe, &cmd).await?;
                    }
                }
                msg = read(&mut pipe, &mut bytes) => {
                    let msg = msg?;
                    if matches!(msg["event"].as_str(), None | Some("return" | "local" | "emergency" | "letGo" | "hotkey")) {
                        ensure!(output.try_send(msg).is_ok(), "服务消息队列不可用");
                    }
                }
            }
        }
        Ok(())
    })
}

async fn relay(
    input: Receiver<Value>,
    output: Sender<Value>,
    local: Sender<Value>,
    events: Receiver<Value>,
) -> Result<()> {
    let mut pipe = timeout(Duration::from_secs(3), connect()).await??;
    if input.is_disconnected() {
        return Ok(());
    }
    let own = |m| {
        local
            .try_send(m)
            .map_err(|_| anyhow::anyhow!("本机助手不可用"))
    };
    own(
        json!({"cmd":"kvmConfig","side":null,"zones":"none","driveOther":false,
                   "keyboard":false,"takeBack":false,"hotkey":"none"}),
    )?;
    let mut strip = json!({"cmd":"dragStrip","on":true,"back":[],"capturing":false,"cross":0,"dragFiles":false});
    let mut bytes = Vec::new();
    let mut returned: Option<(String, Value)> = None;
    while !input.is_disconnected() && !events.is_disconnected() {
        let next = tokio::select! {
            command = input.recv_async() => Next::Command(command?),
            event = events.recv_async() => Next::Local(event?),
            event = read(&mut pipe, &mut bytes) => Next::Agent(event?),
        };
        if input.is_disconnected() || events.is_disconnected() {
            break;
        }
        let message = match next {
            Next::Command(mut m) => {
                match m["cmd"].as_str() {
                    Some("kvmConfig") => {
                        strip["sides"] = json!([m["side"]]);
                        strip["driveOther"] = m["driveOther"].clone();
                        strip["dragFiles"] = m["dragFiles"].clone();
                    }
                    Some("armReturn") => {
                        strip["back"] = if m["on"] == true {
                            json!([m["side"]])
                        } else {
                            json!([])
                        }
                    }
                    Some("capture") => strip["capturing"] = m["on"].clone(),
                    Some("place") => crossed(&mut strip),
                    Some(
                        "keepalive" | "ping" | "caps" | "inject" | "releaseAll" | "unlockInfo"
                        | "unlockReach" | "unlockChallenge" | "unlockSign" | "unlockNo",
                    ) => {
                        write(&mut pipe, &m).await?;
                        continue;
                    }
                    Some("dragLocal" | "dragStart")
                        if m["cmd"] == "dragLocal" || m["home"] == true =>
                    {
                        let mut release = json!({"cmd":"unswallow","button":0});
                        returned = None;
                        if m["cmd"] == "dragStart" {
                            m["svc"] = json!(true);
                            let id = format!("drag:{}", uuid::Uuid::new_v4());
                            release["id"] = json!(id);
                            returned = Some((id, m["drag"].clone()));
                        }
                        own(m)?;
                        write(&mut pipe, &release).await?;
                        continue;
                    }
                    Some("dragCancel" | "dragDrop") => {
                        returned = None;
                        own(m)?;
                        continue;
                    }
                    _ => {
                        own(m)?;
                        continue;
                    }
                }
                own(strip.clone())?;
                write(&mut pipe, &m).await?;
                continue;
            }
            Next::Local(m) => {
                match m["event"].as_str() {
                    Some("dragCross") if strip["dragFiles"] == true => {
                        write(
                            &mut pipe,
                            &json!({"cmd":"dragCross","side":m["side"],"back":m["back"],
                                "x":m["x"],"y":m["y"],"paths":m["paths"]}),
                        )
                        .await?;
                        continue;
                    }
                    Some("dragHold") if strip["dragFiles"] == true || m["on"] == false => {
                        write(&mut pipe, &json!({"cmd":"dragHold","on":m["on"]})).await?;
                        continue;
                    }
                    // Do not interpret a second set of capture events or
                    // the normal helper's secure-desktop notifications.
                    Some("dragCross" | "dragHold") => continue,
                    Some("emergency") | None => m,
                    Some(name) if name.starts_with("drag") => m,
                    _ => continue,
                }
            }
            Next::Agent(m) => {
                if returned.as_ref().is_some_and(|(id, _)| m["id"] == *id) {
                    if let Some((_, drag)) = returned.take()
                        && m["held"] == false
                    {
                        own(json!({"cmd":"dragDrop","drag":drag}))?;
                    }
                    continue;
                }
                match m["event"].as_str() {
                    Some("edge" | "return") => {
                        if m["event"] == "edge" {
                            strip["capturing"] = json!(true);
                        }
                        crossed(&mut strip);
                        own(strip.clone())?;
                    }
                    Some("captureEnded") => {
                        strip["capturing"] = json!(false);
                        own(strip.clone())?;
                    }
                    Some(
                        "ev" | "local" | "letGo" | "shake" | "hotkey" | "emergency" | "adminWindow"
                        | "secureDesktop" | "ready",
                    )
                    | None => {}
                    _ => continue,
                }
                m
            }
        };
        ensure!(output.try_send(message).is_ok(), "服务消息队列不可用");
    }
    // EOF causes the service to close the agent and release held input.
    Ok(())
}

fn crossed(strip: &mut Value) {
    strip["cross"] = json!(strip["cross"].as_u64().unwrap_or_default().wrapping_add(1));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn legacy_cursor_output_keeps_the_edge_and_release_in_order() {
        // As if a command won select! halfway through the diagnostic.
        let mut bytes = b"[cur".to_vec();
        let mut pipe = &b"sor] hidden (driving the other computer)\r\n\
            {\"event\":\"edge\",\"side\":\"right\",\"offset\":0.4}\n\
            {\"event\":\"ev\",\"ev\":{\"t\":\"k.mm\",\"dx\":5,\"dy\":0}}\n\
            [cursor] restored\n\
            {\"event\":\"captureEnded\",\"reason\":\"deadman\"}\n"[..];
        let edge = read(&mut pipe, &mut bytes).await.unwrap();
        assert_eq!(edge, json!({"event":"edge","side":"right","offset":0.4}));
        let motion = read(&mut pipe, &mut bytes).await.unwrap();
        assert_eq!(motion["ev"]["t"], "k.mm");
        let end = read(&mut pipe, &mut bytes).await.unwrap();
        assert_eq!(end["event"], "captureEnded");
        assert!(bytes.is_empty() && pipe.is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unknown_damaged_and_unbounded_service_lines_still_abort() {
        for line in [
            "other diagnostic\n".to_owned(),
            "[cursor] hidden {\"event\":\"local\"}\n".to_owned(),
            "{\"event\":\"ev\"\n".to_owned(),
            "[]\n".to_owned(),
            "[cursor] restored\n".repeat(17),
            format!("[cursor] {}\n", "x".repeat(MAX_LINE)),
        ] {
            let data = line + "{\"event\":\"ready\"}\n";
            assert!(read(&mut data.as_bytes(), &mut Vec::new()).await.is_err());
        }
    }
}
