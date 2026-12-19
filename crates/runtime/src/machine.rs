//! LocalService entry point, started and stopped by the installed manager.
//! No GPUI, pairing UI, shell integration, clipboard or file workers here.
use crate::Preferences;
use anyhow::{Result, ensure};
use flume::{Receiver, Sender};
use serde_json::{Value, json};
use std::{thread, time::Duration};
use twindesk_input::{self as input, professional};
use twindesk_session::{discovery, link};

pub fn run_machine() -> Result<()> {
    let dir = professional::machine_directory()?;
    let name = hostname::get()
        .ok()
        .and_then(|s| s.into_string().ok())
        .unwrap_or_default();
    let name = twindesk_session::display_name(&name, "TwinDesk");
    let config = link::Config {
        auto_reconnect: false,
        direct_only: false,
        dir,
        name: name.clone(),
        port: 47800,
    };
    let (control, commands) = flume::bounded(4);
    let (events, rx) = flume::bounded(16);
    let (refresh, watch) = flume::bounded(1);
    let mut listener = None;
    let network = thread::spawn(move || link::run_machine(config, commands, events));
    while let Ok(event) = rx.recv() {
        match event {
            link::Event::Ready { id, port, fp } if listener.is_none() => {
                let name = name.clone();
                let watch = watch.clone();
                listener = Some(thread::spawn(move || {
                    let _ = discovery::watch(id, name, fp, port, watch, |_, _| {});
                }));
            }
            link::Event::Code { .. } => {
                let _ = control.try_send(link::Command::Cancel);
            }
            link::Event::Connected {
                incoming,
                outgoing,
                lan: true,
                ..
            } => {
                let _ = login_session(incoming, outgoing);
            }
            _ => {}
        }
    }
    drop(refresh);
    drop(control);
    if let Some(listener) = listener {
        let _ = listener.join();
    }
    network
        .join()
        .map_err(|_| anyhow::anyhow!("登录屏幕连接服务已停止"))?
}

fn login_session(incoming: Receiver<Value>, outgoing: Sender<Value>) -> Result<()> {
    let prefs = Preferences::default().input();
    let (tx, commands) = flume::bounded(128);
    let (events, rx) = flume::bounded(64);
    for policy in ["clip.policy", "drag.policy"] {
        outgoing.try_send(json!({"t":policy,"accept":false}))?;
    }
    thread::scope(move |scope| {
        scope.spawn(move || {
            let _ = input::run_machine(prefs, commands, events, outgoing);
        });
        while !incoming.is_disconnected() {
            let next = flume::Selector::new()
                .recv(&incoming, |m| m.map(Some))
                .recv(&rx, |e| e.map(|_| None))
                .wait();
            let Some(msg) = next? else { continue };
            let kind = msg["t"].as_str().unwrap_or_default();
            if kind.starts_with("k.") || kind.starts_with("kvm.") || matches!(kind, "ping" | "pong")
            {
                ensure!(msg.get("drag").is_none(), "登录屏幕不接受拖放");
                tx.send_timeout(input::Command::Wire(msg), Duration::from_millis(250))
                    .map_err(|_| anyhow::anyhow!("登录屏幕输入通道不可用"))?;
            }
        }
        Ok(())
    })
}
