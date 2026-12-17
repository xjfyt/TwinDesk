//! This API belongs to the local settings window, never the peer protocol.
#[cfg(windows)]
mod windows;

#[derive(Clone, Copy, Debug)]
pub enum Operation {
    Refresh,
    Enable,
    Disable,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub available: bool,
    pub enabled: bool,
    pub active: bool,
    pub busy: bool,
    pub message: String,
}

pub fn run(op: Operation) -> Status {
    #[cfg(windows)]
    {
        windows::run(op)
    }
    #[cfg(not(windows))]
    {
        let _ = op;
        Status::default()
    }
}
