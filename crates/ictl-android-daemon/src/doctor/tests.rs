//! The Android doctor report, over facts made by hand, in both languages

use std::path::PathBuf;

use ictl_android::adb::{Endpoint, EndpointState};
use ictl_android::agent::AGENT_VERSION;
use ictl_android::oem::{self, OemProfile};
use ictl_l10n::{Lang, with_lang};

use super::*;

fn profile(name: &str) -> &'static OemProfile {
    oem::profiles().iter().find(|p| p.name == name).expect("profile")
}

fn apks(source: ApkSource) -> ApkFacts {
    ApkFacts {
        source,
        server: Ok(()),
        test: Ok(()),
        paths: (PathBuf::from("/data/android-agent/v1/server.apk"), PathBuf::from("/data/android-agent/v1/test.apk")),
    }
}

fn host() -> HostFacts {
    HostFacts { adb: Ok(Found::default()), apks: apks(ApkSource::DataDir) }
}

fn device() -> DeviceFacts {
    DeviceFacts {
        label: "Pixel 8a · Android 16".into(),
        emulator_avd: None,
        oem: profile("google"),
        agent_state: AgentFacts::Ready,
        installed_version: Ok(Some(AGENT_VERSION.into())),
        stay_on: Ok("3".into()),
        adb_auth_timeout: Ok("0".into()),
        passcode_seen: false,
        passcode_saved: false,
        unlock_disabled: false,
    }
}

fn endpoint(serial: &str, state: EndpointState) -> Endpoint {
    Endpoint { serial: serial.into(), state, transport_id: Some(1), model: None, usb: true }
}

fn host_with_unusable(state: EndpointState) -> HostFacts {
    let found = Found { unusable: vec![endpoint("0A1B2C3D4E5F", state)], ..Found::default() };
    HostFacts { adb: Ok(found), apks: apks(ApkSource::DataDir) }
}

/// The report in each language: `(zh, en)`
fn both(host: &HostFacts, device: Option<&DeviceFacts>) -> [(Lang, String); 2] {
    [Lang::En, Lang::Zh].map(|l| (l, with_lang(l, || report(host, device))))
}

#[track_caller]
fn has(text: &str, lang: Lang, needle: &str) {
    assert!(text.contains(needle), "{lang:?}: missing {needle:?} in\n{text}");
}

#[test]
fn adb_server_down_says_how_to_start_it() {
    let h = HostFacts { adb: Err("connection refused".into()), apks: apks(ApkSource::DataDir) };
    for (lang, text) in both(&h, None) {
        has(&text, lang, "❌");
        has(&text, lang, "connection refused");
        has(&text, lang, "\n     → ");
        has(&text, lang, "adb start-server");
        has(&text, lang, "brew install --cask android-platform-tools");
        has(&text, lang, "apt install adb");
        let device_head = if lang == Lang::En { "== Device" } else { "== 设备" };
        assert!(!text.lines().any(|l| l == device_head), "{lang:?}: device group with adb down\n{text}");
        assert!(!text.contains("== Device settings") && !text.contains("== 设备设置"), "{lang:?}\n{text}");
    }
}

#[test]
fn no_device_says_to_turn_on_usb_debugging() {
    for (lang, text) in both(&host(), None) {
        has(&text, lang, "❌");
        has(&text, lang, if lang == Lang::En { "USB debugging" } else { "USB 调试" });
        has(&text, lang, "\n     → ");
    }
}

#[test]
fn unauthorized_offline_and_no_permissions_each_have_their_hint() {
    let cases = [
        (EndpointState::Unauthorized, "Allow", "允许"),
        (EndpointState::Offline, "adb kill-server", "adb kill-server"),
        (EndpointState::NoPermissions("insufficient permissions for device".into()), "udev", "udev"),
        (EndpointState::Other("recovery".into()), "boot the phone normally", "正常开机"),
    ];
    for (state, en, zh) in cases {
        let h = host_with_unusable(state.clone());
        for (lang, text) in both(&h, None) {
            has(&text, lang, "0A1B2C3D4E5F");
            has(&text, lang, "\n     → ");
            has(&text, lang, if lang == Lang::En { en } else { zh });
        }
    }
}

