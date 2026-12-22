//! The apps (listing, launching, stopping, opening links, installing, uninstalling) through the request pipeline
//! against a scripted device ([`ictl_android::fake::FakeDevice`]); install and uninstall run apart from the device
//! lock, on the daemon's [`FakeRemote`](crate::tools::apps::FakeRemote)

use std::time::{Duration, Instant};

use ictl_android::fake::{FakeDevice, stdout};
use ictl_android::ops::ShellOutput;
use ictl_behavior::fake::{Method, tree_of};
use ictl_protocol::{ActionFailure, AppData, Data, Delivery, DeviceState, FailureStage, Request, Response};
use ictl_ui::Tree;

use crate::core::CallCtx;
use crate::dispatch::tests::{PREFLIGHT, Rig, SCREEN, device, error, rig, rig_with, text};

const LAUNCHER: &str = "com.google.android.apps.nexuslauncher";
const APP: &str = "com.example.app";
const CHROME: &str = "com.android.chrome";
const PERMISSIONS: &str = "com.google.android.permissioncontroller";
const INSTALLER: &str = "com.google.android.packageinstaller";
const RESOLVE: &str = "cmd package resolve-activity --brief -c android.intent.category.LAUNCHER com.example.app";
const AM_START: &str = "am start -n 'com.example.app/.MainActivity'";

/// `resolve-activity` finds the app's launcher activity
fn launchable(d: FakeDevice) -> FakeDevice {
    d.with_shell(
        "cmd package resolve-activity",
        stdout(
            "priority=0 preferredOrder=0 match=0x108000 specificIndex=-1 isDefault=false\n\
             com.example.app/.MainActivity\n",
        ),
    )
    .with_shell("am start", stdout("Starting: Intent { cmp=com.example.app/.MainActivity }\n"))
}

/// The text and whether it reports a system alert
fn reported(r: Response) -> (String, bool) {
    match r {
        Response::Text { text, outcome, .. } => (text, outcome.is_some_and(|o| o.alert_reported)),
        other => panic!("not a text: {other:?}"),
    }
}

/// The request answered, without the rig's time limit (a launch may wait 8 s on the paused clock)
async fn handle(r: &Rig, req: Request) -> Response {
    ictl_l10n::scope(ictl_l10n::Lang::En, r.d.handle(req, Instant::now(), CallCtx::default())).await
}

/// What the daemon ran apart from the device lock (install, uninstall)
fn remote_ops(r: &Rig) -> Vec<String> {
    r.d.fake_remote.ops.lock().unwrap().clone()
}

