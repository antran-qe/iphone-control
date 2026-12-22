//! Run the shared loops end to end on a device: start the agent, list what is on screen and,
//! with `--tap`, tap an element by its text and wait for the screen to settle. Each step prints
//! its result and how long it took.
//!
//! ```text
//! ICTL_U2_SERVER_APK=<appium-uiautomator2-server-v10.6.6.apk> \
//! ICTL_U2_TEST_APK=<appium-uiautomator2-server-debug-androidTest.apk> \
//!     cargo run -p ictl-android --example probe -- --serial <serial> [--tap <text>]
//! ```
//!
//! The device must be unlocked. The agent is stopped again at the end.

use ictl_android::adb::Adb;
use ictl_android::agent::{self, SERVER_PACKAGE, TEST_PACKAGE};
use ictl_android::identity;
use ictl_android::oem;
use ictl_android::surface::{self, AndroidSurface};
use ictl_android::u2::U2Client;
use ictl_behavior::Caches;
use ictl_behavior::run::{self, TapTarget};
use ictl_protocol::ElementSelector;
use std::path::PathBuf;
use std::time::{Duration, Instant};

// The variables' names live under `tests/`, where the lint of `ictl_protocol::env` lets a test
// harness name its own.
#[path = "../tests/support/device_env.rs"]
mod device_env;

const USAGE: &str = "usage: probe --serial <serial> [--tap <text>]";

fn var(name: &str) -> PathBuf {
    PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set: see the module docs")))
}

/// Run `step`, print its name and how long it took, and give back its result.
async fn timed<T>(name: &str, step: impl Future<Output = T>) -> T {
    let started = Instant::now();
    let out = step.await;
    println!("== {name}: {:.3} s", started.elapsed().as_secs_f64());
    out
}

#[tokio::main]
async fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let (mut serial, mut tap) = (None, None);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--serial" => serial = args.next(),
            "--tap" => tap = args.next(),
            _ => return Err(USAGE.into()),
        }
    }
    let serial = serial.ok_or(USAGE)?;
    let (server_apk, test_apk) = (var(device_env::SERVER_APK), var(device_env::TEST_APK));
    let adb = Adb::default();

    let props = timed("getprop", adb.getprops(&serial)).await.map_err(|e| e.to_string())?;
    println!("id: {}", identity::device_id(&props, &serial)?);
    let profile = oem::detect(&props);
    println!("profile: {} (verified: {})", profile.name, profile.verified);
    let display = timed("display", surface::read_display(&adb, &serial)).await?;
    println!("display: {:?}", display.geometry());

    let installed = timed("ensure_installed", agent::ensure_installed(&adb, &serial, &server_apk, &test_apk)).await?;
    println!("installed now: {installed}");
    let mut child = timed("start", agent::start(&adb, &serial)).await.map_err(|e| e.to_string())?;
    let client = U2Client::new(adb.clone(), serial.clone().into());
    let ready = timed("wait_ready", async {
        tokio::select! {
            ready = agent::wait_ready(&client, Duration::from_secs(30)) => ready.map_err(|e| e.to_string()),
            exit = child.wait() => Err(format!("the agent exited with {exit:?}: {}", child.output_tail())),
        }
    })
    .await?;
    println!("ready after {ready:?}");

    let result = probe(adb.clone(), serial.clone(), tap.as_deref()).await;

    // Leave the device as found: the agent is not left running.
    child.kill();
    for package in [TEST_PACKAGE, SERVER_PACKAGE] {
        adb.shell(&serial, &format!("am force-stop {package}"), Duration::from_secs(10))
            .await
            .map_err(|e| e.to_string())?;
    }
    result
}

async fn probe(adb: Adb, serial: String, tap: Option<&str>) -> Result<(), String> {
    let mut s = timed("connect", AndroidSurface::connect(adb, serial.into())).await?;
    let mut c = Caches::default();
    let (list, _) = timed("list_elements", run::list_elements(&mut s, &mut c, "", 30, Duration::ZERO))
        .await
        .map_err(|e| e.message)?;
    println!("{list}");
    let Some(text) = tap else { return Ok(()) };

    let sel = ElementSelector::default();
    // The tree just listed is reused: the tap checks the foreground app and the orientation first.
    let target = TapTarget { text, index: 0, max_age: Duration::from_secs(5), scroll: None, selector: &sel };
    let (said, missed) =
        timed("tap_element", run::tap_element(&mut s, &mut c, target, &mut || true)).await.map_err(|e| e.message)?;
    println!("{said} (tapped nothing: {missed})");
    // What the daemon does after an action: the tree and picture read before it are no longer
    // the screen, and with nothing tapped there is nothing to compare the screen with.
    (c.elements, c.screenshot) = (None, None);
    if missed {
        c.before_action = None;
    }
    let settled = timed("settle", run::settle(&mut s, &mut c, Duration::from_secs(3))).await.map_err(|e| e.message)?;
    println!("{settled}");
    // A settled tree is cached and listed as it is; a settled picture leaves the tree to read.
    let (after, _) =
        timed("list_elements (settled)", run::list_elements(&mut s, &mut c, "", 15, Duration::from_secs(5)))
            .await
            .map_err(|e| e.message)?;
    println!("{after}");
    Ok(())
}
