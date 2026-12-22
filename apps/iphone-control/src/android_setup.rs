//! The Android phone's part of `iphone-control setup`: wait for a device adb lets us use, say what is left to do on
//! it, and check the agent's APK files are in place. The iOS counterpart is [`crate::setup::device_setup`].
//!
//! Nothing is downloaded here (that comes with the agent's own distribution): a missing file is named, with where
//! to put it, where the official release is and the hash it must have.

use std::path::Path;
use std::time::Duration;

use anyhow::bail;
use ictl_android::adb::EndpointState;
use ictl_android::agent::{AGENT_VERSION, SERVER_APK_SHA256, TEST_APK_SHA256, verify_apk};
use ictl_android_daemon::devices::{Found, PropsCache, device_label, discover};

use crate::Cli;

/// How long the phone step waits for a device to be allowed
const WAIT: Duration = Duration::from_secs(60);
const POLL_EVERY: Duration = Duration::from_secs(2);

/// What adb reaches, as far as the phone step is concerned
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Seen {
    /// At least one device that can be used: its description
    Ready(Vec<String>),
    /// Only a device that hasn't allowed USB debugging yet
    NotAllowed,
    Nothing,
}

pub(crate) fn seen(found: &Found) -> Seen {
    if !found.devices.is_empty() {
        return Seen::Ready(found.devices.iter().map(|d| device_label(&found.info(&d.id))).collect());
    }
    if found.unusable.iter().any(|e| e.state == EndpointState::Unauthorized) {
        return Seen::NotAllowed;
    }
    Seen::Nothing
}

/// One of the agent's two APK files
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct AgentFile<'a> {
    pub path: &'a Path,
    pub name: String,
    pub url: String,
    pub sha256: &'static str,
}

/// The release the files come from, `https://github.com/appium/appium-uiautomator2-server/releases/download/v<version>/`
fn release_url(name: &str) -> String {
    format!("https://github.com/appium/appium-uiautomator2-server/releases/download/v{AGENT_VERSION}/{name}")
}

pub(crate) fn agent_files<'a>(server: &'a Path, test: &'a Path) -> [AgentFile<'a>; 2] {
    let server_name = format!("appium-uiautomator2-server-v{AGENT_VERSION}.apk");
    let test_name = "appium-uiautomator2-server-debug-androidTest.apk".to_owned();
    [
        AgentFile { path: server, url: release_url(&server_name), name: server_name, sha256: SERVER_APK_SHA256 },
        AgentFile { path: test, url: release_url(&test_name), name: test_name, sha256: TEST_APK_SHA256 },
    ]
}

