//! Android device control for the Android daemon.
//!
//! This crate holds no state machine: it is the layers a daemon builds on. [`adb`] speaks the
//! adb server's wire protocol over TCP (written by hand, no adb binary is run), and later
//! modules add the device agent and the identity of a device on top of it. [`surface`] puts
//! them together as the device the shared loops of `ictl-behavior` run on, and [`ops`] adds what
//! the daemon's tools need beyond those loops.
//!
//! See section 5 of the Android spec.

pub mod adb;
pub mod agent;
pub mod display;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
pub mod http;
pub mod identity;
pub mod keyguard;
pub mod oem;
pub mod ops;
pub mod surface;
pub mod system;
pub mod tree;
pub mod u2;
pub mod wifi;
