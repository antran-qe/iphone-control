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
use ictl_android::ops::{AndroidOps, BACK, FocusedField, HOME};
use ictl_android::surface::AndroidSurface;
use ictl_android::u2::U2Client;
use ictl_behavior::Surface;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set: see the module docs"))
}

/// Install the agent when needed, start it and wait until it answers.
async fn start_agent(adb: &Adb, serial: &str) -> ictl_android::adb::ShellChild {
    let (server_apk, test_apk) = (PathBuf::from(var("ICTL_U2_SERVER_APK")), PathBuf::from(var("ICTL_U2_TEST_APK")));
    agent::ensure_installed(adb, serial, &server_apk, &test_apk).await.unwrap();
    let mut child = agent::start(adb, serial).await.unwrap();
    let client = U2Client::new(adb.clone(), serial.into());
    let ready = tokio::select! {
        ready = agent::wait_ready(&client, Duration::from_secs(60)) => ready,
        exit = child.wait() => panic!("the agent exited with {exit:?}: {}", child.output_tail()),
    };
    ready.unwrap_or_else(|e| panic!("not ready: {e}; output: {}", child.output_tail()));
    child
}

/// Stop the agent: dropping its shell does not ([`agent::start`]).
async fn stop_agent(adb: &Adb, serial: &str, child: ictl_android::adb::ShellChild) {
    child.kill();
    for package in [TEST_PACKAGE, SERVER_PACKAGE] {
        adb.shell(serial, &format!("am force-stop {package}"), Duration::from_secs(10)).await.unwrap();
    }
}

/// Ask `read` every 300 ms until `done` holds of its answer, for at most `max`; the last answer.
async fn poll<T: std::fmt::Debug>(max: Duration, mut read: impl AsyncFnMut() -> T, done: impl Fn(&T) -> bool) -> T {
    let started = Instant::now();
    loop {
        let answer = read().await;
        if done(&answer) || started.elapsed() > max {
            return answer;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// Settings' search on the emulator: the field gets the focus, text goes in through the agent
/// (replacing, then adding) and through `input text`, and Back takes the keyboard down. Only on
/// an emulator: it types into Settings' search.
///
/// ```text
/// ICTL_ANDROID_SERIAL=emulator-5554 ICTL_U2_SERVER_APK=<server apk> ICTL_U2_TEST_APK=<test apk> \
///     cargo test -p ictl-android --test agent_on_device -- --ignored ops_on_emulator
/// ```
#[tokio::test]
#[ignore = "needs an emulator: see the module docs"]
async fn ops_on_emulator() {
    let serial = var("ICTL_ANDROID_SERIAL");
    assert!(serial.starts_with("emulator-"), "{serial} is not an emulator: this test types into its Settings");
    let adb = Adb::default();
    let child = start_agent(&adb, &serial).await;
    let mut s = AndroidSurface::connect(adb.clone(), serial.clone().into()).await.unwrap();
    let id = ictl_android::identity::device_id(s.device_props(), &serial);
    assert!(matches!(id, Ok(ictl_android::identity::DeviceId::Emulator(_))), "{id:?}");
    assert_eq!(s.geometry().rotation, 0, "the emulator is upright");

    // Settings from its home page, not the page it was left on. Its search is another package's
    // activity, which a run that failed half-way leaves open.
    let out = s
        .shell(
            "am force-stop com.google.android.settings.intelligence; am force-stop com.android.settings; \
             am start -W -a android.settings.SETTINGS",
            Duration::from_secs(60),
        )
        .await
        .unwrap();
    assert_eq!(out.code, 0, "{}", out.text());
    let tree = poll(
        Duration::from_secs(20),
        async || s.tree().await.unwrap(),
        |t| t.elements.iter().any(|e| e.label == "Search Settings"),
    )
    .await;
    let search = tree.elements.iter().find(|e| e.label == "Search Settings").expect("Settings' search bar");
    assert!(!s.ime_shown().await.unwrap(), "no keyboard before the search is tapped");
    s.tap((search.center.0 as f64, search.center.1 as f64)).await.unwrap();

    // The search opens with an animation, and a field that has the focus during it may still
    // refuse `setText`: wait until the same field has kept the focus for half a second.
    let (field, _) = poll(
        Duration::from_secs(15),
        async || {
            let first = s.focused_field().await.unwrap();
            tokio::time::sleep(Duration::from_millis(500)).await;
            (first, s.focused_field().await.unwrap())
        },
        |(first, then)| first.is_some() && first == then,
    )
    .await;
    let FocusedField { id, kind, text, .. } = field.expect("a focused field after tapping the search bar");
    println!("focused: {kind} holding {text:?}");
    assert_eq!(kind, "TextField");
    assert_eq!(text, "", "the empty field reads as empty, not as its hint");

    let field_text = async |s: &mut AndroidSurface| s.focused_field().await.unwrap().map(|f| f.text);
    s.set_text(&id, "wi", true).await.unwrap();
    assert_eq!(field_text(&mut s).await.as_deref(), Some("wi"));
    s.set_text(&id, "fi", false).await.unwrap();
    assert_eq!(field_text(&mut s).await.as_deref(), Some("wifi"), "added, not replaced");
    s.input_text_ascii(" x").await.unwrap();
    let typed =
        poll(Duration::from_secs(5), async || field_text(&mut s).await, |t| t.as_deref() == Some("wifi x")).await;
    assert_eq!(typed.as_deref(), Some("wifi x"));
    s.set_text(&id, "wifi", true).await.unwrap();
    assert_eq!(field_text(&mut s).await.as_deref(), Some("wifi"));

    s.key(BACK).await.unwrap();
    let shown = poll(Duration::from_secs(5), async || s.ime_shown().await.unwrap(), |shown| !shown).await;
    assert!(!shown, "Back took the keyboard down");

    // Leave the emulator as found: on its home screen, the agent not running.
    s.key(BACK).await.unwrap();
    s.key(HOME).await.unwrap();
    stop_agent(&adb, &serial, child).await;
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
    let client = U2Client::new(adb.clone(), serial.clone().into());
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