#[test]
fn emulator_shows_its_avd_name() {
    let d = DeviceFacts { emulator_avd: Some("ictl-ci".into()), ..device() };
    for (lang, text) in both(&host(), Some(&d)) {
        has(&text, lang, "ictl-ci");
        has(&text, lang, "ℹ️");
    }
}

#[test]
fn apks_missing_say_run_setup() {
    let mut a = apks(ApkSource::Missing);
    a.server = Err("sha256 is aaa, expected bbb".into());
    a.test = Err("No such file".into());
    let h = HostFacts { adb: Ok(Found::default()), apks: a };
    for (lang, text) in both(&h, None) {
        has(&text, lang, "❌");
        has(&text, lang, "→ ");
        has(&text, lang, "iphone-control setup");
        // verify_apk's own text, so a read error doesn't look like "missing"
        has(&text, lang, "sha256 is aaa, expected bbb");
        has(&text, lang, "No such file");
    }
    let h = HostFacts { adb: Ok(Found::default()), apks: apks(ApkSource::Bundled(PathBuf::from("/opt/ictl/share"))) };
    for (lang, text) in both(&h, None) {
        has(&text, lang, "✅");
        has(&text, lang, "/opt/ictl/share");
    }
    let h = HostFacts { adb: Ok(Found::default()), apks: apks(ApkSource::DataDir) };
    for (lang, text) in both(&h, None) {
        has(&text, lang, "/data/android-agent/v1");
    }
}

/// The source is fixed when the daemon starts: `setup` may have downloaded both files since. With both checking out,
/// the APKs are fine where they are, and no one is told to run setup
#[test]
fn apks_missing_at_start_but_in_place_now_are_fine() {
    let h = HostFacts { adb: Ok(Found::default()), apks: apks(ApkSource::Missing) };
    for (lang, text) in both(&h, None) {
        let line = text.lines().skip_while(|l| *l != "== Android agent").nth(1).expect("an APK line");
        assert!(line.starts_with("✅ "), "{lang:?}: {line}");
        has(line, lang, "/data/android-agent/v1");
        assert!(!text.contains("iphone-control setup"), "{lang:?}\n{text}");
    }
}

#[test]
fn a_wrong_env_apk_says_to_fix_the_variable_not_to_run_setup() {
    let mut a = apks(ApkSource::Env);
    a.test = Err("Permission denied".into());
    let h = HostFacts { adb: Ok(Found::default()), apks: a };
    for (lang, text) in both(&h, None) {
        has(&text, lang, "❌");
        has(&text, lang, ictl_protocol::env::U2_TEST_APK);
        has(&text, lang, "Permission denied");
        assert!(!text.contains("iphone-control setup"), "{lang:?}\n{text}");
    }
    let h = HostFacts { adb: Ok(Found::default()), apks: apks(ApkSource::Env) };
    for (lang, text) in both(&h, None) {
        has(&text, lang, "✅");
        has(&text, lang, ictl_protocol::env::U2_SERVER_APK);
    }
}

#[test]
fn agent_wrong_version_and_starting_with_error() {
    let d = DeviceFacts { installed_version: Ok(Some("9.0.0".into())), ..device() };
    for (lang, text) in both(&host(), Some(&d)) {
        has(&text, lang, "⚠️");
        has(&text, lang, "9.0.0");
        has(&text, lang, "10.6.6");
    }
    let d = DeviceFacts { agent_state: AgentFacts::Starting { last_error: Some("boom".into()) }, ..device() };
    for (lang, text) in both(&host(), Some(&d)) {
        has(&text, lang, "❌");
        has(&text, lang, "boom");
    }
    let d =
        DeviceFacts { installed_version: Ok(None), agent_state: AgentFacts::Starting { last_error: None }, ..device() };
    for (lang, text) in both(&host(), Some(&d)) {
        assert!(!text.contains('❌') && !text.contains("⚠️"), "{lang:?}\n{text}");
    }
}

