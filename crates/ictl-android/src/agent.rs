//! The UiAutomator2 agent on the device: check its APKs, install them, start it, wait until it
//! answers, and tell a live agent from one that only says it is ready.
//!
//! The APKs are not part of this crate: a caller passes their paths. This module reads no
//! environment variables either.

use crate::adb::{Adb, AdbError, ShellChild};
use crate::http::HttpError;
use crate::u2::{U2Client, U2Error};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::Duration;

/// The agent version this crate is built and tested against.
pub const AGENT_VERSION: &str = "10.6.6";
/// SHA-256 of `appium-uiautomator2-server-v10.6.6.apk`.
pub const SERVER_APK_SHA256: &str = "8ff760a2a86b487f53090fbdcd5b0360e67d02bb811887d527a9557b0d59c80d";
/// SHA-256 of `appium-uiautomator2-server-debug-androidTest.apk`.
pub const TEST_APK_SHA256: &str = "e6f729287d72351388fd66597c35b69988b9091a7011954bf92a55d416cb1e1c";
pub const SERVER_PACKAGE: &str = "io.appium.uiautomator2.server";
pub const TEST_PACKAGE: &str = "io.appium.uiautomator2.server.test";

/// The agent runs as an instrumentation of its test package, and stays in the foreground until
/// it is stopped.
const INSTRUMENT: &str = "am instrument -w -e disableAnalytics true \
     io.appium.uiautomator2.server.test/androidx.test.runner.AndroidJUnitRunner";
/// The pause between two polls of [`wait_ready`].
const POLL_EVERY: Duration = Duration::from_millis(200);
/// How long [`alive`] lets the agent take to read the UI tree.
const ALIVE_WITHIN: Duration = Duration::from_secs(5);
/// `dumpsys` and `am force-stop` are quick; this only stops a frozen device from holding a call.
const SHELL_TIMEOUT: Duration = Duration::from_secs(15);

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Check that the file at `path` has the SHA-256 `expected_sha256` (hex, either case). The message
/// says which file and both hashes, so a wrong download is easy to tell from a missing file.
pub fn verify_apk(path: &Path, expected_sha256: &str) -> Result<(), String> {
    let bytes = std::fs::read(path)
        .map_err(|e| ictl_l10n::trf!("无法读取 {0}：{1}", "Cannot read {0}: {1}", path.display(), e))?;
    let actual = sha256_hex(&bytes);
    if actual.eq_ignore_ascii_case(expected_sha256.trim()) {
        return Ok(());
    }
    Err(ictl_l10n::trf!(
        "{0} 的 SHA-256 是 {1}，应为 {2}",
        "SHA-256 of {0} is {1}, expected {2}",
        path.display(),
        actual,
        expected_sha256
    ))
}

/// The `versionName` of the agent's server package on the device, or `None` when it is not
/// installed.
pub async fn installed_version(adb: &Adb, serial: &str) -> Result<Option<String>, AdbError> {
    package_version(adb, serial, SERVER_PACKAGE).await
}

