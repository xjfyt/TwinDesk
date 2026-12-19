//! Android's Remote page uses relative remote.* events, not the desktop KVM
//! protocol. This adapter never accepts an Android-supplied route, permission,
//! helper command or heartbeat. The local input worker owns the native lease.
use super::{Port, input};
use anyhow::{Result, ensure};
use flume::Sender;
use serde_json::{Value, json};
use std::time::Duration;

type Input = Port<input::Command, input::Event>;

#[derive(Default, Clone, Copy, PartialEq)]
enum Phase {
    #[default]
    Off,
    Starting,
    Ready,
    Pending,
    Active,
}

#[derive(Default)]
pub(super) struct Reverse {
    phase: Phase,
    // A hello received before local consent records only that the page is
    // open. All input is dropped until the local worker accepts this route.
    open: bool,
    route: u64,
    keyboard: bool,
}

impl Reverse {
    pub(super) fn begin(&mut self, keyboard: bool) -> Result<()> {
        ensure!(self.phase == Phase::Off && self.route < 9_007_199_254_740_991);
        self.route += 1;
        self.keyboard = keyboard;
        self.phase = Phase::Starting;
        Ok(())
    }

    pub(super) fn selected(&self) -> bool {
        self.phase != Phase::Off
    }

    pub(super) fn active(&self) -> bool {
        self.phase == Phase::Active
    }

    fn reply(&self, out: &Sender<Value>) -> Result<()> {
        let allowed = self.active();
        let why = match self.phase {
            Phase::Active => "",
            Phase::Off => "请在电脑的 TwinDesk 中允许平板控制本机。",
            _ => "正在等待电脑确认键鼠控制。",
        };
        out.send_timeout(
            json!({"t":"remote.state", "allowed":allowed, "why":why, "off":false,
                   "keyboard":allowed && self.keyboard, "physical":allowed,
                   "voice":false, "pad":false, "text":false}),
            Duration::from_millis(30),
        )
        .map_err(|_| anyhow::anyhow!("无法通知平板控制状态"))
    }

    fn take_if_ready(&mut self, input: &Input) -> Result<()> {
        if self.phase != Phase::Ready || !self.open {
            return Ok(());
        }
        self.phase = Phase::Pending;
        input.push(input::Command::Wire(json!({
            "t":"kvm.policy","os":"android","drive":true,"driven":false,
            "mouse":true,"keyboard":self.keyboard,"bleInputV2":false
        })))?;
        input.push(input::Command::Wire(json!({
            "t":"kvm.take","route":self.route,"os":"android","mouse":true,
            "keyboard":self.keyboard,"heartbeat":false
        })))
    }

    /// Only the companion's own worker can acknowledge or reject a grant.
    /// True asks the router to release the lease, even on a pending take.
    pub(super) fn local(&mut self, m: &Value, input: &Input, out: &Sender<Value>) -> Result<bool> {
        if !self.selected() {
            return Ok(false);
        }
        if m["t"] == "kvm.policy" {
            if m["driven"] != true || m["drive"] != false || m["mouse"] != true {
                // A standby policy can precede the first helper-ready reply.
                return Ok(self.phase != Phase::Starting);
            }
            if self.phase == Phase::Starting {
                self.keyboard &= m["keyboard"] == true;
                self.phase = Phase::Ready;
                self.take_if_ready(input)?;
            }
        } else if m["route"] == self.route {
            match m["t"].as_str() {
                Some("kvm.accept") if self.phase == Phase::Pending => {
                    self.keyboard &= m["keyboard"] == true;
                    self.phase = Phase::Active;
                    self.reply(out)?;
                }
                Some("kvm.home" | "kvm.refuse") => return Ok(true),
                _ => {}
            }
        }
        Ok(false)
    }

    pub(super) fn remote(&mut self, m: &Value, input: &Input, out: &Sender<Value>) -> Result<bool> {
        match m["t"].as_str() {
            Some("remote.hello") => {
                self.open = true;
                self.reply(out)?;
                self.take_if_ready(input)?;
            }
            Some("remote.release") => {
                self.open = false;
                return Ok(self.selected());
            }
            _ if self.active() => {
                if let Some(event) = checked(m, self.route, self.keyboard) {
                    input.push(input::Command::Wire(event))?;
                }
            }
            _ => {}
        }
        Ok(false)
    }

