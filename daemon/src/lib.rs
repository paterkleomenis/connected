//! Headless Connected daemon and its local CLI.

pub mod config;
pub mod grants;
pub mod history;
pub mod hooks;
pub mod ipc;
pub mod paths;
pub mod shares;

#[cfg(target_os = "linux")]
pub mod cli;
#[cfg(target_os = "linux")]
pub mod daemon;
#[cfg(target_os = "linux")]
pub mod transport;
