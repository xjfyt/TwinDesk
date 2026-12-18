//! This API belongs to the local settings window, never the peer protocol.
#[cfg(windows)]
mod windows;

#[derive(Clone, Copy, Debug)]
pub enum Operation {
    Refresh,
    Enable,
    EnableSystem,
    Disable,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub available: bool,
    pub enabled: bool,
    pub active: bool,
    pub system: bool,
    pub node_running: bool,
    pub busy: bool,
    pub message: String,
}

pub fn run(op: Operation) -> Status {
    #[cfg(windows)]
    {
        windows::run(op, None)
    }
    #[cfg(not(windows))]
    {
        let _ = op;
        Status::default()
    }
}

#[cfg(windows)]
pub fn enable_system(stage: &std::path::Path) -> Status {
    windows::run(Operation::EnableSystem, Some(stage.to_owned()))
}

#[cfg(windows)]
pub use windows::{account, machine_authorized, machine_directory, manage_key, service_running};

/// Only requests on the authenticated user service. Setup is never a pipe
/// command. In particular an unlock frame cannot invoke an executable.
#[cfg(windows)]
pub enum Biometric {
    Info,
    Reach(Option<String>),
    Challenge(String),
    Sign {
        key: String,
        nonce: String,
        sig: String,
        wrapped_key: String,
    },
    Decline(String),
}

#[cfg(windows)]
impl std::fmt::Debug for Biometric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Biometric")
    }
}

#[cfg(windows)]
impl Biometric {
    pub(crate) fn message(self) -> serde_json::Value {
        use serde_json::json;
        match self {
            Self::Info => json!({"cmd":"unlockInfo","id":"bio.info"}),
            Self::Reach(key) => {
                json!({"cmd":"unlockReach","keys":key.into_iter().collect::<Vec<_>>(),"ask":false})
            }
            Self::Challenge(key) => json!({"cmd":"unlockChallenge","id":"bio.ask","key":key}),
            Self::Sign {
                key,
                nonce,
                sig,
                wrapped_key,
            } => {
                json!({"cmd":"unlockSign","id":"bio.sign","key":key,"nonce":nonce,"sig":sig,"k":wrapped_key})
            }
            Self::Decline(nonce) => json!({"cmd":"unlockNo","nonce":nonce}),
        }
    }
}