async fn package_version(adb: &Adb, serial: &str, package: &str) -> Result<Option<String>, AdbError> {
    let out = adb.shell(serial, &format!("dumpsys package {package}"), SHELL_TIMEOUT).await?;
    if out.code != 0 {
        return Err(AdbError::Failed(format!(
            "`dumpsys package {package}` exited with {}: {}",
            out.code,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out
        .text()
        .lines()
        .find_map(|line| line.trim().strip_prefix("versionName="))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty()))
}

/// Install the agent when the device lacks the server package at [`AGENT_VERSION`] or lacks the
/// test package. The
/// files are checked against [`SERVER_APK_SHA256`] and [`TEST_APK_SHA256`] before anything is
/// sent to the device, and are not read at all when the device is up to date. `true` means it
/// installed.
pub async fn ensure_installed(adb: &Adb, serial: &str, server_apk: &Path, test_apk: &Path) -> Result<bool, String> {
    ensure_installed_expecting(adb, serial, (server_apk, SERVER_APK_SHA256), (test_apk, TEST_APK_SHA256)).await
}

/// [`ensure_installed`] with the hashes as parameters, so a test need not have the real APKs.
async fn ensure_installed_expecting(
    adb: &Adb,
    serial: &str,
    (server_apk, server_sha): (&Path, &str),
    (test_apk, test_sha): (&Path, &str),
) -> Result<bool, String> {
    let fail = |e: AdbError| e.to_string();
    let server_now = package_version(adb, serial, SERVER_PACKAGE).await.map_err(fail)?;
    let test_now = package_version(adb, serial, TEST_PACKAGE).await.map_err(fail)?;
    // The test package has no `versionName` (the device says `null`), so for it only being there
    // can be checked.
    if server_now.as_deref() == Some(AGENT_VERSION) && test_now.is_some() {
        return Ok(false);
    }
    // Both files are checked before the first is installed: a bad one must not leave half an agent.
    for (apk, sha) in [(server_apk, server_sha), (test_apk, test_sha)] {
        let (apk, sha) = (apk.to_path_buf(), sha.to_string());
        // Hashing a few MB is quick, but it is still blocking work.
        tokio::task::spawn_blocking(move || verify_apk(&apk, &sha)).await.map_err(|e| e.to_string())??;
    }
    adb.install(serial, server_apk).await.map_err(fail)?;
    adb.install(serial, test_apk).await.map_err(fail)?;
    Ok(true)
}

/// Stop whatever is left of an earlier agent (force-stop of both packages), then start the
/// agent as an instrumentation and return its shell at once.
///
/// The caller owns the child. It should keep calling [`ShellChild::wait`] on it, which drains the
/// device's output; if the agent dies, `wait` returns and [`ShellChild::output_tail`] says why.
/// Dropping or [`ShellChild::kill`]ing it does not stop the agent (observed on an emulator: the
/// agent kept answering); `am force-stop` of both packages does, and the next `start` does that.
pub async fn start(adb: &Adb, serial: &str) -> Result<ShellChild, AdbError> {
    for package in [TEST_PACKAGE, SERVER_PACKAGE] {
        let out = adb.shell(serial, &format!("am force-stop {package}"), SHELL_TIMEOUT).await?;
        if out.code != 0 {
            return Err(AdbError::Failed(format!(
                "`am force-stop {package}` exited with {}: {}",
                out.code,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
    }
    adb.shell_spawn(serial, INSTRUMENT).await
}

/// Poll `/status` every 200 ms until it says ready, and return how long that took. Each poll is
/// cut short at `max`, so the call as a whole never runs longer than `max`. When time runs out
/// the error is the last one a poll gave (the agent is not listening yet, say), or says that the
/// last poll got no answer.
pub async fn wait_ready(client: &U2Client, max: Duration) -> Result<Duration, U2Error> {
    let started = tokio::time::Instant::now();
    let deadline = started + max;
    let last = loop {
        let failed = match tokio::time::timeout_at(deadline, client.status()).await {
            Ok(Ok(true)) => return Ok(started.elapsed()),
            Ok(Ok(false)) => None,
            Ok(Err(e)) => Some(e),
            Err(_) => {
                break Some(U2Error::Transport(HttpError::Sent(ictl_l10n::trf!(
                    "{0:?} 内 /status 没有回复",
                    "no answer to /status within {0:?}",
                    max
                ))));
            }
        };
        if tokio::time::Instant::now() + POLL_EVERY >= deadline {
            break failed;
        }
        tokio::time::sleep(POLL_EVERY).await;
    };
    Err(last.unwrap_or_else(|| U2Error::Agent {
        status: 200,
        message: ictl_l10n::trf!("{0:?} 内 /status 没有变为就绪", "/status did not become ready within {0:?}", max),
    }))
}

/// Whether the agent works: `/status` says ready **and** the UI tree reads within 5 seconds.
/// `/status` alone is not enough: an agent whose connection to the UI framework broke (after
/// `adb tcpip`, in the spike) goes on answering `ready: true` while every tree read fails or
/// hangs. Needs a session on `client` ([`U2Client::new_session`]); without one it is `false`.
pub async fn alive(client: &U2Client) -> bool {
    alive_within(client, ALIVE_WITHIN).await
}

/// [`alive`] with the bound as a parameter, so a test need not wait 5 s. The bound covers both
/// calls together.
async fn alive_within(client: &U2Client, within: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    match tokio::time::timeout_at(deadline, client.status()).await {
        Ok(Ok(true)) => {}
        _ => return false,
    }
    let left = deadline.saturating_duration_since(tokio::time::Instant::now());
    matches!(client.source(left).await, Ok(xml) if xml.contains("<hierarchy"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adb::tests::{FakeAdb, accept_service, packet};
    use crate::u2::tests::{Answer, FakeU2, SESSION_ID, SOURCE, STATUS};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const SERIAL: &str = "emulator-5554";

    fn source_path() -> String {
        format!("/session/{SESSION_ID}/source")
    }

    /// `/status` says ready; the tree is whatever `source` is.
    fn agent_answering(source: fn() -> Answer) -> impl Fn(&crate::u2::tests::Seen) -> Answer + Send + Sync + 'static {
        move |seen| match seen.path.as_str() {
            "/status" => Answer::Json(200, STATUS.into()),
            p if p == source_path() => source(),
            other => panic!("unexpected request {other}"),
        }
    }

    #[tokio::test]
    async fn healthy_is_alive() {
        let fake = FakeU2::start(agent_answering(|| Answer::Json(200, SOURCE.into()))).await;
        assert!(alive(&fake.client_in_session()).await);
        fake.finish().await;
    }

    /// What the spike saw after `adb tcpip`: `/status` is still ready, the tree cannot be read.
    #[tokio::test]
    async fn zombie_is_not_alive() {
        let fake = FakeU2::start(agent_answering(|| {
            Answer::Json(
                500,
                r#"{"value":{"error":"unknown error","message":"Timed out waiting for the root AccessibilityNodeInfo"}}"#
                    .into(),
            )
        }))
        .await;
        let client = fake.client_in_session();
        // `/status` alone would call it healthy.
        assert!(client.status().await.unwrap());
        assert!(!alive(&client).await);
        fake.finish().await;
    }

    #[tokio::test]
    async fn hung_source_is_not_alive() {
        let fake = FakeU2::start(agent_answering(|| Answer::Silent)).await;
        let client = fake.client_in_session();
        let started = Instant::now();
        assert!(!alive_within(&client, Duration::from_millis(300)).await);
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(250), "{took:?}");
        assert!(took < Duration::from_secs(3), "{took:?}");
        fake.finish().await;
    }

    #[tokio::test]
    async fn hung_status_is_not_alive_within_the_bound_either() {
        let fake = FakeU2::start(|_| Answer::Silent).await;
        let started = Instant::now();
        assert!(!alive_within(&fake.client_in_session(), Duration::from_millis(300)).await);
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        fake.finish().await;
    }

    #[tokio::test]
    async fn not_ready_or_not_a_tree_is_not_alive() {
        let fake = FakeU2::start(|_| Answer::Json(200, r#"{"value":{"ready":false}}"#.into())).await;
        assert!(!alive(&fake.client_in_session()).await);
        // It never got as far as reading the tree.
        assert!(fake.seen().iter().all(|s| s.path == "/status"), "{:?}", fake.seen());
        fake.finish().await;

        let fake = FakeU2::start(agent_answering(|| Answer::Json(200, r#"{"value":"<error/>"}"#.into()))).await;
        assert!(!alive(&fake.client_in_session()).await);
        fake.finish().await;
    }

    #[tokio::test]
    async fn without_a_session_the_tree_cannot_be_read() {
        let fake = FakeU2::start(|_| Answer::Json(200, STATUS.into())).await;
        assert!(!alive(&fake.client()).await);
        fake.finish().await;
    }

    #[tokio::test]
    async fn wait_ready_returns_how_long_it_took() {
        let polls = Arc::new(Mutex::new(0));
        let fake = FakeU2::start({
            let polls = polls.clone();
            move |_| {
                let mut polls = polls.lock().unwrap();
                *polls += 1;
                // Refused twice (the agent is still starting), then ready.
                match *polls {
                    1 => Answer::Json(200, r#"{"value":{"ready":false}}"#.into()),
                    2 => Answer::Json(500, r#"{"value":{"message":"starting"}}"#.into()),
                    _ => Answer::Json(200, STATUS.into()),
                }
            }
        })
        .await;
        let took = wait_ready(&fake.client(), Duration::from_secs(10)).await.unwrap();
        assert_eq!(*polls.lock().unwrap(), 3);
        assert!(took >= Duration::from_millis(400), "two sleeps of 200 ms: {took:?}");
        assert!(took < Duration::from_secs(5), "{took:?}");
        fake.finish().await;
    }

    #[tokio::test]
    async fn wait_ready_gives_up_with_the_last_error() {
        let fake = FakeU2::start(|_| Answer::Json(500, r#"{"value":{"message":"still starting"}}"#.into())).await;
        let started = Instant::now();
        let err = wait_ready(&fake.client(), Duration::from_millis(700)).await.unwrap_err();
        assert!(matches!(&err, U2Error::Agent { status: 500, message } if message == "still starting"), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        assert!(fake.seen().len() >= 2, "it polled more than once");
        fake.finish().await;
    }

    #[tokio::test]
    async fn wait_ready_gives_up_when_never_ready() {
        let fake = FakeU2::start(|_| Answer::Json(200, r#"{"value":{"ready":false}}"#.into())).await;
        let err = wait_ready(&fake.client(), Duration::from_millis(500)).await.unwrap_err();
        assert!(matches!(err, U2Error::Agent { status: 200, .. }), "{err:?}");
        fake.finish().await;
    }

    /// `status()` waits 5 s for an answer, but `wait_ready` is bounded by its own `max`.
    #[tokio::test]
    async fn wait_ready_bounds_each_poll_by_what_is_left() {
        let fake = FakeU2::start(|_| Answer::Silent).await;
        let started = Instant::now();
        let err = wait_ready(&fake.client(), Duration::from_millis(400)).await.unwrap_err();
        let took = started.elapsed();
        assert!(matches!(err, U2Error::Transport(_)), "{err:?}");
        assert!(took >= Duration::from_millis(350), "{took:?}");
        assert!(took < Duration::from_secs(2), "{took:?}");
        fake.finish().await;
    }

    #[test]
    fn verify_apk_accepts_the_right_hash_and_refuses_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let apk = dir.path().join("agent.apk");
        std::fs::write(&apk, b"not really an apk").unwrap();
        let actual = sha256_hex(b"not really an apk");
        let wrong = "0".repeat(64);
        let err = verify_apk(&apk, &wrong).unwrap_err();
        assert!(err.contains(&actual) && err.contains(&wrong) && err.contains("agent.apk"), "{err}");
        verify_apk(&apk, &actual).unwrap();
        verify_apk(&apk, &actual.to_uppercase()).unwrap();
        let missing = verify_apk(&dir.path().join("nope.apk"), &actual).unwrap_err();
        assert!(missing.contains("nope.apk"), "{missing}");
    }

    /// A fake device that answers `dumpsys package` with `versions` (server, test) and records
    /// every service the client asks for. Anything but a dumpsys is answered with a failure.
    async fn device_with(versions: [Option<&'static str>; 2]) -> (FakeAdb, Arc<Mutex<Vec<String>>>) {
        let services = Arc::new(Mutex::new(Vec::new()));
        let server = FakeAdb::start({
            let services = services.clone();
            move |mut conn| {
                let services = services.clone();
                async move {
                    let service = accept_service(&mut conn).await;
                    services.lock().unwrap().push(service.clone());
                    let reply = match service.as_str() {
                        s if s == format!("shell,v2,raw:dumpsys package {SERVER_PACKAGE}") => dumpsys(versions[0]),
                        s if s == format!("shell,v2,raw:dumpsys package {TEST_PACKAGE}") => dumpsys(versions[1]),
                        _ => packet(2, b"unexpected\n").into_iter().chain(packet(3, &[1])).collect(),
                    };
                    conn.stream.write_all(&reply).await.unwrap();
                    // A client that moved on (a `sync:` upload) may still write: take it before hanging up.
                    let mut rest = Vec::new();
                    let _ = conn.stream.read_to_end(&mut rest).await;
                }
            }
        })
        .await;
        (server, services)
    }

    /// A `dumpsys package` answer: the version appears in a couple of places, as on a device.
    fn dumpsys(version: Option<&str>) -> Vec<u8> {
        let text = match version {
            Some(v) => format!(
                "Activity Resolver Table:\n\nPackages:\n  Package [x] (abc):\n    userId=10200\n    versionCode=278 minSdk=26 targetSdk=34\n    versionName={v}\n    flags=[ DEBUGGABLE ]\n"
            ),
            None => "Unable to find package: x\n".into(),
        };
        [packet(1, text.as_bytes()), packet(3, &[0])].concat()
    }

    #[tokio::test]
    async fn installed_version_reads_version_name() {
        let (server, _) = device_with([Some("10.6.6"), None]).await;
        assert_eq!(installed_version(&server.adb(), SERIAL).await.unwrap().as_deref(), Some("10.6.6"));
        server.finish().await;
        let (server, _) = device_with([None, None]).await;
        assert_eq!(installed_version(&server.adb(), SERIAL).await.unwrap(), None);
        server.finish().await;
    }

    #[tokio::test]
    async fn wrong_sha_is_refused_before_install() {
        let dir = tempfile::tempdir().unwrap();
        let (server_apk, test_apk) = (dir.path().join("server.apk"), dir.path().join("test.apk"));
        std::fs::write(&server_apk, b"tampered").unwrap();
        std::fs::write(&test_apk, b"tampered too").unwrap();
        let (server, services) = device_with([None, None]).await;
        let err = ensure_installed(&server.adb(), SERIAL, &server_apk, &test_apk).await.unwrap_err();
        assert!(err.contains("server.apk") && err.contains(SERVER_APK_SHA256), "{err}");
        server.finish().await;
        let services = services.lock().unwrap().clone();
        assert!(!services.is_empty(), "the versions were looked at first");
        assert!(
            services.iter().all(|s| s.starts_with("shell,v2,raw:dumpsys package ")),
            "nothing but the version lookups was sent: {services:?}"
        );
    }

    #[tokio::test]
    async fn current_version_is_not_installed_again() {
        let (server, services) = device_with([Some(AGENT_VERSION), Some("null")]).await;
        // The files do not even exist: nothing needs them.
        let gone = std::path::Path::new("/nonexistent/agent.apk");
        assert!(!ensure_installed(&server.adb(), SERIAL, gone, gone).await.unwrap());
        server.finish().await;
        assert_eq!(services.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_missing_test_package_counts_as_not_installed() {
        // The server package is current but its test package is not there (a half-done earlier
        // install). The files are wrong, so the hash check stops it: install was due, not started.
        let (server, services) = device_with([Some(AGENT_VERSION), None]).await;
        let dir = tempfile::tempdir().unwrap();
        let apk = dir.path().join("a.apk");
        std::fs::write(&apk, b"x").unwrap();
        let err = ensure_installed(&server.adb(), SERIAL, &apk, &apk).await.unwrap_err();
        assert!(err.contains("a.apk"), "{err}");
        server.finish().await;
        assert!(services.lock().unwrap().iter().all(|s| s.contains("dumpsys")));
    }

    #[tokio::test]
    async fn files_that_match_their_hashes_are_pushed_to_the_device() {
        let (server, services) = device_with([Some("9.0.0"), Some("null")]).await;
        let dir = tempfile::tempdir().unwrap();
        let (server_apk, test_apk) = (dir.path().join("server.apk"), dir.path().join("test.apk"));
        std::fs::write(&server_apk, b"server bytes").unwrap();
        std::fs::write(&test_apk, b"test bytes").unwrap();
        let sha = sha256_hex;
        // The fake device refuses `sync:`: the install fails, after the hashes passed.
        let err = ensure_installed_expecting(
            &server.adb(),
            SERIAL,
            (&server_apk, &sha(b"server bytes")),
            (&test_apk, &sha(b"test bytes")),
        )
        .await;
        assert!(err.is_err());
        server.finish().await;
        let services = services.lock().unwrap().clone();
        assert!(services.iter().any(|s| s == "sync:"), "{services:?}");
    }

    #[tokio::test]
    async fn start_force_stops_both_packages_then_instruments() {
        let services = Arc::new(Mutex::new(Vec::new()));
        let server = FakeAdb::start({
            let services = services.clone();
            move |mut conn| {
                let services = services.clone();
                async move {
                    let service = accept_service(&mut conn).await;
                    services.lock().unwrap().push(service.clone());
                    if service.contains("force-stop") {
                        conn.stream.write_all(&packet(3, &[0])).await.unwrap();
                    }
                    // `am instrument` stays open until the client lets go.
                    let mut rest = Vec::new();
                    let _ = conn.stream.read_to_end(&mut rest).await;
                }
            }
        })
        .await;
        let child = start(&server.adb(), SERIAL).await.unwrap();
        child.kill();
        server.finish().await;
        assert_eq!(
            *services.lock().unwrap(),
            [
                format!("shell,v2,raw:am force-stop {TEST_PACKAGE}"),
                format!("shell,v2,raw:am force-stop {SERVER_PACKAGE}"),
                "shell,v2,raw:am instrument -w -e disableAnalytics true \
                 io.appium.uiautomator2.server.test/androidx.test.runner.AndroidJUnitRunner"
                    .to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn start_stops_when_force_stop_fails() {
        let server = FakeAdb::start(|mut conn| async move {
            accept_service(&mut conn).await;
            conn.stream.write_all(&[packet(2, b"Error: boom\n"), packet(3, &[255])].concat()).await.unwrap();
        })
        .await;
        let err = start(&server.adb(), SERIAL).await.unwrap_err();
        assert!(err.to_string().contains("boom"), "{err}");
        server.finish().await;
    }
}