#[tokio::test]
async fn list_apps_lists_package_ids_and_keeps_them() {
    let r = rig(device().with_shell("pm list packages -3", stdout("package:org.b\npackage:com.a\n"))).await;
    let want = (
        "com.a\tcom.a\norg.b\torg.b".to_owned(),
        Some(Data::Apps {
            apps: vec![
                AppData { name: "com.a".into(), bundle_id: "com.a".into() },
                AppData { name: "org.b".into(), bundle_id: "org.b".into() },
            ],
        }),
    );
    for _ in 0..2 {
        match r.call(Request::ListApps { include_system: false }, CallCtx::default()).await {
            Response::Text { text, data, .. } => assert_eq!((text, data), want),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(r.ops().await, ["shell(pm list packages -3)"], "read once, then kept");
    // with the system's apps: the other list
    r.call(Request::ListApps { include_system: true }, CallCtx::default()).await;
    assert_eq!(r.ops().await, ["shell(pm list packages -3)", "shell(pm list packages)"]);
}

/// Launched, in front, and the screen let settle at least 800 ms from the launch (regression case #13)
#[tokio::test(start_paused = true)]
async fn launch_waits_for_the_app_in_front() {
    let fronts = [Some(LAUNCHER), Some(APP)];
    let r = rig(launchable(device()).with_surface(|s| s.with_foregrounds(fronts))).await;
    let t0 = tokio::time::Instant::now();
    assert_eq!(
        reported(handle(&r, Request::LaunchApp { app: APP.into() }).await),
        ("Launched com.example.app".into(), false)
    );
    assert!(t0.elapsed() >= Duration::from_millis(800), "{:?}", t0.elapsed());
    assert_eq!(r.ops().await, [format!("shell({RESOLVE})"), format!("shell({AM_START})")]);
}

/// How many times the scripted device was asked for `method`
async fn calls(r: &Rig, method: Method) -> usize {
    r.d.inner.lock().await.surface().expect("a device").fake().surface().calls(method)
}

/// A cold start shows an empty window first: two empty reads agree, yet nothing is drawn. The launch waits for the
/// app's screen (on the emulator Settings showed nothing for seconds after "Launched")
#[tokio::test(start_paused = true)]
async fn launch_waits_for_the_app_to_draw_something() {
    let drawn = tree_of(SCREEN, &[("StaticText", "Network & internet", (20.0, 200.0, 200.0, 30.0))]);
    let trees = [Tree::default(), Tree::default(), Tree::default(), Tree::default(), drawn];
    let r = rig(launchable(device()).with_surface(|s| s.with_foregrounds([Some(APP)]).with_trees(trees))).await;
    assert_eq!(text(handle(&r, Request::LaunchApp { app: APP.into() }).await), "Launched com.example.app");
    assert_eq!(calls(&r, Method::Tree).await, 6, "read until drawn, then until two drawn reads agree");
    assert_eq!(r.ops().await, [format!("shell({RESOLVE})"), format!("shell({AM_START})")], "am start sent once");
}

/// An app that never shows an element (a game drawn on a canvas) is waited for no longer than a launch may take
#[tokio::test(start_paused = true)]
async fn launch_of_an_app_that_draws_nothing_ends_within_8s() {
    let r = rig(launchable(device()).with_surface(|s| s.with_foregrounds([Some(APP)]))).await;
    let t0 = tokio::time::Instant::now();
    assert_eq!(text(handle(&r, Request::LaunchApp { app: APP.into() }).await), "Launched com.example.app");
    let took = t0.elapsed();
    assert!(took >= Duration::from_secs(7) && took <= Duration::from_millis(8200), "{took:?}");
    assert_eq!(r.ops().await, [format!("shell({RESOLVE})"), format!("shell({AM_START})")], "am start sent once");
}

/// A name is a part of exactly one installed package id
#[tokio::test(start_paused = true)]
async fn launch_resolves_a_name() {
    let installed = stdout("package:com.android.chrome\npackage:com.example.app\n");
    let fake = launchable(device().with_shell("pm list packages", installed));
    let r = rig(fake.with_surface(|s| s.with_foregrounds([Some(APP)]))).await;
    assert_eq!(text(handle(&r, Request::LaunchApp { app: "Example".into() }).await), "Launched com.example.app");
    let (message, failure) = error(handle(&r, Request::LaunchApp { app: "telegram".into() }).await);
    assert_eq!((message.as_str(), failure), ("No app named \"telegram\"; see iphone_list_apps", PREFLIGHT));
}

#[tokio::test(start_paused = true)]
async fn launch_blocked_by_permission_dialog() {
    let dialog = tree_of(SCREEN, &[("Alert", "Allow Example to send notifications?", (20.0, 300.0, 360.0, 200.0))]);
    let fronts = [Some(LAUNCHER), Some(PERMISSIONS)];
    let r = rig(launchable(device()).with_surface(|s| s.with_foregrounds(fronts).with_trees([dialog]))).await;
    assert_eq!(
        reported(handle(&r, Request::LaunchApp { app: APP.into() }).await),
        (
            "Launched com.example.app, but a system alert is on screen: “Allow Example to send notifications?”; first \
             tap a button on the alert with iphone_tap_element"
                .into(),
            true
        )
    );
}

#[tokio::test(start_paused = true)]
async fn launch_slow_after_8s() {
    let r = rig(launchable(device()).with_surface(|s| s.with_foregrounds([Some(LAUNCHER)]))).await;
    let t0 = tokio::time::Instant::now();
    assert_eq!(
        reported(handle(&r, Request::LaunchApp { app: APP.into() }).await),
        (
            "Launched com.example.app, but it didn't come to the foreground within 8 s (maybe slow to start); check \
             with a screenshot"
                .into(),
            false
        )
    );
    assert!(t0.elapsed() >= Duration::from_secs(8), "{:?}", t0.elapsed());
    assert_eq!(r.ops().await.len(), 2, "launched once");
}

/// Nothing to launch: refused before anything is started
#[tokio::test]
async fn launch_without_a_launcher_activity_starts_nothing() {
    let r = rig(device().with_shell("cmd package resolve-activity", stdout("No activity found\n"))).await;
    let (message, failure) = error(handle(&r, Request::LaunchApp { app: APP.into() }).await);
    assert_eq!(
        message,
        "com.example.app has nothing to launch (it isn't installed, or has no activity for the home screen)"
    );
    assert_eq!(failure, PREFLIGHT);
    assert_eq!(r.ops().await, [format!("shell({RESOLVE})")]);
}

/// A package id goes into the shell's line as it is: anything but letters, digits, dots and underscores is refused
#[tokio::test]
async fn a_package_id_that_isnt_one_reaches_no_shell() {
    let r = rig(device()).await;
    for req in
        [Request::LaunchApp { app: "com.x;reboot".into() }, Request::TerminateApp { app: "com.x$(reboot)".into() }]
    {
        let (message, failure) = error(handle(&r, req).await);
        assert!(message.ends_with("isn't a package id (letters, digits, dots and underscores only); nothing was done"));
        assert_eq!(failure, PREFLIGHT);
    }
    assert!(r.ops().await.is_empty());
}

#[tokio::test]
async fn terminate_force_stops() {
    let r = rig(device().with_surface(|s| s.with_foregrounds([Some(LAUNCHER)]))).await;
    assert_eq!(text(handle(&r, Request::TerminateApp { app: APP.into() }).await), "Terminated com.example.app");
    assert_eq!(r.ops().await, ["shell(am force-stop com.example.app)"]);
}

/// Right after `am force-stop` no window may have the focus yet (the home screen takes it a moment later: an API 34
/// emulator in CI): the answer waits for another window in front, as the iOS daemon's answers once the app is gone
#[tokio::test(start_paused = true)]
async fn terminate_waits_until_another_window_has_the_focus() {
    let fronts = [Some(APP), None, None, Some(LAUNCHER)];
    let r = rig(device().with_surface(|s| s.with_foregrounds(fronts))).await;
    assert_eq!(text(handle(&r, Request::TerminateApp { app: APP.into() }).await), "Terminated com.example.app");
    assert_eq!(calls(&r, Method::Foreground).await, 4, "looked until the launcher had the focus");
    assert_eq!(r.ops().await, ["shell(am force-stop com.example.app)"], "force-stop sent once");
}

/// Nothing ever takes the focus: the app was stopped all the same, and the answer comes within 2 s
#[tokio::test(start_paused = true)]
async fn terminate_with_nothing_in_front_answers_within_2s() {
    let r = rig(device()).await;
    let t0 = tokio::time::Instant::now();
    assert_eq!(text(handle(&r, Request::TerminateApp { app: APP.into() }).await), "Terminated com.example.app");
    let took = t0.elapsed();
    assert!(took >= Duration::from_secs(2) && took <= Duration::from_millis(2200), "{took:?}");
    assert_eq!(r.ops().await, ["shell(am force-stop com.example.app)"], "force-stop sent once");
}

#[tokio::test(start_paused = true)]
async fn open_url_is_shell_quoted() {
    let url = "https://x.test/?a=1&b='2'";
    let fronts = [Some(LAUNCHER), Some(CHROME), Some(CHROME)];
    let r = rig(device().with_surface(|s| s.with_foregrounds(fronts))).await;
    assert_eq!(
        reported(handle(&r, Request::OpenUrl { url: url.into() }).await),
        (format!("Opened {url} (foreground com.android.chrome)"), false)
    );
    let quoted = r"'https://x.test/?a=1&b='\''2'\'''";
    assert_eq!(r.ops().await, [format!("shell(am start -a android.intent.action.VIEW -d {quoted})")]);
    #[cfg(unix)]
    {
        // the shell reads it back as one argument, the url itself
        let script = format!("set -- {quoted}; printf '%s|%s' \"$#\" \"$1\"");
        let out = std::process::Command::new("sh").args(["-c", &script]).output().unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), format!("1|{url}"));
    }
}

