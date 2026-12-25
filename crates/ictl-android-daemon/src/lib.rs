//! The Android daemon: the one process that holds the Android device, serving the same control socket as the iOS
//! daemon (`ictl-daemon`), so the CLI, the MCP server and the control page talk to either the same way.
//!
//! `iphone-control daemon` runs this one when `ICTL_PLATFORM` is `android` (see `ictl_protocol::env::PLATFORM`).
//! See section 5 of the Android spec.

pub mod apps;
pub mod config;
pub mod core;
mod dev;
pub mod devices;
mod dispatch;
mod doctor;
#[cfg(test)]
mod fake_adb;
pub mod lease;
mod mjpeg;
pub mod notify;
pub mod registry;
mod scope;
pub mod secrets;
mod select;
mod server;
pub mod state;
pub mod supervise;
mod tools;
mod unlock;
mod wifi;

pub use config::Config;
pub use core::{CallCtx, Daemon};
pub use server::run;
