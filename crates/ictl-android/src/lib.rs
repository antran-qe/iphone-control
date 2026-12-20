//! Android device control for the Android daemon.
//!
//! This crate holds no state machine: it is the layers a daemon builds on. [`adb`] speaks the
//! adb server's wire protocol over TCP (written by hand, no adb binary is run), and later
//! modules add the device agent and the identity of a device on top of it. [`surface`] puts
//! them together as the device the shared loops of `ictl-behavior` run on.
//!
//! See section 5 of the Android spec.

pub mod adb;
pub mod agent;
pub mod display;
pub mod http;
pub mod identity;
pub mod oem;
pub mod surface;
pub mod system;
pub mod tree;
pub mod u2;