/// A link opened in the app in front: counted as opened once a second passed without another app
#[tokio::test(start_paused = true)]
async fn open_url_in_the_app_in_front() {
    let r = rig(device().with_surface(|s| s.with_foregrounds([Some(CHROME)]))).await;
    assert_eq!(
        text(handle(&r, Request::OpenUrl { url: "https://x.test/".into() }).await),
        "Opened https://x.test/ (foreground com.android.chrome)"
    );
}

#[tokio::test(start_paused = true)]
async fn open_url_slow_says_what_is_in_front() {
    // the home screen staying in front isn't the link opened there
    let r = rig(device().with_surface(|s| s.with_foregrounds([Some(LAUNCHER)]))).await;
    let t0 = tokio::time::Instant::now();
    assert_eq!(
        text(handle(&r, Request::OpenUrl { url: "myapp://x".into() }).await),
        "Opened myapp://x, but no app came to the foreground within 8 s (still \
         com.google.android.apps.nexuslauncher); check with a screenshot"
    );
    assert!(t0.elapsed() >= Duration::from_secs(8));
}

#[tokio::test]
async fn open_url_refused_by_am_says_why() {
    let refused = stdout(
        "Starting: Intent { act=android.intent.action.VIEW dat=myapp://x }\nError: Activity not started, unable to resolve Intent\n",
    );
    let r = rig(device().with_shell("am start", refused)).await;
    let (message, failure) = error(handle(&r, Request::OpenUrl { url: "myapp://x".into() }).await);
    assert_eq!(
        message,
        "Couldn't open myapp://x: Starting: Intent { act=android.intent.action.VIEW dat=myapp://x }\nError: Activity \
         not started, unable to resolve Intent"
    );
    // am's own refusal: nothing was opened
    assert_eq!(failure, Some(ActionFailure { delivery: Delivery::NotSent, stage: FailureStage::Reply }));
}