#[test]
fn stay_awake_off_is_a_warning_and_nothing_is_changed() {
    let d = DeviceFacts { stay_on: Ok("0".into()), ..device() };
    for (lang, text) in both(&host(), Some(&d)) {
        has(&text, lang, "⚠️");
        has(&text, lang, if lang == Lang::En { "Developer options > Stay awake" } else { "开发者选项 > 保持唤醒" });
        // doctor reads only: it never says it changes or will change a setting
        for said in ["will turn", "will enable", "will change", "已为你", "已自动", "会自动打开", "will be turned on"]
        {
            assert!(!text.contains(said), "{lang:?}: {said:?} in\n{text}");
        }
    }
    let ok = device();
    for (lang, text) in both(&host(), Some(&ok)) {
        assert!(!text.contains("⚠️"), "{lang:?}\n{text}");
    }
}

#[test]
fn adb_auth_timeout_zero_is_fine_and_other_values_say_where_to_turn_it_off() {
    let ok = device();
    for (lang, text) in both(&host(), Some(&ok)) {
        has(&text, lang, if lang == Lang::En { "never expires" } else { "不会过期" });
    }
    let d = DeviceFacts { adb_auth_timeout: Ok("604800000".into()), ..device() };
    for (lang, text) in both(&host(), Some(&d)) {
        has(&text, lang, "ℹ️");
        has(&text, lang, "Disable adb authorization timeout");
    }
}

/// The line of the report that is about the passcode, and the lines of the "Device settings" group
fn passcode_line(lang: Lang, text: &str) -> Option<String> {
    let word = if lang == Lang::En { "nlock" } else { "解锁" };
    let settings = if lang == Lang::En { "== Device settings" } else { "== 设备设置" };
    let group: Vec<&str> =
        text.lines().skip_while(|l| *l != settings).skip(1).take_while(|l| !l.starts_with("== ")).collect();
    // a setting of the phone's: in that group, not in the device's
    let lines: Vec<&str> = group.into_iter().filter(|l| l.contains(word) && !l.starts_with("     → ")).collect();
    assert!(lines.len() <= 1, "{lang:?}: {lines:?}");
    let all: Vec<&str> = text.lines().filter(|l| l.contains(word) && !l.starts_with("     → ")).collect();
    assert_eq!(all.len(), lines.len(), "{lang:?}: a passcode line outside the settings group\n{text}");
    lines.first().map(|l| (*l).to_owned())
}

#[test]
fn doctor_saved_passcode_is_ok() {
    let d = DeviceFacts { passcode_saved: true, passcode_seen: true, ..device() };
    for (lang, text) in both(&host(), Some(&d)) {
        let line = passcode_line(lang, &text).expect("a passcode line");
        let want = if lang == Lang::En {
            "✅ Auto-unlock: a passcode is saved for this phone"
        } else {
            "✅ 自动解锁：已为这台手机保存锁屏密码"
        };
        assert_eq!(line, want, "{lang:?}");
    }
}

#[test]
fn doctor_disabled_says_unlock_reset() {
    let d = DeviceFacts { passcode_saved: true, unlock_disabled: true, ..device() };
    for (lang, text) in both(&host(), Some(&d)) {
        let line = passcode_line(lang, &text).expect("a passcode line");
        assert!(line.starts_with("❌ "), "{lang:?}: {line}");
        has(&text, lang, "iphone-control unlock-reset");
        has(&text, lang, if lang == Lang::En { "saved passcode" } else { "保存的密码" });
    }
}

#[test]
fn doctor_seen_without_saved_says_passcode_set() {
    let d = DeviceFacts { passcode_seen: true, ..device() };
    for (lang, text) in both(&host(), Some(&d)) {
        let line = passcode_line(lang, &text).expect("a passcode line");
        assert!(line.starts_with("ℹ️ "), "{lang:?}: {line}");
        has(&line, lang, "iphone-control passcode set");
    }
}

#[test]
fn doctor_nothing_seen_nothing_saved_says_nothing() {
    for (lang, text) in both(&host(), Some(&device())) {
        assert_eq!(passcode_line(lang, &text), None, "{lang:?}");
        assert!(!text.contains(if lang == Lang::En { "passcode" } else { "密码" }), "{lang:?}\n{text}");
    }
}

#[test]
fn doctor_never_prints_a_digit_of_a_passcode_line() {
    let d = DeviceFacts { passcode_saved: true, unlock_disabled: true, passcode_seen: true, ..device() };
    for (lang, text) in both(&host(), Some(&d)) {
        let line = passcode_line(lang, &text).unwrap();
        assert!(!line.chars().any(|c| c.is_ascii_digit()), "{lang:?}: {line}");
    }
}