    pub(super) fn end(&mut self, input: &Input, out: &Sender<Value>) -> Result<()> {
        if !self.selected() {
            return Ok(());
        }
        self.phase = Phase::Off;
        self.keyboard = false;
        input.push(input::Command::Wire(
            json!({"t":"kvm.release","route":self.route}),
        ))?;
        self.reply(out)
    }
}

fn checked(m: &Value, route: u64, keyboard: bool) -> Option<Value> {
    let t = m["t"].as_str()?;
    match t {
        "remote.mm" | "remote.wh" => {
            let axis = |k: &str| m[k].as_f64().filter(|n| n.abs() <= 4000.);
            let (dx, dy) = (axis("dx")?, axis("dy")?);
            if dx == 0. && dy == 0. {
                return None;
            }
            if t == "remote.mm" {
                Some(json!({"t":"k.mm","route":route,"dx":dx,"dy":dy}))
            } else {
                Some(json!({"t":"k.wh","route":route,"dx":dx,"dy":dy,"mode":"pixel"}))
            }
        }
        "remote.md" | "remote.mu" => {
            let b = m["b"].as_u64().filter(|&b| b <= 4)?;
            let kind = if t == "remote.md" { "k.md" } else { "k.mu" };
            Some(json!({"t":kind,"route":route,"b":b}))
        }
        "remote.kd" | "remote.ku" if keyboard && m["voice"] != true => {
            let code = m["code"].as_str()?;
            if !(1..=32).contains(&code.len()) || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return None;
            }
            let kind = if t == "remote.kd" { "k.kd" } else { "k.ku" };
            Some(json!({"t":kind,"route":route,"code":code}))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake() -> (
        Input,
        flume::Receiver<input::Command>,
        Sender<Value>,
        flume::Receiver<Value>,
    ) {
        let (cmd, commands) = flume::bounded(12);
        let (out, replies) = flume::bounded(12);
        (
            Input {
                cmd,
                events: flume::bounded(1).1,
            },
            commands,
            out,
            replies,
        )
    }

    fn wire(commands: &flume::Receiver<input::Command>) -> Value {
        let input::Command::Wire(m) = commands.try_recv().unwrap() else {
            panic!("unexpected native or local command")
        };
        m
    }

    fn ready() -> Value {
        json!({"t":"kvm.policy","drive":false,"driven":true,"keyboard":true,"mouse":true})
    }

    #[test]
    fn tablet_receiver_readiness_does_not_grant_control_of_the_computer() {
        use crate::{
            Preferences, State, View,
            active::{Active, Session},
        };
        use std::{
            sync::{Arc, Mutex},
            time::Instant,
        };
        let dir = tempfile::tempdir().unwrap();
        let (changed, events) = flume::bounded(8);
        let state = State {
            view: Arc::new(Mutex::new(View {
                tablet: true,
                ..Default::default()
            })),
            changed,
            history_dirty: flume::bounded(1).0,
        };
        let (send, incoming) = flume::bounded(12);
        let (input_outgoing, replies) = flume::bounded(16);
        let (out, _other) = flume::bounded(16);
        let active = Active::start(
            Session {
                companion: true,
                input_outgoing,
                profile: dir.path().to_owned(),
                local_id: "here".into(),
                peer_id: "tablet".into(),
                resume: Default::default(),
                #[cfg(any(target_os = "macos", windows))]
                lan: true,
            },
            Preferences {
                clipboard: false,
                directory: dir.path().to_owned(),
                ..Default::default()
            },
            state.clone(),
            out,
            incoming,
        );
        for msg in [
            json!({"t":"phone.info","display":{"w":1000,"h":900}}),
            json!({"t":"phone.input","tabletPolicy":true,"on":true,"via":"auto","cursor":true,"linked":true,"keyboard":false}),
            json!({"t":"kvm.take","route":3}),
            json!({"t":"local.tablet.input","m":ready()}),
            json!({"t":"remote.hello"}),
        ] {
            send.try_send(msg).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let reply = replies.recv_deadline(deadline).unwrap();
            if reply["t"] == "remote.state" {
                assert_eq!(reply["allowed"], false);
                break;
            }
            assert!(!reply["t"].as_str().unwrap().starts_with("k."));
        }
        loop {
            events.recv_deadline(deadline).unwrap();
            let v = state.view.lock().unwrap();
            if v.tablet_ready {
                assert_eq!(v.tablet_reason, "ready");
                assert!(!v.tablet_keyboard && !v.tablet_reverse && !v.alternate_input);
                break;
            }
        }
        drop(active);
    }

    #[test]
    fn remote_page_requires_a_local_grant_and_a_current_worker_ack() {
        let (input, commands, out, replies) = fake();
        let mut r = Reverse::default();
        let hello = json!({"t":"remote.hello","drive":true});
        let press =
            json!({"t":"remote.kd","code":"KeyK","route":82,"cmd":"fake","im":"xx","ch":"secret"});
        let accept = json!({"t":"kvm.accept","route":1,"keyboard":true});
        r.remote(&hello, &input, &out).unwrap();
        assert_eq!(replies.try_recv().unwrap()["allowed"], false);
        r.remote(&press, &input, &out).unwrap();
        r.local(&ready(), &input, &out).unwrap();
        assert!(commands.is_empty());
        r.begin(true).unwrap();
        assert!(r.begin(true).is_err());
        r.local(&ready(), &input, &out).unwrap();
        assert_eq!(wire(&commands)["drive"], true);
        assert_eq!(wire(&commands)["route"], 1);
        // A forged accept and early input cannot bypass the worker.
        r.remote(&accept, &input, &out).unwrap();
        r.remote(&press, &input, &out).unwrap();
        assert!(commands.is_empty());
        r.local(&accept, &input, &out).unwrap();
        let state = replies.try_recv().unwrap();
        assert_eq!(state["allowed"], true);
        assert_eq!(state["physical"], true);
        assert_eq!(state["keyboard"], true);
        r.remote(&press, &input, &out).unwrap();
        assert_eq!(wire(&commands), json!({"t":"k.kd","route":1,"code":"KeyK"}));

        assert!(
            r.remote(&json!({"t":"remote.release"}), &input, &out)
                .unwrap()
        );
        r.end(&input, &out).unwrap();
        assert_eq!(wire(&commands), json!({"t":"kvm.release","route":1}));
        assert_eq!(replies.try_recv().unwrap()["allowed"], false);
        r.remote(&press, &input, &out).unwrap();
        assert!(commands.is_empty());

        r.begin(false).unwrap();
        r.local(&ready(), &input, &out).unwrap();
        assert!(commands.is_empty()); // the page closed
        r.remote(&hello, &input, &out).unwrap();
        assert_eq!(wire(&commands)["keyboard"], false);
        assert_eq!(wire(&commands)["route"], 2);
        r.local(&accept, &input, &out).unwrap();
        assert!(!r.active());
        r.local(
            &json!({"t":"kvm.accept","route":2,"keyboard":true}),
            &input,
            &out,
        )
        .unwrap();
        assert!(r.active());
        r.remote(&press, &input, &out).unwrap();
        assert!(commands.is_empty());
        assert!(
            r.local(&json!({"t":"kvm.policy","driven":false}), &input, &out)
                .unwrap()
        );
        assert!(
            r.local(&json!({"t":"kvm.home","route":2}), &input, &out)
                .unwrap()
        );
    }

    #[test]
    fn tablet_input_accepts_only_bounded_relative_events() {
        for m in [
            json!({"t":"remote.text","text":"raw"}),
            json!({"t":"remote.kd","code":"KeyA","voice":true}),
            json!({"t":"remote.kd","code":"Key A"}),
            json!({"t":"remote.ku","code":"x".repeat(33)}),
            json!({"t":"remote.md","b":5}),
            json!({"t":"remote.mm","dx":4001,"dy":0}),
            json!({"t":"remote.wh","dx":3}),
            json!({"t":"kvm.take","route":3}),
            json!({"t":"k.mm","dx":1,"dy":0}),
        ] {
            assert_eq!(checked(&m, 1, true), None);
        }
        assert_eq!(
            checked(
                &json!({"t":"remote.mm","dx":2.5,"dy":-1.0,"route":0,"cmd":"inject"}),
                5,
                false
            ),
            Some(json!({"t":"k.mm","route":5,"dx":2.5,"dy":-1.0}))
        );
        assert_eq!(
            checked(
                &json!({"t":"remote.wh","dx":0.0,"dy":10.0,"mode":"line"}),
                6,
                false
            ),
            Some(json!({"t":"k.wh","route":6,"dx":0.0,"dy":10.0,"mode":"pixel"}))
        );
        for (wire, local) in [("remote.md", "k.md"), ("remote.mu", "k.mu")] {
            assert_eq!(
                checked(&json!({"t":wire,"b":1}), 6, false),
                Some(json!({"t":local,"route":6,"b":1}))
            );
        }
    }
}
