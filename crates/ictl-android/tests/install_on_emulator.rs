//! Device test for `Adb::install`, against a running emulator. It lives here, not next to the
//! unit tests, because it reads environment variables, and only integration tests may name
//! `ICTL_*` variables that `ictl_protocol::env` does not list.
//!
//! ```text
//! ICTL_ANDROID_SERIAL=emulator-5554 ICTL_U2_TEST_APK=<test apk> [ICTL_U2_SERVER_APK=<server apk>] \
//!     cargo test -p ictl-android -- --ignored install_on_emulator
//! ```
//!
//! It uninstalls the agent first, so with a phone's serial it does nothing and passes, with a
//! note: `cargo test -p ictl-android -- --ignored` runs the device tests on a phone as well.

use ictl_android::adb::Adb;
use std::path::Path;
use std::time::Duration;

/// Installs the U2 test APK (and the server APK when given) and checks the package is there and
/// that no temp file is left on the device.
#[tokio::test]
#[ignore = "needs an emulator: see the module docs"]
async fn install_on_emulator() {
    let serial = std::env::var("ICTL_ANDROID_SERIAL").expect("ICTL_ANDROID_SERIAL");
    if !serial.starts_with("emulator-") {
        println!("install_on_emulator: skipped, {serial} is not an emulator (it would uninstall the agent from it)");
        return;
    }
    let adb = Adb::default();
    let mut apks =
        vec![(std::env::var("ICTL_U2_TEST_APK").expect("ICTL_U2_TEST_APK"), "io.appium.uiautomator2.server.test")];
    if let Ok(server_apk) = std::env::var("ICTL_U2_SERVER_APK") {
        apks.push((server_apk, "io.appium.uiautomator2.server"));
    }
    for (apk, package) in apks {
        // Start from nothing: `-r` over an existing install would pass without installing anything.
        adb.shell(&serial, &format!("pm uninstall {package}"), Duration::from_secs(30)).await.unwrap();
        let before = installed_packages(&adb, &serial, package).await;
        assert!(!before.iter().any(|l| l == &format!("package:{package}")), "{package} is still installed: {before:?}");

        adb.install(&serial, Path::new(&apk)).await.unwrap();
        // `pm list packages <name>` matches by prefix (`...server` also lists `...server.test`), so
        // look for the whole line.
        let after = installed_packages(&adb, &serial, package).await;
        assert!(after.iter().any(|l| l == &format!("package:{package}")), "{package} is not installed: {after:?}");

        let name = Path::new(&apk).file_name().unwrap().to_str().unwrap();
        let left =
            adb.shell(&serial, &format!("ls /data/local/tmp/ictl-{name}"), Duration::from_secs(10)).await.unwrap();
        assert_ne!(left.code, 0, "the temp file was left behind");
    }
}

/// The lines of `pm list packages <package>`.
async fn installed_packages(adb: &Adb, serial: &str, package: &str) -> Vec<String> {
    let out = adb.shell(serial, &format!("pm list packages {package}"), Duration::from_secs(10)).await.unwrap();
    out.text().lines().map(|l| l.trim().to_string()).collect()
}
