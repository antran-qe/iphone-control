//! The Android phone's part of `iphone-control setup`: wait for a device adb lets us use, say what is left to do on
//! it, and check the agent's APK files are in place. The iOS counterpart is [`crate::setup::device_setup`].
//!
//! A missing file is named, with where to put it, where the official release is and the hash it must have; setup
//! also offers to download the files itself into the data directory, checking their hash before they are kept.

use std::future::Future;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use anyhow::bail;
use ictl_android::adb::EndpointState;
use ictl_android::agent::{AGENT_VERSION, SERVER_APK_SHA256, TEST_APK_SHA256, verify_apk};
use ictl_android_daemon::config::{ApkSource, data_agent_apks};
use ictl_android_daemon::devices::{Found, PropsCache, device_label, discover};
use ictl_daemon::protocol::env;
use ictl_update::envfile::{self, EnvFile};
use ictl_update::release_http;

use crate::Cli;

/// How long the phone step waits for a device to be allowed
const WAIT: Duration = Duration::from_secs(60);
const POLL_EVERY: Duration = Duration::from_secs(2);
/// The most one APK download may be (the agent's files are about 18 MB together)
const AGENT_DOWNLOAD_MAX: u64 = 64 << 20;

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
    pub sha256: &'a str,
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

/// What is wrong with the agent's files, as lines to print; empty when both are there with the right hash. `source`
/// is where the paths came from: setup offers to download only to paths that aren't the user's own
/// ([`should_offer_download`]), so only then does the report say it can
pub(crate) fn apk_report(files: &[AgentFile<'_>], source: &ApkSource) -> Vec<String> {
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
    lines.push(if *source == ApkSource::Env {
        let (server_var, test_var) = (env::U2_SERVER_APK, env::U2_TEST_APK);
        ictl_l10n::trf!(
            "  还缺 Android agent 的 APK 文件（路径由 {server_var} / {test_var} 指定，setup 不会往这些路径下载）。把它们放到这里：",
            "  The Android agent's APK files are missing (their paths come from {server_var} / {test_var}, which setup doesn't download to). Put them here:"
        )
    } else {
        ictl_l10n::tr!(
            "  还缺 Android agent 的 APK 文件（可以让 setup 下载，或手动放好）。把它们放到这里：",
            "  The Android agent's APK files are missing (setup can download them, or put them there yourself). Put them here:"
        )
        .to_owned()
    });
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

/// Whether to offer downloading the agent: not over paths the user set in the environment, and only when
/// something is wrong with the files (`report_empty` false)
pub(crate) fn should_offer_download(source: &ApkSource, report_empty: bool) -> bool {
    !report_empty && *source != ApkSource::Env
}

/// Fetches the files that are missing or wrong. Each is written to `<path>.part` and renamed into place only when
/// its SHA-256 is right, so a failed or wrong download never leaves a file where the daemon looks. `say` is given a
/// line to print before each download; `get` returns the bytes at a URL. A download that fails is said with the
/// file's name, once: the caller says that the download failed
pub(crate) async fn fetch_agent<F, Fut>(
    files: &[AgentFile<'_>],
    mut say: impl FnMut(String),
    get: F,
) -> anyhow::Result<()>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = anyhow::Result<Vec<u8>>>,
{
    for f in files {
        if let Some(dir) = f.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if verify_apk(f.path, f.sha256).is_ok() {
            continue;
        }
        say(ictl_l10n::trf!("  正在下载 {}…", "  Downloading {}…", f.name));
        let bytes = get(f.url.clone())
            .await
            .map_err(|e| anyhow::anyhow!("{}", ictl_l10n::trf!("{0}：{1}", "{0}: {1}", f.name, e)))?;
        let mut part = f.path.as_os_str().to_owned();
        part.push(".part");
        let part = std::path::PathBuf::from(part);
        let checked = std::fs::File::create(&part)
            .and_then(|mut file| file.write_all(&bytes).and_then(|()| file.sync_all()))
            .map_err(anyhow::Error::from)
            .and_then(|()| verify_apk(&part, f.sha256).map_err(|e| anyhow::anyhow!("{e}")))
            .and_then(|()| std::fs::rename(&part, f.path).map_err(Into::into));
        if let Err(e) = checked {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    }
    Ok(())
}

/// What is printed when the download failed: one "failed", whatever the error says after it
pub(crate) fn download_failed(e: &anyhow::Error) -> String {
    ictl_l10n::trf!("  下载失败：{e}", "  Download failed: {e}")
}

/// The proxy variables a download of this process goes through (reqwest reads them from the environment)
const PROXY_VARS: [&str; 6] = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"];

/// Whether the proxy saved in the settings file is not the one this process uses: set by this run's proxy step, it
/// reaches the daemon (restarted) but not this process, which read the file when it started. `process` reads this
/// process's environment
pub(crate) fn saved_proxy_not_in_use(saved: Option<&str>, process: impl Fn(&str) -> Option<String>) -> bool {
    let Some(saved) = saved.map(str::trim).filter(|p| !p.is_empty()) else { return false };
    !PROXY_VARS.iter().any(|k| process(k).is_some_and(|v| v.trim() == saved))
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
    let mut report = apk_report(&agent_files(server, test), &cfg.agent_source);
    if should_offer_download(&cfg.agent_source, report.is_empty())
        && crate::guide::ask_yes(
            ictl_l10n::tr!(
                "下载 Android agent（约 18 MB，来自 GitHub appium/appium-uiautomator2-server）？",
                "Download the Android agent (about 18 MB, from GitHub appium/appium-uiautomator2-server)?"
            ),
            true,
        )?
    {
        let (server, test) = data_agent_apks(&cfg.root);
        let files = agent_files(&server, &test);
        let fetched = async {
            let client = release_http::client()?;
            let client = &client;
            fetch_agent(
                &files,
                |line| println!("{line}"),
                |url| async move {
                    let mut bytes = Vec::new();
                    release_http::download(client, &url, AGENT_DOWNLOAD_MAX, &mut bytes).await?;
                    Ok(bytes)
                },
            )
            .await
        }
        .await;
        match fetched {
            Ok(()) => report = apk_report(&files, &ApkSource::DataDir),
            Err(e) => {
                println!("{}", download_failed(&e));
                let saved = EnvFile::open(&envfile::path())
                    .ok()
                    .and_then(|f| f.get("HTTPS_PROXY").or_else(|| f.get("HTTP_PROXY")));
                if saved_proxy_not_in_use(saved.as_deref(), |k| std::env::var(k).ok()) {
                    println!(
                        "{}",
                        ictl_l10n::tr!(
                            "  设置里的代理这次运行还没用上（它在本次 setup 启动之后才保存）：再运行一次 iphone-control setup，下载就会走这个代理",
                            "  The proxy in your settings isn't used by this run yet (it was saved after this setup started): run iphone-control setup again and the download goes through it"
                        )
                    );
                }
            }
        }
    }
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
            let text = with_lang(lang, || apk_report(&files, &ApkSource::Missing)).join("\n");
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
        let en = with_lang(Lang::En, || apk_report(&files, &ApkSource::Missing)).join("\n");
        assert!(!en.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c) || ('\u{3000}'..='\u{303f}').contains(&c)));
    }

    /// Only what is missing or wrong is named; with both right there is nothing to say
    #[test]
    fn present_agent_apks_say_nothing_and_a_wrong_one_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let (server, test) = (dir.path().join("server.apk"), dir.path().join("test.apk"));
        std::fs::write(&server, b"not the agent").unwrap();
        let files = agent_files(&server, &test);
        let text = with_lang(Lang::En, || apk_report(&files, &ApkSource::Missing)).join("\n");
        assert!(text.contains("SHA-256 of") && text.contains(&format!("expected {SERVER_APK_SHA256}")), "{text}");
        assert!(text.contains(&format!("    {}", server.display())), "the wrong file is listed too: {text}");
        assert!(text.contains(&format!("    {}", test.display())), "{text}");
        let missing_only =
            with_lang(Lang::En, || apk_report(&agent_files(&server, &test)[1..], &ApkSource::Missing)).join("\n");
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

    /// sha256 of "hello" and of "abc"
    const HELLO: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn fake_files<'a>(server: &'a Path, test: &'a Path) -> [AgentFile<'a>; 2] {
        let file = |path, name: &str, sha256| AgentFile {
            path,
            name: name.to_owned(),
            url: format!("https://example.invalid/{name}"),
            sha256,
        };
        [file(server, "server.apk", HELLO), file(test, "test.apk", ABC)]
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    fn fake_get(url: String) -> std::future::Ready<anyhow::Result<Vec<u8>>> {
        std::future::ready(Ok(if url.ends_with("server.apk") { b"hello".to_vec() } else { b"abc".to_vec() }))
    }

    #[tokio::test]
    async fn fetch_writes_both_files_after_checking_their_hash() {
        let dir = tempfile::tempdir().unwrap();
        let (server, test) = (dir.path().join("a/b/server.apk"), dir.path().join("a/b/test.apk"));
        fetch_agent(&fake_files(&server, &test), |_| {}, fake_get).await.unwrap();
        assert_eq!(std::fs::read(&server).unwrap(), b"hello");
        assert_eq!(std::fs::read(&test).unwrap(), b"abc");
        assert_eq!(names(&dir.path().join("a/b")), ["server.apk", "test.apk"]);
    }

    #[tokio::test]
    async fn a_wrong_hash_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let (server, test) = (dir.path().join("server.apk"), dir.path().join("test.apk"));
        let err = fetch_agent(&fake_files(&server, &test), |_| {}, |_| std::future::ready(Ok(b"tampered".to_vec())))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("d121be3103007b41edf96f8262925f8c7d61894afe9a041843b631f69445bc57"), "{err}");
        assert!(err.contains(HELLO), "the expected hash is named too: {err}");
        assert!(!server.exists() && !test.exists());
        assert_eq!(names(dir.path()), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_failed_download_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let (server, test) = (dir.path().join("server.apk"), dir.path().join("test.apk"));
        let err =
            fetch_agent(&fake_files(&server, &test), |_| {}, |_| std::future::ready(Err(anyhow::anyhow!("offline"))))
                .await
                .unwrap_err()
                .to_string();
        assert!(err.contains("offline"), "{err}");
        assert_eq!(names(dir.path()), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_file_that_already_matches_is_not_fetched() {
        let dir = tempfile::tempdir().unwrap();
        let (server, test) = (dir.path().join("server.apk"), dir.path().join("test.apk"));
        std::fs::write(&server, b"hello").unwrap();
        let calls = std::cell::RefCell::new(Vec::new());
        fetch_agent(
            &fake_files(&server, &test),
            |_| {},
            |url| {
                calls.borrow_mut().push(url.clone());
                fake_get(url)
            },
        )
        .await
        .unwrap();
        assert_eq!(*calls.borrow(), ["https://example.invalid/test.apk"]);
        assert_eq!(std::fs::read(&test).unwrap(), b"abc");
    }

    /// Each file is said before it is downloaded, in both languages; one already in place is not
    #[tokio::test]
    async fn each_download_is_said_before_it_starts() {
        for (lang, said) in [(Lang::En, "  Downloading test.apk…"), (Lang::Zh, "  正在下载 test.apk…")] {
            let dir = tempfile::tempdir().unwrap();
            let (server, test) = (dir.path().join("server.apk"), dir.path().join("test.apk"));
            std::fs::write(&server, b"hello").unwrap();
            let lines = std::cell::RefCell::new(Vec::new());
            ictl_l10n::scope(lang, fetch_agent(&fake_files(&server, &test), |l| lines.borrow_mut().push(l), fake_get))
                .await
                .unwrap();
            assert_eq!(*lines.borrow(), [said], "{lang:?}");
        }
    }

    /// A download that fails is said as failed once, with the file's name
    #[tokio::test]
    async fn a_failed_download_says_failed_once() {
        for (lang, failed) in [(Lang::En, "failed"), (Lang::Zh, "失败")] {
            let dir = tempfile::tempdir().unwrap();
            let (server, test) = (dir.path().join("server.apk"), dir.path().join("test.apk"));
            let files = fake_files(&server, &test);
            let fetched = fetch_agent(&files, |_| {}, |_| std::future::ready(Err(anyhow::anyhow!("offline"))));
            let err = ictl_l10n::scope(lang, fetched).await.unwrap_err();
            let text = with_lang(lang, || download_failed(&err));
            assert_eq!(text.matches(failed).count(), 1, "{lang:?}: {text}");
            assert!(text.contains("server.apk") && text.contains("offline"), "{lang:?}: {text}");
            assert!(!text.contains("Downloading") && !text.contains("正在下载"), "{lang:?}: {text}");
        }
    }

    /// Paths from the environment are the user's: the report doesn't offer a download it won't make
    #[test]
    fn the_report_offers_a_download_only_where_setup_makes_one() {
        let dir = tempfile::tempdir().unwrap();
        let (server, test) = (dir.path().join("server.apk"), dir.path().join("test.apk"));
        let files = agent_files(&server, &test);
        for lang in [Lang::En, Lang::Zh] {
            let env_text = with_lang(lang, || apk_report(&files, &ApkSource::Env)).join("\n");
            assert!(!env_text.contains("setup can download") && !env_text.contains("可以让 setup 下载"), "{env_text}");
            assert!(env_text.contains("ICTL_U2_SERVER_APK") && env_text.contains("ICTL_U2_TEST_APK"), "{env_text}");
            assert!(env_text.contains(server.to_str().unwrap()), "{env_text}");
            for source in [ApkSource::Missing, ApkSource::DataDir, ApkSource::Bundled("/x".into())] {
                let text = with_lang(lang, || apk_report(&files, &source)).join("\n");
                assert!(
                    text.contains("setup can download") || text.contains("可以让 setup 下载"),
                    "{source:?}: {text}"
                );
            }
        }
    }

    /// A proxy saved in the settings by this run's proxy step is not in this process's environment: the download
    /// went without it, and running setup again uses it
    #[test]
    fn a_saved_proxy_this_process_does_not_use_is_told() {
        let none = |_: &str| None;
        let with = |name: &'static str, url: &'static str| move |k: &str| (k == name).then(|| url.to_owned());
        assert!(saved_proxy_not_in_use(Some("http://192.0.2.10:7890"), none));
        assert!(!saved_proxy_not_in_use(None, none));
        assert!(!saved_proxy_not_in_use(Some(" "), none));
        assert!(!saved_proxy_not_in_use(Some("http://192.0.2.10:7890"), with("HTTPS_PROXY", "http://192.0.2.10:7890")));
        assert!(!saved_proxy_not_in_use(Some("http://192.0.2.10:7890"), with("http_proxy", "http://192.0.2.10:7890")));
        // another proxy than the one saved: the saved one isn't used yet
        assert!(saved_proxy_not_in_use(Some("http://192.0.2.10:7890"), with("HTTPS_PROXY", "http://192.0.2.10:1080")));
    }

    #[test]
    fn env_paths_are_never_downloaded_over() {
        use ictl_android_daemon::config::ApkSource;
        assert!(!should_offer_download(&ApkSource::Env, false));
        assert!(!should_offer_download(&ApkSource::Env, true));
        for source in [ApkSource::DataDir, ApkSource::Bundled("/x".into()), ApkSource::Missing] {
            assert!(should_offer_download(&source, false), "{source:?}");
            assert!(!should_offer_download(&source, true), "{source:?}");
        }
    }
}