/// A launch whose `am start` exits non-zero without saying why: what it did is unknown
#[tokio::test]
async fn launch_failing_without_a_word_is_unknown() {
    let failed = ShellOutput { stdout: Vec::new(), stderr: b"Killed".to_vec(), code: 137 };
    let r = rig(device()
        .with_shell("cmd package resolve-activity", stdout("com.example.app/.MainActivity\n"))
        .with_shell("am start", failed))
    .await;
    let (message, failure) = error(handle(&r, Request::LaunchApp { app: APP.into() }).await);
    assert_eq!(message, "Couldn't launch com.example.app: Killed");
    assert_eq!(failure, Some(ActionFailure { delivery: Delivery::Unknown, stage: FailureStage::Reply }));
}

#[tokio::test]
async fn install_missing_file_message() {
    let r = rig(device()).await;
    let (message, failure) = error(handle(&r, Request::InstallApp { path: "/nonexistent/x.apk".into() }).await);
    assert_eq!(message, "/nonexistent/x.apk not found (the path is on the machine that runs the daemon)");
    assert_eq!(failure, PREFLIGHT);
    assert!(remote_ops(&r).is_empty() && r.ops().await.is_empty());
}

/// An install doesn't hold the device lock: a look gets through meanwhile. Once it ends the packages are read again
#[tokio::test]
async fn install_runs_apart_from_the_device_lock() {
    let apk = tempfile::NamedTempFile::new().unwrap();
    let path = apk.path().display().to_string();
    let r = rig(device()).await;
    r.d.inner.lock().await.apps.all = Some(Vec::new());
    let held = r.d.fake_remote.gate.clone().lock_owned().await;
    let d = r.d.clone();
    let req = Request::InstallApp { path: path.clone() };
    let installing = tokio::spawn(async move {
        ictl_l10n::scope(ictl_l10n::Lang::En, d.handle(req, Instant::now(), CallCtx::default())).await
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while remote_ops(&r).is_empty() {
        assert!(Instant::now() < deadline && !installing.is_finished(), "the install didn't start");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(matches!(r.call(Request::Status, CallCtx::default()).await, Response::Text { .. }));
    assert!(!installing.is_finished());
    drop(held);
    let done = tokio::time::timeout(Duration::from_secs(5), installing).await.unwrap().unwrap();
    assert_eq!(text(done), format!("Installed {path}"));
    assert_eq!(remote_ops(&r), [format!("install({path})")]);
    assert!(r.d.inner.lock().await.apps.all.is_none(), "read again after the install");
}

/// The maker's installer asking to confirm is reported as a system alert in the way; the install goes on behind it
#[tokio::test(start_paused = true)]
async fn install_waiting_for_a_confirmation_says_so() {
    let apk = tempfile::NamedTempFile::new().unwrap();
    let path = apk.path().display().to_string();
    let dialog = tree_of(SCREEN, &[("Alert", "Install this app via USB?", (20.0, 300.0, 360.0, 200.0))]);
    let r = rig(device().with_surface(|s| s.with_foregrounds([Some(INSTALLER)]).with_trees([dialog]))).await;
    r.d.inner.lock().await.apps.all = Some(Vec::new());
    let held = r.d.fake_remote.gate.clone().lock_owned().await;
    assert_eq!(
        reported(handle(&r, Request::InstallApp { path: path.clone() }).await),
        (
            format!(
                "Installing {path}, but a system alert is on screen: “Install this app via USB?”; first tap a button \
                 on the alert with iphone_tap_element (the install goes on once it is answered; check with \
                 iphone_list_apps)"
            ),
            true
        )
    );
    assert!(r.d.inner.lock().await.apps.all.is_some());
    drop(held);
    for _ in 0..100 {
        if r.d.inner.lock().await.apps.all.is_none() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the packages weren't read again once the install ended");
}

/// What the daemon's remote prints for commands starting with `prefix`
fn remote_prints(r: &Rig, prefix: &str, out: &str) {
    r.d.fake_remote.outputs.lock().unwrap().push((prefix.into(), stdout(out)));
}

#[tokio::test]
async fn uninstall_requires_exact_package() {
    let r = rig(device()).await;
    remote_prints(
        &r,
        "pm list packages",
        "package:com.example.notes\npackage:com.example.notes.pro\npackage:com.android.chrome\n",
    );
    let (message, failure) = error(handle(&r, Request::UninstallApp { app: "notes".into() }).await);
    assert_eq!(
        message,
        "No app is named exactly \"notes\", nothing uninstalled; uninstalling needs the full package id. \
         Similar:\ncom.example.notes\ncom.example.notes.pro"
    );
    assert_eq!(failure, PREFLIGHT);
    let (message, _) = error(handle(&r, Request::UninstallApp { app: "telegram".into() }).await);
    assert_eq!(message, "\"telegram\" is not installed (uninstalling needs the full package id); see iphone_list_apps");
    // the package id, in any case
    let done = handle(&r, Request::UninstallApp { app: "COM.example.notes".into() }).await;
    assert_eq!(text(done), "Uninstalled com.example.notes");
    // the packages read again before each look-up; uninstalled once, the right one
    let list = "shell(pm list packages)";
    assert_eq!(remote_ops(&r), [list, list, list, "shell(pm uninstall com.example.notes)"]);
    assert!(r.ops().await.is_empty(), "nothing through the agent");
    assert!(r.d.inner.lock().await.apps.all.is_none(), "read again after the uninstall");
}

/// `pm`'s own words when it refuses
#[tokio::test]
async fn uninstall_refused_by_pm_says_why() {
    let r = rig(device()).await;
    remote_prints(&r, "pm list packages", "package:com.example.notes\n");
    remote_prints(&r, "pm uninstall", "Failure [DELETE_FAILED_INTERNAL_ERROR]\n");
    let (message, _) = error(handle(&r, Request::UninstallApp { app: "com.example.notes".into() }).await);
    assert_eq!(message, "Failure [DELETE_FAILED_INTERNAL_ERROR]");
}

/// adb alone installs and uninstalls, as iOS installs without WDA: the agent down (starting, or gone) refuses neither
#[tokio::test]
async fn install_works_while_the_agent_is_down() {
    let apk = tempfile::NamedTempFile::new().unwrap();
    let path = apk.path().display().to_string();
    let r = rig_with(None, DeviceState::WdaStarting { last_error: None }).await;
    assert_eq!(text(handle(&r, Request::InstallApp { path: path.clone() }).await), format!("Installed {path}"));
    remote_prints(&r, "pm list packages", "package:com.example.notes\n");
    let done = handle(&r, Request::UninstallApp { app: "com.example.notes".into() }).await;
    assert_eq!(text(done), "Uninstalled com.example.notes");
    assert_eq!(
        remote_ops(&r),
        [format!("install({path})"), "shell(pm list packages)".into(), "shell(pm uninstall com.example.notes)".into()]
    );
}

/// Without a device controlled there is nothing to install on
#[tokio::test]
async fn install_without_a_device_is_refused() {
    let apk = tempfile::NamedTempFile::new().unwrap();
    let r = rig_with(None, DeviceState::Absent).await;
    r.d.inner.lock().await.current = None;
    let (message, failure) = error(handle(&r, Request::InstallApp { path: apk.path().display().to_string() }).await);
    assert!(message.starts_with("No device is controlled ("), "{message}");
    assert!(message.ends_with("); nothing was done"), "{message}");
    assert_eq!(failure, PREFLIGHT);
    assert!(remote_ops(&r).is_empty());
}