#[test]
fn samsung_profile_lists_its_checks_as_unverified() {
    let samsung = profile("samsung");
    let d = DeviceFacts { oem: samsung, ..device() };
    for (lang, text) in both(&host(), Some(&d)) {
        has(&text, lang, if lang == Lang::En { "== Samsung (maker)" } else { "== Samsung（品牌）" });
        for c in &samsung.doctor {
            let (title, hint) = if lang == Lang::En { (&c.title_en, &c.hint_en) } else { (&c.title_zh, &c.hint_zh) };
            has(&text, lang, title);
            has(&text, lang, hint);
        }
        assert_eq!(samsung.doctor.len(), 2);
        // the titles are problems, so they are offered as things to look for, not as facts or as things to confirm
        has(
            &text,
            lang,
            if lang == Lang::En {
                "ℹ️ Check whether: Auto Blocker is on"
            } else {
                "ℹ️ 请看看是否：自动防护"
            },
        );
        has(
            &text,
            lang,
            if lang == Lang::En { "not verified on a device of this maker" } else { "未在该品牌真机上验证" },
        );
    }
    // Google: verified, nothing of its own to check, no group
    let d = DeviceFacts { oem: profile("google"), ..device() };
    for (lang, text) in both(&host(), Some(&d)) {
        assert!(!text.contains("(maker)") && !text.contains("（品牌）"), "{lang:?}\n{text}");
        assert!(!text.lines().any(|l| l == "== Maker" || l == "== 品牌"), "{lang:?}\n{text}");
    }
    // a maker with no profile of its own: one line saying the checks are the generic ones
    let d = DeviceFacts { oem: profile("generic"), ..device() };
    for (lang, text) in both(&host(), Some(&d)) {
        let group: Vec<&str> =
            text.lines().skip_while(|l| *l != if lang == Lang::En { "== Maker" } else { "== 品牌" }).collect();
        assert_eq!(group.len(), 2, "{lang:?}\n{text}");
        assert!(group[1].starts_with("ℹ️ "), "{lang:?}: {}", group[1]);
        has(
            group[1],
            lang,
            if lang == Lang::En {
                "No maker profile matches this phone"
            } else {
                "没有与这台手机的品牌匹配的配置"
            },
        );
        has(group[1], lang, if lang == Lang::En { "generic checks" } else { "通用的检查" });
        assert!(!text.contains("(maker)") && !text.contains("（品牌）"), "{lang:?}\n{text}");
    }
    // a maker with no checks of its own but not verified still says so
    let d = DeviceFacts { oem: profile("vivo"), ..device() };
    for (lang, text) in both(&host(), Some(&d)) {
        has(
            &text,
            lang,
            if lang == Lang::En { "not verified on a device of this maker" } else { "未在该品牌真机上验证" },
        );
    }
}

#[test]
fn a_fact_that_could_not_be_read_is_a_warning_for_that_line_only() {
    let d = DeviceFacts { stay_on: Err("timeout".into()), ..device() };
    for (lang, text) in both(&host(), Some(&d)) {
        let warned: Vec<_> = text.lines().filter(|l| l.starts_with("⚠️ ")).collect();
        assert_eq!(warned.len(), 1, "{lang:?}\n{text}");
        has(warned[0], lang, "timeout");
        for group in ["== adb", "== Android agent"] {
            has(&text, lang, group);
        }
        has(&text, lang, if lang == Lang::En { "== Device settings" } else { "== 设备设置" });
        has(&text, lang, if lang == Lang::En { "== Device" } else { "== 设备" });
    }
}

