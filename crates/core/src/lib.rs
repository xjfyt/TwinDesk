//! Shared data and algorithms; no dependency on a window, socket or helper.
pub mod clipboard;
pub mod crossing;
#[cfg(windows)]
pub mod dpapi;
pub mod transfer;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Home,
    Driving,
    Driven,
}
