//! The UiAutomator2 agent on the device: check its APKs, install them, start it, wait until it
//! answers, and tell a live agent from one that only says it is ready.
//!
//! The APKs are not part of this crate: a caller passes their paths. This module reads no
//! environment variables either.

use crate::adb::{Adb, AdbError, AdbTarget, ShellChild, sh_quote};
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
/// installed. This is information, not the test for [`ensure_installed`]: a version says nothing
/// about the test package (its `versionName` is `null`) and not whether an upgrade finished.
pub async fn installed_version(adb: &Adb, target: impl Into<AdbTarget>) -> Result<Option<String>, AdbError> {
    let out = adb.shell(target, &format!("dumpsys package {SERVER_PACKAGE}"), SHELL_TIMEOUT).await?;
    if out.code != 0 {
        return Err(AdbError::Failed(format!(
            "`dumpsys package {SERVER_PACKAGE}` exited with {}: {}",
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

/// SHA-256 of the installed `base.apk` of `package`, lower case; `None` when the package is not
/// installed or the hash cannot be had (then the caller treats the device as not current).
async fn package_hash(adb: &Adb, target: &AdbTarget, package: &str) -> Result<Option<String>, AdbError> {
    let out = adb.shell(target, &format!("pm path {package}"), SHELL_TIMEOUT).await?;
    let Some(path) = (out.code == 0).then(|| base_apk_path(&out.text())).flatten() else {
        return Ok(None);
    };
    // Never `sha256sum` with an empty path: it would hash stdin and "succeed".
    let out = adb.shell(target, &format!("sha256sum {}", sh_quote(&path)), SHELL_TIMEOUT).await?;
    if out.code != 0 {
        return Ok(None);
    }
    Ok(out.text().split_whitespace().next().map(str::to_ascii_lowercase).filter(|h| h.len() == 64))
}

/// The `base.apk` path in `pm path` output. A split install lists one `package:` line per APK.
fn base_apk_path(pm_path: &str) -> Option<String> {
    pm_path
        .lines()
        .filter_map(|line| line.trim().strip_prefix("package:"))
        .find(|path| path.ends_with("/base.apk"))
        .map(str::to_string)
}

/// Install the agent unless the device already holds exactly these APKs: the `base.apk` of the
/// server and of the test package must hash to [`SERVER_APK_SHA256`] and [`TEST_APK_SHA256`].
/// (A version name cannot tell: the test package has none, and an upgrade that stopped half way
/// leaves a new server beside an old test package.) Anything else, including a package that is
/// missing or whose hash cannot be read, installs both: the local files are checked against the
/// hashes first and are not read at all when the device is current. The test package goes in
/// before the server, so a half-finished install shows in the server version too. `true` means
/// it installed.
pub async fn ensure_installed(
    adb: &Adb,
    target: impl Into<AdbTarget>,
    server_apk: &Path,
    test_apk: &Path,
) -> Result<bool, String> {
    ensure_installed_expecting(adb, &target.into(), (server_apk, SERVER_APK_SHA256), (test_apk, TEST_APK_SHA256)).await
}

/// [`ensure_installed`] with the hashes as parameters, so a test need not have the real APKs.
async fn ensure_installed_expecting(
    adb: &Adb,
    target: &AdbTarget,
    (server_apk, server_sha): (&Path, &str),
    (test_apk, test_sha): (&Path, &str),
) -> Result<bool, String> {
    let fail = |e: AdbError| e.to_string();
    let server_now = package_hash(adb, target, SERVER_PACKAGE).await.map_err(fail)?;
    let test_now = package_hash(adb, target, TEST_PACKAGE).await.map_err(fail)?;
    let is = |now: &Option<String>, sha: &str| now.as_deref().is_some_and(|h| h.eq_ignore_ascii_case(sha.trim()));
    if is(&server_now, server_sha) && is(&test_now, test_sha) {
        return Ok(false);
    }
    // Both files are checked before the first is installed: a bad one must not leave half an agent.
    for (apk, sha) in [(server_apk, server_sha), (test_apk, test_sha)] {
        let (apk, sha) = (apk.to_path_buf(), sha.to_string());
        // Hashing a few MB is quick, but it is still blocking work.
        tokio::task::spawn_blocking(move || verify_apk(&apk, &sha)).await.map_err(|e| e.to_string())??;
    }
    adb.install(target, test_apk).await.map_err(fail)?;
    adb.install(target, server_apk).await.map_err(fail)?;
    Ok(true)
}

/// Stop whatever is left of an earlier agent (force-stop of both packages), then start the
/// agent as an instrumentation and return its shell at once.
///
/// The caller owns the child. It should keep calling [`ShellChild::wait`] on it, which drains the
/// device's output; if the agent dies, `wait` returns and [`ShellChild::output_tail`] says why.
/// Dropping or [`ShellChild::kill`]ing it does not stop the agent (observed on an emulator: the
/// agent kept answering); `am force-stop` of both packages does, and the next `start` does that.
pub async fn start(adb: &Adb, target: impl Into<AdbTarget>) -> Result<ShellChild, AdbError> {
    let target = target.into();
    for package in [TEST_PACKAGE, SERVER_PACKAGE] {
        let out = adb.shell(&target, &format!("am force-stop {package}"), SHELL_TIMEOUT).await?;
        if out.code != 0 {
            return Err(AdbError::Failed(format!(
                "`am force-stop {package}` exited with {}: {}",
                out.code,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
    }
    adb.shell_spawn(target, INSTRUMENT).await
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
/// hangs. `/status` is asked over the agent's own connection, where inputs go
/// ([`U2Client::status_on_agent`]), so a half-open link there isn't called working because reads
/// go over USB; the tree is a read. Needs a session on `client` ([`U2Client::new_session`]);
/// without one it is `false`.
pub async fn alive(client: &U2Client) -> bool {
    alive_within(client, ALIVE_WITHIN).await
}

/// [`alive`] with the bound as a parameter, so a test need not wait 5 s. The bound covers both
/// calls together.
async fn alive_within(client: &U2Client, within: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    match tokio::time::timeout_at(deadline, client.status_on_agent()).await {
        Ok(Ok(true)) => {}
        _ => return false,
    }
    let left = deadline.saturating_duration_since(tokio::time::Instant::now());
    matches!(client.source(left).await, Ok(xml) if xml.contains("<hierarchy"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adb::tests::{FakeAdb, accept_service, accept_service_on, packet, read_sync_upload};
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

    /// What the fake device holds and what was done to it.
    #[derive(Default)]
    struct Device {
        /// SHA-256 of the installed server and test package's `base.apk`; `None` is not installed.
        server: Option<String>,
        test: Option<String>,
        /// Version the server package reports to `dumpsys package`.
        server_version: Option<&'static str>,
        /// Every service asked for, and `install <name>` once a `pm install` took.
        log: Vec<String>,
        /// The `pm install` of this file name (`test.apk`, `server.apk`) fails.
        fail_install_of: Option<&'static str>,
        /// What was uploaded, by remote path: the hash `pm install` then puts on the device.
        uploads: Vec<(String, String)>,
    }

    impl Device {
        fn with(server: Option<&str>, test: Option<&str>) -> Arc<Mutex<Device>> {
            Arc::new(Mutex::new(Device {
                server: server.map(str::to_string),
                test: test.map(str::to_string),
                ..Device::default()
            }))
        }
    }

    fn shell_answer(stdout: &str, code: u8) -> Vec<u8> {
        [packet(1, stdout.as_bytes()), packet(3, &[code])].concat()
    }

    /// A device that plays `pm path`, `sha256sum`, `dumpsys package`, `sync:` uploads, `pm install`
    /// and `rm` against `device`. Anything else is a failed test (the handler panics).
    async fn fake_device(device: Arc<Mutex<Device>>) -> FakeAdb {
        FakeAdb::start(move |mut conn| {
            let device = device.clone();
            async move {
                let service = accept_service(&mut conn).await;
                device.lock().unwrap().log.push(service.clone());
                if service == "sync:" {
                    let upload = read_sync_upload(&mut conn).await;
                    let remote = upload.send.split(',').next().unwrap().to_string();
                    device.lock().unwrap().uploads.push((remote, sha256_hex(&upload.chunks.concat())));
                    conn.stream.write_all(&[b"OKAY".as_slice(), &[0; 4]].concat()).await.unwrap();
                    return;
                }
                let cmd = service.strip_prefix("shell,v2,raw:").unwrap_or_else(|| panic!("unexpected {service}"));
                let reply = {
                    let mut d = device.lock().unwrap();
                    if cmd == format!("pm path {SERVER_PACKAGE}") || cmd == format!("pm path {TEST_PACKAGE}") {
                        let (hash, dir) = if cmd.ends_with(".test") { (&d.test, "tst") } else { (&d.server, "srv") };
                        match hash {
                            // A split APK listed before the base: only `base.apk` is the one to hash.
                            Some(_) => shell_answer(
                                &format!(
                                    "package:/data/app/{dir}/split_config.en.apk\npackage:/data/app/{dir}/base.apk\n"
                                ),
                                0,
                            ),
                            None => shell_answer("", 1),
                        }
                    } else if let Some(path) = cmd.strip_prefix("sha256sum ") {
                        let hash = if path.contains("/tst/") { &d.test } else { &d.server };
                        shell_answer(
                            &format!(
                                "{}  {}\n",
                                hash.as_ref().expect("hash of an installed file"),
                                path.trim_matches('\'')
                            ),
                            0,
                        )
                    } else if cmd == format!("dumpsys package {SERVER_PACKAGE}") {
                        let line = d.server_version.map(|v| format!("    versionName={v}\n")).unwrap_or_default();
                        shell_answer(&format!("Packages:\n  Package [x]:\n{line}"), 0)
                    } else if let Some(remote) = cmd.strip_prefix("pm install -r -g ") {
                        let remote = remote.trim_matches('\'').to_string();
                        let name = if remote.ends_with("test.apk") { "test.apk" } else { "server.apk" };
                        if d.fail_install_of == Some(name) {
                            shell_answer("Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE]\n", 1)
                        } else {
                            let hash = d.uploads.iter().rfind(|(r, _)| *r == remote).expect("uploaded first").1.clone();
                            if name == "test.apk" {
                                d.test = Some(hash)
                            } else {
                                d.server = Some(hash)
                            }
                            d.log.push(format!("install {name}"));
                            shell_answer("Success\n", 0)
                        }
                    } else if cmd.starts_with("rm -f ") {
                        shell_answer("", 0)
                    } else {
                        panic!("unexpected command {cmd}")
                    }
                };
                conn.stream.write_all(&reply).await.unwrap();
                let mut rest = Vec::new();
                let _ = conn.stream.read_to_end(&mut rest).await;
            }
        })
        .await
    }

    /// Local APK files whose bytes the tests give hashes for.
    struct Apks {
        _dir: tempfile::TempDir,
        server: std::path::PathBuf,
        test: std::path::PathBuf,
    }

    impl Apks {
        const SERVER: &'static [u8] = b"server bytes";
        const TEST: &'static [u8] = b"test bytes";

        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (server, test) = (dir.path().join("server.apk"), dir.path().join("test.apk"));
            std::fs::write(&server, Self::SERVER).unwrap();
            std::fs::write(&test, Self::TEST).unwrap();
            Self { _dir: dir, server, test }
        }

        async fn ensure(&self, adb: &Adb) -> Result<bool, String> {
            ensure_installed_expecting(
                adb,
                &SERIAL.into(),
                (&self.server, &sha256_hex(Self::SERVER)),
                (&self.test, &sha256_hex(Self::TEST)),
            )
            .await
        }
    }

    fn installs(device: &Mutex<Device>) -> Vec<String> {
        device.lock().unwrap().log.iter().filter(|l| l.starts_with("install ")).cloned().collect()
    }

    #[tokio::test]
    async fn installed_version_reads_version_name() {
        let device = Device::with(None, None);
        device.lock().unwrap().server_version = Some("10.6.6");
        let server = fake_device(device.clone()).await;
        assert_eq!(installed_version(&server.adb(), SERIAL).await.unwrap().as_deref(), Some("10.6.6"));
        device.lock().unwrap().server_version = None;
        assert_eq!(installed_version(&server.adb(), SERIAL).await.unwrap(), None);
        server.finish().await;
    }

    #[test]
    fn base_apk_is_picked_out_of_pm_path() {
        let split = "package:/data/app/x/split_config.xxhdpi.apk\r\npackage:/data/app/x/base.apk\r\n";
        assert_eq!(base_apk_path(split).as_deref(), Some("/data/app/x/base.apk"));
        assert_eq!(base_apk_path("package:/data/app/x/base.apk"), Some("/data/app/x/base.apk".into()));
        assert_eq!(base_apk_path("package:/data/app/x/split_a.apk\n"), None);
        assert_eq!(base_apk_path(""), None);
    }

    #[tokio::test]
    async fn wrong_sha_is_refused_before_install() {
        let dir = tempfile::tempdir().unwrap();
        let (server_apk, test_apk) = (dir.path().join("server.apk"), dir.path().join("test.apk"));
        std::fs::write(&server_apk, b"tampered").unwrap();
        std::fs::write(&test_apk, b"tampered too").unwrap();
        let device = Device::with(None, None);
        let server = fake_device(device.clone()).await;
        let err = ensure_installed(&server.adb(), SERIAL, &server_apk, &test_apk).await.unwrap_err();
        assert!(err.contains("server.apk") && err.contains(SERVER_APK_SHA256), "{err}");
        server.finish().await;
        let log = device.lock().unwrap().log.clone();
        assert!(!log.is_empty(), "the device was looked at first");
        assert!(
            log.iter().all(|s| s.contains("pm path") || s.contains("sha256sum")),
            "nothing but the lookups was sent: {log:?}"
        );
    }

    #[tokio::test]
    async fn matching_hashes_on_the_device_skip_the_install_and_the_files() {
        let device = Device::with(Some(&sha256_hex(Apks::SERVER)), Some(&sha256_hex(Apks::TEST)));
        let server = fake_device(device.clone()).await;
        // The files do not exist: nothing may need them.
        let gone = std::path::Path::new("/nonexistent/agent.apk");
        let ok = ensure_installed_expecting(
            &server.adb(),
            &SERIAL.into(),
            (gone, &sha256_hex(Apks::SERVER)),
            (gone, &sha256_hex(Apks::TEST)),
        )
        .await;
        assert!(!ok.unwrap());
        server.finish().await;
        let log = device.lock().unwrap().log.clone();
        assert!(log.iter().all(|s| s.contains("pm path") || s.contains("sha256sum")), "{log:?}");
        assert_eq!(log.len(), 4, "{log:?}");
    }

    /// The device's hash is compared in either case.
    #[tokio::test]
    async fn on_device_hash_in_upper_case_still_matches() {
        let device = Device::with(Some(&sha256_hex(Apks::SERVER).to_uppercase()), Some(&sha256_hex(Apks::TEST)));
        let server = fake_device(device.clone()).await;
        assert!(!Apks::new().ensure(&server.adb()).await.unwrap());
        server.finish().await;
    }

    /// An interrupted upgrade: the server is new, the test package is an old build.
    #[tokio::test]
    async fn a_stale_test_package_is_reinstalled_though_the_server_is_current() {
        let device = Device::with(Some(&sha256_hex(Apks::SERVER)), Some(&sha256_hex(b"old test build")));
        let server = fake_device(device.clone()).await;
        let apks = Apks::new();
        assert!(apks.ensure(&server.adb()).await.unwrap());
        // The test package first, then the server.
        assert_eq!(installs(&device), ["install test.apk", "install server.apk"]);
        assert!(!apks.ensure(&server.adb()).await.unwrap(), "and now it is current");
        server.finish().await;
        assert_eq!(installs(&device).len(), 2);
    }

    #[tokio::test]
    async fn a_missing_package_is_installed_and_so_is_a_missing_hash() {
        for (server_hash, test_hash) in [(None, Some(sha256_hex(Apks::TEST))), (Some(sha256_hex(Apks::SERVER)), None)] {
            let device = Device::with(server_hash.as_deref(), test_hash.as_deref());
            let server = fake_device(device.clone()).await;
            assert!(Apks::new().ensure(&server.adb()).await.unwrap());
            server.finish().await;
            assert_eq!(installs(&device).len(), 2);
        }
    }

    /// The second install fails (or the process dies between the two): the next call must see
    /// that the device is not current and do both again.
    #[tokio::test]
    async fn an_install_that_stopped_half_way_is_repaired_by_the_next_call() {
        let device = Device::with(Some(&sha256_hex(b"old server")), Some(&sha256_hex(b"old test build")));
        device.lock().unwrap().fail_install_of = Some("server.apk");
        let server = fake_device(device.clone()).await;
        let apks = Apks::new();
        let err = apks.ensure(&server.adb()).await.unwrap_err();
        assert!(err.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE"), "{err}");
        // The test package got through, the server did not.
        assert_eq!(installs(&device), ["install test.apk"]);
        assert_eq!(device.lock().unwrap().test.as_deref(), Some(sha256_hex(Apks::TEST).as_str()));

        device.lock().unwrap().fail_install_of = None;
        assert!(apks.ensure(&server.adb()).await.unwrap(), "the server is still old: install again");
        assert_eq!(installs(&device), ["install test.apk", "install test.apk", "install server.apk"]);
        assert!(!apks.ensure(&server.adb()).await.unwrap());
        server.finish().await;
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

    /// The force-stops and the instrumentation all go to the device's transport, never to its serial: an emulator
    /// started again on the same port is another transport, and gets none of them.
    #[tokio::test]
    async fn agent_start_addresses_the_device_by_transport_id() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let server = FakeAdb::start({
            let seen = seen.clone();
            move |mut conn| {
                let seen = seen.clone();
                async move {
                    let (transport, service) = accept_service_on(&mut conn).await;
                    seen.lock().unwrap().push(transport);
                    if service.contains("force-stop") {
                        conn.stream.write_all(&packet(3, &[0])).await.unwrap();
                    }
                    let mut rest = Vec::new();
                    let _ = conn.stream.read_to_end(&mut rest).await;
                }
            }
        })
        .await;
        let target = AdbTarget::Transport { id: 2, serial: SERIAL.into() };
        let child = start(&server.adb(), &target).await.unwrap();
        child.kill();
        server.finish().await;
        assert_eq!(*seen.lock().unwrap(), ["host:transport-id:2"; 3]);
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