#[test]
fn every_line_uses_the_ios_markers() {
    let broken = HostFacts { adb: Err("refused".into()), apks: apks(ApkSource::Missing) };
    let unauthorized = host_with_unusable(EndpointState::NoPermissions("x".into()));
    let d_all = DeviceFacts {
        emulator_avd: Some("ictl-ci".into()),
        oem: profile("samsung"),
        agent_state: AgentFacts::Starting { last_error: Some("boom".into()) },
        installed_version: Ok(Some("9.0.0".into())),
        stay_on: Ok("0".into()),
        adb_auth_timeout: Err("x".into()),
        passcode_seen: true,
        passcode_saved: true,
        unlock_disabled: true,
        ..device()
    };
    let cases = [(&broken, None), (&unauthorized, None), (&host(), Some(&device())), (&host(), Some(&d_all))];
    for (h, d) in cases {
        for (lang, text) in both(h, d) {
            for line in text.lines().filter(|l| !l.is_empty()) {
                let ok = line.starts_with("== ")
                    || ["✅ ", "⚠️ ", "❌ ", "ℹ️ "].iter().any(|m| line.starts_with(m))
                    || line.starts_with("     → ");
                assert!(ok, "{lang:?}: {line:?}");
            }
            // the groups come in this order
            let heads: Vec<&str> = text.lines().filter(|l| l.starts_with("== ")).collect();
            assert!(heads.len() >= 2, "{heads:?}");
        }
    }
}

#[test]
fn groups_come_in_the_documented_order() {
    let d = DeviceFacts { oem: profile("samsung"), ..device() };
    let text = with_lang(Lang::En, || report(&host(), Some(&d)));
    let heads: Vec<&str> = text.lines().filter(|l| l.starts_with("== ")).collect();
    assert_eq!(heads, ["== adb", "== Device", "== Android agent", "== Device settings", "== Samsung (maker)"]);
}

// What the daemon gathers and says when asked `doctor`: a fake adb server and a scripted device, never a real one

mod daemon {
    use std::time::{Duration, Instant};

    use ictl_android::agent::AGENT_VERSION;
    use ictl_protocol::{DeviceState, Request};

    use crate::core::CallCtx;
    use crate::dispatch::tests::{rig_on, text};
    use crate::fake_adb::{FakeAdb, FakeEndpoint};

    const STAY_ON: &str = "settings get global stay_on_while_plugged_in";
    const AUTH_TIME: &str = "settings get global adb_allowed_connection_time";
    const SERVER_DUMP: &str = "dumpsys package io.appium.uiautomator2.server";

    /// The emulator the rig controls ([`crate::dispatch::tests::EMULATOR`]), on the fake adb
    fn emulator() -> FakeEndpoint {
        FakeEndpoint::device("emulator-5554", 1)
            .prop("ro.boot.qemu.avd_name", "ictl-ci")
            .prop("ro.product.manufacturer", "Google")
            .prop("ro.product.model", "sdk_gphone64_arm64")
            .prop("ro.build.version.release", "16")
    }

    #[tokio::test]
    async fn doctor_answers_with_no_device() {
        let adb = FakeAdb::start(vec![]).await;
        let r = rig_on(Some(adb.adb()), None, DeviceState::Absent).await;
        r.d.inner.lock().await.current = None;
        let said = text(r.call(Request::Doctor, CallCtx::default()).await);
        assert!(said.contains("== adb\n✅ The adb server is running"), "{said}");
        assert!(said.contains("❌ adb found no phone"), "{said}");
        assert!(said.contains("== Android agent"), "{said}");
        assert!(!said.contains("== Device settings"), "no phone, no settings: {said}");
        adb.finish().await;
    }

    #[tokio::test]
    async fn doctor_answers_when_adb_hangs() {
        let adb = FakeAdb::silent().await;
        // a device is controlled, and adb says nothing to every question about it too
        let r = rig_on(Some(adb.adb()), None, DeviceState::Ready).await;
        let started = Instant::now();
        let handling =
            ictl_l10n::scope(ictl_l10n::Lang::En, r.d.handle(Request::Doctor, Instant::now(), CallCtx::default()));
        let said = text(tokio::time::timeout(Duration::from_secs(12), handling).await.expect("answered within 12 s"));
        assert!(started.elapsed() < Duration::from_secs(12));
        let adb_group: Vec<_> = said.lines().skip_while(|l| *l != "== adb").skip(1).take(1).collect();
        assert!(adb_group[0].starts_with("❌ Can't reach adb"), "{said}");
        assert!(!said.contains("== Device\n"), "{said}");
    }

