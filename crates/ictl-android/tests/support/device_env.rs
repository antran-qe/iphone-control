//! The environment variables that point the device tests and `examples/probe.rs` at the agent's
//! APKs. They are test-harness settings, not the daemon's, so they are not in
//! `ictl_protocol::env`, whose lint accepts such names only under a `tests/` directory: the
//! example includes this file from here.

/// Path of `appium-uiautomator2-server-v10.6.6.apk`.
pub const SERVER_APK: &str = "ICTL_U2_SERVER_APK";
/// Path of `appium-uiautomator2-server-debug-androidTest.apk`.
pub const TEST_APK: &str = "ICTL_U2_TEST_APK";
