//! Local, user-initiated operations on the bundled Secure Enclave signer.
//! Never expose a generic native command or accept a key name from the wire.
use crate::native::Helper;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub struct Signer {
    helper: Helper,
    deadline: Instant,
}

impl Signer {
    pub fn open(path: &Path) -> Result<Self> {
        ensure!(
            std::env::var_os("TWINDESK_HELPER").is_none(),
            "请使用随附的 Touch ID 助手"
        );
        Ok(Self {
            helper: Helper::start(path)?,
            deadline: Instant::now() + Duration::from_secs(55),
        })
    }

    fn request(&self, mut msg: Value, alive: &impl Fn() -> bool) -> Result<Value> {
        let id = Uuid::new_v4().to_string();
        msg["id"] = json!(id);
        self.helper.send(msg)?;
        while alive() && Instant::now() < self.deadline {
            match self
                .helper
                .messages
                .recv_timeout(Duration::from_millis(100))
            {
                Ok(r) if r["id"] == id => {
                    ensure!(
                        r["ok"] == true,
                        "Touch ID 验证未完成，请检查系统设置或重新登记"
                    );
                    return Ok(r);
                }
                Err(flume::RecvTimeoutError::Disconnected) => bail!("Touch ID 助手已退出"),
                _ => {}
            }
        }
        bail!("Touch ID 请求已过期")
    }

    pub fn create(&self, alive: &impl Fn() -> bool) -> Result<(String, String)> {
        let key = format!("rust-{}", Uuid::new_v4().simple());
        let r = self.request(json!({"cmd":"touchCreate","key":key}), alive)?;
        Ok((key, r["pub"].as_str().context("无法创建公钥")?.to_owned()))
    }

    pub fn wrap(&self, key: &str, data: &str, alive: &impl Fn() -> bool) -> Result<String> {
        let r = self.request(json!({"cmd":"touchWrap","key":key,"k":data}), alive)?;
        Ok(r["wrapped"]
            .as_str()
            .context("无法封装解锁密钥")?
            .to_owned())
    }

    pub fn sign(
        &self,
        key: &str,
        challenge: &str,
        reason: &str,
        wrapped: &str,
        alive: &impl Fn() -> bool,
    ) -> Result<(String, Option<String>)> {
        let r = self.request(
            json!({"cmd":"touchSign","key":key,"reason":reason,
            "data":challenge,"wrapped":wrapped}),
            alive,
        )?;
        Ok((
            r["sig"].as_str().context("签名失败")?.to_owned(),
            r["k"].as_str().map(str::to_owned),
        ))
    }

    pub fn remove(&self, key: &str) -> Result<()> {
        ensure!(key.starts_with("rust-"), "标识无效");
        self.request(json!({"cmd":"touchDelete","key":key}), &|| true)?;
        Ok(())
    }
}