    #[tokio::test]
    async fn doctor_reads_the_device_without_changing_it() {
        let adb = FakeAdb::start(vec![emulator().shell(STAY_ON, "0\n").shell(AUTH_TIME, "0\n").shell(
            SERVER_DUMP,
            &format!("Packages:\n  Package [io.appium.uiautomator2.server]\n    versionName={AGENT_VERSION}\n"),
        )])
        .await;
        let r = rig_on(Some(adb.adb()), Some(crate::dispatch::tests::device()), DeviceState::Ready).await;
        let said = text(r.call(Request::Doctor, CallCtx::default()).await);
        assert!(said.contains(AGENT_VERSION), "{said}");
        assert!(said.contains("⚠️ Stay awake is off"), "{said}");
        assert!(said.contains("✅ adb authorization never expires"), "{said}");
        assert!(said.contains("✅ The agent is running and ready"), "{said}");
        let sent = adb.shells();
        for cmd in &sent {
            for forbidden in ["put", "locksettings", "svc", "am ", "pm "] {
                assert!(!cmd.contains(forbidden), "doctor sent {cmd:?}");
            }
            assert!([STAY_ON, AUTH_TIME, SERVER_DUMP].contains(&cmd.as_str()), "a command outside the script: {cmd:?}");
        }
        assert_eq!(sent.len(), 3, "each read once: {sent:?}");
        // the device's own agent was not asked anything either
        assert!(r.ops().await.is_empty());
        adb.finish().await;
    }

