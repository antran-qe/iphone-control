//! Device test for the agent: install it when needed, start it, wait until it answers, and check
//! that it reads the UI. It lives here, not next to the unit tests, because it reads environment
//! variables, and only integration tests may name `ICTL_*` variables that `ictl_protocol::env`
//! does not list.
//!
//! ```text
//! ICTL_ANDROID_SERIAL=emulator-5554 \
//! ICTL_U2_SERVER_APK=<appium-uiautomator2-server-v10.6.6.apk> \
//! ICTL_U2_TEST_APK=<appium-uiautomator2-server-debug-androidTest.apk> \
//!     cargo test -p ictl-android --test agent_on_device -- --ignored --nocapture
//! ```

use ictl_android::adb::Adb;
use ictl_android::agent::{self, SERVER_PACKAGE, TEST_PACKAGE};
use ictl_android::u2::U2Client;
use std::path::PathBuf;
use std::time::Duration;

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set: see the module docs"))
}

#[tokio::test]
#[ignore = "needs a device: see the module docs"]
async fn agent_starts_and_reads_on_device() {
    let serial = var("ICTL_ANDROID_SERIAL");
    let (server_apk, test_apk) = (PathBuf::from(var("ICTL_U2_SERVER_APK")), PathBuf::from(var("ICTL_U2_TEST_APK")));
    let adb = Adb::default();

    let installed = agent::ensure_installed(&adb, &serial, &server_apk, &test_apk).await.unwrap();
    println!("installed now: {installed}");
    assert_eq!(agent::installed_version(&adb, &serial).await.unwrap().as_deref(), Some(agent::AGENT_VERSION));

    let started = std::time::Instant::now();
    let mut child = agent::start(&adb, &serial).await.unwrap();
    let client = U2Client::new(adb.clone(), serial.clone());
    let ready = tokio::select! {
        ready = agent::wait_ready(&client, Duration::from_secs(30)) => ready,
        // `am instrument` ending now means the agent did not start; its last words say why.
        exit = child.wait() => panic!("the agent exited with {exit:?}: {}", child.output_tail()),
    };
    let ready = ready.unwrap_or_else(|e| panic!("not ready: {e}; output: {}", child.output_tail()));
    println!("ready after {ready:?} (from the poll; {:?} from before `start`)", started.elapsed());

    client.new_session().await.unwrap();
    assert!(agent::alive(&client).await, "the agent is ready but does not read the UI");

    // Leave the device as found: the agent is not left running.
    child.kill();
    for package in [TEST_PACKAGE, SERVER_PACKAGE] {
        adb.shell(&serial, &format!("am force-stop {package}"), Duration::from_secs(10)).await.unwrap();
    }
}