/// What is wrong with the agent's files, as lines to print; empty when both are there with the right hash
pub(crate) fn apk_report(files: &[AgentFile<'_>]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut wrong = Vec::new();
    for f in files {
        if let Err(e) = verify_apk(f.path, f.sha256) {
            if f.path.exists() {
                lines.push(format!("  {e}"));
            }
            wrong.push(f);
        }
    }
    if wrong.is_empty() {
        return lines;
    }
    lines.push(
        ictl_l10n::tr!(
            "  还缺 Android agent 的 APK 文件（这一步不会自动下载）。把它们放到这里：",
            "  The Android agent's APK files are missing (setup doesn't download them). Put them here:"
        )
        .to_owned(),
    );
    for f in &wrong {
        lines.push(format!("    {}", f.path.display()));
    }
    lines.push(
        ictl_l10n::tr!(
            "  官方发布的文件和它们的 SHA-256（放进去的文件必须一致）：",
            "  The official release files and their SHA-256 (the files you put there must match):"
        )
        .to_owned(),
    );
    for f in &wrong {
        lines.push(format!("    {}\n      SHA-256 {}", f.url, f.sha256));
    }
    lines.push(
        ictl_l10n::tr!(
            "  放好后不用重启守护进程，它下次连接设备时会装上；也可以再运行 iphone-control setup 确认。",
            "  Once they are there, no restart is needed: the daemon installs them the next time it connects to the device; or run iphone-control setup again to check."
        )
        .to_owned(),
    );
    lines
}

/// The phone's part of the guide: wait for an Android device that has allowed USB debugging, then check the agent's
/// files. Needs the daemon running ([`crate::guide`] starts it first)
pub(crate) async fn phone(cli: &Cli) -> anyhow::Result<()> {
    let cfg = ictl_android_daemon::Config::from_env(&cli.data_dir)?;
    println!(
        "{}",
        ictl_l10n::tr!(
            "  等待 Android 设备：用数据线接好，并在开发者选项里打开 USB 调试",
            "  Waiting for the Android device: plug it in with a data cable and turn on USB debugging in Developer options"
        )
    );
    let deadline = tokio::time::Instant::now() + WAIT;
    let mut cache = PropsCache::new();
    let mut told_to_allow = false;
    let mut last_error: Option<String>;
    let ready = loop {
        match discover(&cfg.adb, &mut cache).await {
            Ok(found) => {
                last_error = None;
                match seen(&found) {
                    Seen::Ready(devices) => break devices,
                    Seen::NotAllowed if !told_to_allow => {
                        told_to_allow = true;
                        println!(
                            "{}",
                            ictl_l10n::tr!(
                                "  手机上弹出「允许 USB 调试」时，点「允许」（可以勾上「一律允许」）",
                                "  When the phone asks “Allow USB debugging?”, tap Allow (you can tick “Always allow from this computer”)"
                            )
                        );
                    }
                    Seen::NotAllowed | Seen::Nothing => {}
                }
            }
            Err(e) => last_error = Some(e.to_string()),
        }
        if tokio::time::Instant::now() >= deadline {
            let why = last_error.map(|e| format!(" ({e})")).unwrap_or_default();
            bail!(
                "{}{why}",
                if told_to_allow {
                    ictl_l10n::tr!(
                        "1 分钟内手机没有允许 USB 调试：在手机上点「允许」，再运行 iphone-control setup",
                        "The phone didn't allow USB debugging within a minute: tap Allow on it, then run iphone-control setup again"
                    )
                } else {
                    ictl_l10n::tr!(
                        "1 分钟内没检测到 Android 设备：用数据线接好、打开 USB 调试，再运行 iphone-control setup",
                        "No Android device detected within a minute: plug it in with a data cable, turn on USB debugging, then run iphone-control setup again"
                    )
                }
            );
        }
        tokio::time::sleep(POLL_EVERY).await;
    };
    for d in &ready {
        println!("{}", ictl_l10n::trf!("  手机 {}", "  Phone {}", d));
    }
    let (server, test) = &cfg.agent_apks;
    let report = apk_report(&agent_files(server, test));
    if report.is_empty() {
        println!("{}", ictl_l10n::tr!("  agent 的 APK 文件已就绪", "  The agent's APK files are in place"));
    }
    for line in report {
        println!("{line}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ictl_l10n::{Lang, with_lang};

    #[test]
    fn missing_agent_apks_print_the_path_the_urls_and_the_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let (server, test) = (dir.path().join("server.apk"), dir.path().join("test.apk"));
        let files = agent_files(&server, &test);
        for lang in [Lang::En, Lang::Zh] {
            let text = with_lang(lang, || apk_report(&files)).join("\n");
            assert!(text.contains(server.to_str().unwrap()) && text.contains(test.to_str().unwrap()), "{text}");
            assert!(
                text.contains(
                    "https://github.com/appium/appium-uiautomator2-server/releases/download/v10.6.6/appium-uiautomator2-server-v10.6.6.apk"
                ),
                "{text}"
            );
            assert!(
                text.contains(
                    "https://github.com/appium/appium-uiautomator2-server/releases/download/v10.6.6/appium-uiautomator2-server-debug-androidTest.apk"
                ),
                "{text}"
            );
            assert!(text.contains(SERVER_APK_SHA256) && text.contains(TEST_APK_SHA256), "{text}");
        }
        let en = with_lang(Lang::En, || apk_report(&files)).join("\n");
        assert!(!en.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c) || ('\u{3000}'..='\u{303f}').contains(&c)));
    }

    /// Only what is missing or wrong is named; with both right there is nothing to say
    #[test]
    fn present_agent_apks_say_nothing_and_a_wrong_one_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let (server, test) = (dir.path().join("server.apk"), dir.path().join("test.apk"));
        std::fs::write(&server, b"not the agent").unwrap();
        let files = agent_files(&server, &test);
        let text = with_lang(Lang::En, || apk_report(&files)).join("\n");
        assert!(text.contains("SHA-256 of") && text.contains(&format!("expected {SERVER_APK_SHA256}")), "{text}");
        assert!(text.contains(&format!("    {}", server.display())), "the wrong file is listed too: {text}");
        assert!(text.contains(&format!("    {}", test.display())), "{text}");
        let missing_only = with_lang(Lang::En, || apk_report(&agent_files(&server, &test)[1..])).join("\n");
        assert!(!missing_only.contains("server.apk"), "{missing_only}");
    }

    #[test]
    fn the_phone_step_tells_a_device_from_one_that_has_not_allowed_usb_debugging() {
        use ictl_android::adb::Endpoint;
        let endpoint =
            |state| Endpoint { serial: "0A1B2C3D4E5F".into(), state, transport_id: Some(1), model: None, usb: true };
        let found = |unusable| Found { unusable, ..Found::default() };
        assert_eq!(seen(&Found::default()), Seen::Nothing);
        let id = ictl_android::identity::DeviceId::Real("0A1B2C3D4E5F".into());
        let device =
            ictl_android::identity::Device { id: id.clone(), endpoints: vec![endpoint(EndpointState::Device)] };
        let props = [
            ("ro.product.model".to_owned(), "Pixel 8a".to_owned()),
            ("ro.build.version.release".to_owned(), "16".to_owned()),
        ];
        let ready = Found {
            devices: vec![device],
            props: [(id, props.into_iter().collect())].into(),
            unusable: vec![endpoint(EndpointState::Unauthorized)],
            ..Found::default()
        };
        let seen_ready = with_lang(Lang::En, || seen(&ready));
        assert_eq!(seen_ready, Seen::Ready(vec!["Pixel 8a (Pixel 8a Android 16, 0A1B2C3D4E5F)".to_owned()]));
        assert_eq!(seen(&found(vec![endpoint(EndpointState::Offline)])), Seen::Nothing);
        assert_eq!(seen(&found(vec![endpoint(EndpointState::Unauthorized)])), Seen::NotAllowed);
    }
}