    /// The passcode line comes from what is saved for the controlled phone: nothing, a PIN, a PIN whose auto-unlock
    /// is off. doctor reads the files' existence only, never the PIN
    #[tokio::test]
    async fn doctor_reports_what_is_saved_for_the_controlled_phone() {
        let adb = FakeAdb::start(vec![emulator().shell(STAY_ON, "3\n").shell(AUTH_TIME, "0\n")]).await;
        let r = rig_on(Some(adb.adb()), Some(crate::dispatch::tests::device()), DeviceState::Ready).await;
        let id = ictl_android::identity::DeviceId::parse(crate::dispatch::tests::EMULATOR).unwrap();
        let secrets = crate::secrets::Secrets::new(&r.d.cfg.root);
        let said = text(r.call(Request::Doctor, CallCtx::default()).await);
        assert!(!said.contains("Auto-unlock"), "nothing saved, nothing seen: {said}");
        let file = secrets.passcode_file(&id);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "1234").unwrap();
        let said = text(r.call(Request::Doctor, CallCtx::default()).await);
        assert!(said.contains("✅ Auto-unlock: a passcode is saved for this phone"), "{said}");
        assert!(!said.contains("1234"), "{said}");
        secrets.flag(&id).disable("t").unwrap();
        let said = text(r.call(Request::Doctor, CallCtx::default()).await);
        assert!(said.contains("❌ Auto-unlock is off after a failed unlock"), "{said}");
        assert!(said.contains("iphone-control unlock-reset"), "{said}");
        adb.finish().await;
    }

    #[tokio::test]
    async fn a_setting_that_is_not_a_number_reads_as_unreadable_not_as_on() {
        // a failing command prints nothing, or an error's text on its output
        let adb = FakeAdb::start(vec![
            emulator().shell(STAY_ON, "").shell(AUTH_TIME, "Exception occurred while executing 'get'\n"),
        ])
        .await;
        let r = rig_on(Some(adb.adb()), Some(crate::dispatch::tests::device()), DeviceState::Ready).await;
        let said = text(r.call(Request::Doctor, CallCtx::default()).await);
        assert!(said.contains("⚠️ Couldn't read the Stay awake setting"), "{said}");
        assert!(said.contains("⚠️ Couldn't read the adb authorization timeout"), "{said}");
        assert!(!said.contains("✅ Stay awake is on"), "{said}");
        assert!(!said.contains("✅ adb authorization never expires"), "{said}");
        adb.finish().await;
    }

    /// `settings get` prints `null` for a setting never changed: that is Android's default, not an unreadable value.
    /// Stay awake is off by default; the adb authorization timeout is on (7 days)
    #[tokio::test]
    async fn an_unset_setting_reads_as_androids_default() {
        let adb = FakeAdb::start(vec![emulator().shell(STAY_ON, "null\n").shell(AUTH_TIME, "null\n")]).await;
        let r = rig_on(Some(adb.adb()), Some(crate::dispatch::tests::device()), DeviceState::Ready).await;
        let said = text(r.call(Request::Doctor, CallCtx::default()).await);
        assert!(said.contains("⚠️ Stay awake is off"), "{said}");
        assert!(said.contains("ℹ️ adb authorization expires"), "{said}");
        assert!(said.contains("Disable adb authorization timeout"), "{said}");
        assert!(!said.contains("Couldn't read the Stay awake") && !said.contains("Couldn't read the adb"), "{said}");
        adb.finish().await;
    }

    /// The state stays `Ready` for a while after the agent stops answering (the supervisor restarts it after a few
    /// missed checks): doctor asks the agent itself, and says so when it doesn't answer
    #[tokio::test]
    async fn an_agent_that_does_not_answer_is_not_said_to_be_ready() {
        let adb = FakeAdb::start(vec![emulator()]).await;
        let dead = crate::dispatch::tests::device().with_alive(false);
        let r = rig_on(Some(adb.adb()), Some(dead), DeviceState::Ready).await;
        let said = text(r.call(Request::Doctor, CallCtx::default()).await);
        assert!(said.contains("⚠️ The agent isn't answering"), "{said}");
        assert!(!said.contains("✅ The agent is running and ready"), "{said}");
        // nothing was sent to the device's agent but the status read
        assert!(r.ops().await.is_empty());
        adb.finish().await;
    }

    /// An agent that answers now but missed the supervisor's last check is not called ready either
    #[tokio::test]
    async fn an_agent_with_a_missed_check_is_not_said_to_be_ready() {
        let adb = FakeAdb::start(vec![emulator()]).await;
        let r = rig_on(Some(adb.adb()), Some(crate::dispatch::tests::device()), DeviceState::Ready).await;
        r.d.inner.lock().await.agent.missed_a_check();
        let said = text(r.call(Request::Doctor, CallCtx::default()).await);
        assert!(said.contains("⚠️ The agent isn't answering"), "{said}");
        assert!(!said.contains("✅ The agent is running and ready"), "{said}");
        adb.finish().await;
    }

    #[tokio::test]
    async fn a_command_that_fails_is_that_line_only() {
        // nothing scripted: every read fails, and the rest of the report stands
        let adb = FakeAdb::start(vec![emulator()]).await;
        let r = rig_on(Some(adb.adb()), Some(crate::dispatch::tests::device()), DeviceState::Ready).await;
        let said = text(r.call(Request::Doctor, CallCtx::default()).await);
        assert!(said.contains("⚠️ Couldn't read the Stay awake setting"), "{said}");
        assert!(said.contains("⚠️ Couldn't read the agent's version on the phone"), "{said}");
        assert!(said.contains("✅ The agent is running and ready"), "{said}");
        adb.finish().await;
    }

    #[tokio::test]
    async fn an_agent_still_starting_is_said_so() {
        let adb = FakeAdb::start(vec![emulator()]).await;
        let r = rig_on(Some(adb.adb()), None, DeviceState::WdaStarting { last_error: Some("no APK".into()) }).await;
        let said = text(r.call(Request::Doctor, CallCtx::default()).await);
        assert!(said.contains("❌ The agent didn't start: no APK"), "{said}");
        adb.finish().await;
    }

    #[tokio::test]
    async fn doctor_is_not_refused_on_android() {
        let r = rig_on(None, None, DeviceState::Ready).await;
        // adb is closed here: the answer says so, it is not a refusal
        let said = text(r.call(Request::Doctor, CallCtx::default()).await);
        assert!(!said.starts_with("Not available on Android"), "{said}");
    }

    #[tokio::test]
    async fn the_fake_adb_says_its_version() {
        let adb = FakeAdb::start(vec![]).await;
        assert_eq!(adb.adb().host("host:version").await.unwrap(), "0029");
        adb.finish().await;
    }

    #[test]
    fn plain_integer_keeps_a_number_and_refuses_anything_else() {
        use super::super::plain_integer;
        assert_eq!(plain_integer("3\n", "7"), Ok("3".into()));
        assert_eq!(plain_integer(" 0 ", "7"), Ok("0".into()));
        // never set: Android's default for that setting
        assert_eq!(plain_integer("null\n", "7"), Ok("7".into()));
        for bad in ["", "  ", "NULL", "Exception occurred while executing", "1 2"] {
            assert!(plain_integer(bad, "7").is_err(), "{bad:?}");
        }
    }
}
