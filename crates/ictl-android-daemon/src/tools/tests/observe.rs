//! The status, the screenshot, the element tree's tools, the system alert and the lock screen before them, through
//! the request pipeline against a scripted device ([`FakeDevice`])

use std::collections::BTreeMap;
use std::path::Path;

use ictl_android::display::Display;
use ictl_android::fake::stdout;
use ictl_android::{oem, tree};
use ictl_behavior::LockCheck;
use ictl_behavior::fake::Method;
use ictl_protocol::{Data, DeviceState, Request, Response, ScrollCollect, StatusData};
use ictl_ui::Tree;

use crate::core::CallCtx;
use crate::dispatch::tests::{PREFLIGHT, Rig, device, error, rig, rig_with, text};

const SETTINGS: &str = "com.android.settings";
const PERMISSIONS: &str = "com.google.android.permissioncontroller";
const LOCKED: LockCheck = LockCheck { locked: true, uncertain: false };
const UNLOCKED: LockCheck = LockCheck { locked: false, uncertain: false };
const UNCERTAIN: LockCheck = LockCheck { locked: false, uncertain: true };
/// A passcode and no PIN saved for the phone ([`crate::unlock`])
const PASSCODE: &str = "The phone is locked with a passcode and no PIN is saved for it; unlock it by hand, or, if it is \
                        a PIN, save it with iphone-control passcode set to unlock automatically";
const UNLOCK_NOTE: &str = " (the phone was locked and was unlocked first, which took ";

/// The tree of the fixture `name` (`ictl-android/tests/fixtures/tree`), read as the Google profile reads it
fn fixture_tree(name: &str) -> Tree {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ictl-android/tests/fixtures/tree");
    let read = |ext: &str| std::fs::read_to_string(dir.join(format!("{name}.{ext}"))).unwrap();
    let meta: serde_json::Value = serde_json::from_str(&read("json")).unwrap();
    let d = &meta["display"];
    let display = Display::parse(
        d["wm_size"].as_str().unwrap(),
        d["wm_density"].as_str().unwrap(),
        u16::try_from(d["rotation"].as_u64().unwrap()).unwrap(),
    )
    .unwrap();
    let google = oem::detect(&props(&[("ro.product.manufacturer", "Google")]));
    let ctx = tree::MapCtx {
        display: &display,
        ime_package: meta["ime_package"].as_str(),
        dialog_packages: &google.dialog_packages,
    };
    tree::to_tree(&read("xml"), &ctx).unwrap()
}

fn props(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// How many times the device was asked `method`
async fn calls(r: &Rig, method: Method) -> usize {
    r.d.inner.lock().await.surface().expect("a device").fake().surface().calls(method)
}

async fn call(r: &Rig, req: Request) -> Response {
    r.call(req, CallCtx::default()).await
}

fn list(keep_locked: bool) -> Request {
    Request::ListElements { filter: String::new(), limit: 100, max_age_ms: 0, keep_locked }
}

fn shot(max_age_ms: u64) -> Request {
    Request::Screenshot { region: None, max_age_ms }
}

/// The caption of a picture
fn caption(r: Response) -> String {
    match r {
        Response::Image { caption, .. } => caption,
        other => panic!("not a picture: {other:?}"),
    }
}

fn blue() -> Vec<u8> {
    ictl_imaging::solid_png_for_test(400, 800, [30, 120, 210, 255])
}

#[tokio::test]
async fn status_ready_lines() {
    let r = rig(device().with_surface(|s| s.with_foregrounds([Some(SETTINGS)]))).await;
    match call(&r, Request::Status).await {
        Response::Text { text, data: Some(Data::Status(s)), .. } => {
            assert_eq!(
                text,
                "Daemon: Ready\nAgent ready: True\nLocked: unlocked\nForeground app: com.android.settings\n\
                 Screen: 400x800 points\nPlatform: Android 16 · Google"
            );
            let want = StatusData {
                wda_ready: true,
                locked: Some(false),
                possibly_locked: false,
                foreground: Some(SETTINGS.into()),
                width: Some(400.0),
                height: Some(800.0),
                native: false,
            };
            assert_eq!(s, want);
        }
        other => panic!("{other:?}"),
    }
    assert!(r.ops().await.is_empty(), "a status sends nothing");
}

#[tokio::test]
async fn a_starting_agent_is_said_so_in_androids_words() {
    let r = rig_with(None, DeviceState::WdaStarting { last_error: None }).await;
    assert_eq!(text(call(&r, Request::Status).await), "Daemon: Starting the UiAutomator2 agent");
    let failed = rig_with(None, DeviceState::WdaStarting { last_error: Some("no agent".into()) }).await;
    assert_eq!(
        text(call(&failed, Request::Status).await),
        "Daemon: The UiAutomator2 agent failed to start, retrying later: no agent"
    );
}

#[test]
fn a_maker_without_a_verified_profile_is_said_so() {
    let en = |pairs: &[(&str, &str)]| {
        ictl_l10n::with_lang(ictl_l10n::Lang::En, || super::super::platform_line(&props(pairs)))
    };
    assert_eq!(
        en(&[
            ("ro.product.manufacturer", "samsung"),
            ("ro.build.version.oneui", "70000"),
            ("ro.build.version.release", "15")
        ]),
        "Platform: Android 15 · samsung (not verified on this maker)"
    );
    // no profile of its own: the generic one, not verified on it
    assert_eq!(
        en(&[("ro.product.manufacturer", "motorola"), ("ro.build.version.release", "14")]),
        "Platform: Android 14 · motorola (not verified on this maker)"
    );
    assert_eq!(
        en(&[("ro.product.manufacturer", "Google"), ("ro.build.version.release", "16")]),
        "Platform: Android 16 · Google"
    );
}

#[tokio::test]
async fn screenshot_reuses_cache_within_max_age() {
    let r = rig(device().with_surface(|s| s.with_pngs([blue()]))).await;
    let first = caption(call(&r, shot(1000)).await);
    assert_eq!(first, "400x800 points, image pixels are point coordinates (via UiAutomator2)");
    assert_eq!(caption(call(&r, shot(1000)).await), first);
    assert_eq!(calls(&r, Method::Screenshot).await, 1, "the second within max_age_ms took no picture");
    // 0: always a new one
    call(&r, shot(0)).await;
    assert_eq!(calls(&r, Method::Screenshot).await, 2);
    assert!(r.d.inner.lock().await.cache.seen.thumb.is_some(), "the next action is compared with it");
}

#[tokio::test]
async fn a_black_screenshot_says_the_screen_is_protected() {
    let black = ictl_imaging::solid_png_for_test(400, 800, [0, 0, 0, 255]);
    let r = rig(device().with_surface(|s| s.with_pngs([black]))).await;
    let c = caption(call(&r, shot(0)).await);
    assert!(c.ends_with(" (via UiAutomator2) (the screen is protected and shows black)"), "{c}");
    // the picture kept says it too
    assert!(caption(call(&r, shot(1000)).await).ends_with(" (the screen is protected and shows black)"));
}

/// Review I2: a screen woken for the screenshot may still show black as it comes on: not said to be protected
#[tokio::test(start_paused = true)]
async fn dark_screen_gets_no_protected_caption() {
    let black = ictl_imaging::solid_png_for_test(400, 800, [0, 0, 0, 255]);
    let dark = device()
        .with_shell("dumpsys power", stdout("Power Manager State:\n  mWakefulness=Asleep\n"))
        .with_shell("dumpsys power", stdout("Power Manager State:\n  mWakefulness=Awake\n"));
    let r = rig(dark.with_surface(|s| s.with_locks([UNLOCKED]).with_pngs([black]))).await;
    let c = caption(call(&r, shot(0)).await);
    assert_eq!(c, "400x800 points, image pixels are point coordinates (via UiAutomator2)");
    assert_eq!(r.ops().await, ["key(224)"], "woken first");
}

#[tokio::test]
async fn keep_locked_list_is_refused_when_locked() {
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED]))).await;
    let (message, failure) = error(call(&r, list(true)).await);
    assert_eq!(message, "The phone is locked: it isn't unlocked for someone who only watches");
    assert_eq!(failure, None, "a look: nothing to deliver");
    assert!(r.ops().await.is_empty(), "not woken, not unlocked");
    assert_eq!(calls(&r, Method::Tree).await, 0);
}

#[tokio::test]
async fn locked_with_passcode_sends_nothing() {
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED, LOCKED]))).await;
    let (message, failure) = error(call(&r, list(false)).await);
    assert_eq!(message, PASSCODE);
    assert_eq!(failure, PREFLIGHT);
    assert_eq!(r.ops().await, ["key(224)", "shell(wm dismiss-keyguard)"]);
    assert_eq!(calls(&r, Method::Tree).await, 0, "nothing read past the lock screen");
    let (message, failure) = error(call(&r, shot(0)).await);
    assert_eq!((message.as_str(), failure), (PASSCODE, PREFLIGHT));
    assert_eq!(calls(&r, Method::Screenshot).await, 0);
    // the status says what the last unlock found
    let status = text(call(&r, Request::Status).await);
    assert!(
        status.contains(
            "\nLocked: locked (no passcode is saved; unlock by hand, or save a PIN with iphone-control passcode set)\n"
        ),
        "{status}"
    );
}

#[tokio::test]
async fn locked_without_passcode_unlocks_then_acts() {
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED, UNLOCKED]).with_pngs([blue()]))).await;
    let c = caption(call(&r, shot(0)).await);
    assert!(
        c.starts_with(&format!("400x800 points, image pixels are point coordinates (via UiAutomator2){UNLOCK_NOTE}")),
        "{c}"
    );
    assert_eq!(r.ops().await, ["key(224)", "shell(wm dismiss-keyguard)"]);
    assert_eq!(calls(&r, Method::Screenshot).await, 1);
    // seen unlocked a moment ago: not asked again, nor said again
    let listed = text(call(&r, list(false)).await);
    assert!(!listed.contains(UNLOCK_NOTE), "{listed}");
    assert_eq!(calls(&r, Method::LockState).await, 2);
    assert_eq!(r.ops().await.len(), 2);
}

#[tokio::test]
async fn an_unlock_note_goes_on_the_first_line() {
    let rows = fixture_tree("settings-home");
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED, UNLOCKED]).with_trees([rows]))).await;
    let listed = text(call(&r, list(false)).await);
    let (first, rest) = listed.split_once('\n').unwrap();
    assert!(first.contains(UNLOCK_NOTE) && !rest.contains(UNLOCK_NOTE), "{listed}");
}

#[tokio::test]
async fn settle_does_not_unlock() {
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED]).with_pngs([blue()]))).await;
    let settled = text(call(&r, Request::Settle { max_ms: 1000 }).await);
    assert!(settled.starts_with("Picture still ("), "{settled}");
    assert!(r.ops().await.is_empty());
    assert_eq!(calls(&r, Method::LockState).await, 0);
}

#[tokio::test]
async fn wait_for_unlocks_first() {
    let rows = fixture_tree("settings-home");
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED, UNLOCKED]).with_trees([rows]))).await;
    let req = Request::WaitFor { text: "Network".into(), timeout_ms: 1000, selector: Default::default() };
    let found = text(call(&r, req).await);
    assert!(found.contains(UNLOCK_NOTE), "{found}");
    assert_eq!(r.ops().await, ["key(224)", "shell(wm dismiss-keyguard)"]);
}

fn scan(x: Option<f64>) -> Request {
    Request::ScrollCollect(ScrollCollect {
        down: true,
        max_scrolls: 1,
        filter: String::new(),
        until: String::new(),
        limit: 10,
        x,
    })
}

#[tokio::test]
async fn scroll_x_is_kept_off_the_edge() {
    let r = rig(device()).await;
    let collected = text(call(&r, scan(Some(2.0))).await);
    let ops = r.ops().await;
    assert_eq!(ops.len(), 1, "{ops:?}");
    assert!(ops[0].starts_with("swipe(24,544 -> 24,264, "), "{ops:?}");
    assert!(
        collected.ends_with(
            "\nNote: x=2 is too close to the screen's edge, where a swipe is the back gesture with gesture \
             navigation; swiped at x=24 instead"
        ),
        "{collected}"
    );
    // the other edge
    let r = rig(device()).await;
    call(&r, scan(Some(399.0))).await;
    assert!(r.ops().await[0].starts_with("swipe(376,544 -> 376,264, "));
    // inside: as asked, nothing said
    let r = rig(device()).await;
    let collected = text(call(&r, scan(Some(100.0))).await);
    assert!(r.ops().await[0].starts_with("swipe(100,544 -> 100,264, "));
    assert!(!collected.contains("Note: x="), "{collected}");
}

#[tokio::test]
async fn scroll_x_off_the_screen_is_the_ios_refusal() {
    let r = rig(device()).await;
    let (message, failure) = error(call(&r, scan(Some(500.0))).await);
    assert_eq!(message, "x must be between 0 and the screen's width (400 points); nothing was done");
    assert_eq!(failure, PREFLIGHT);
    assert!(r.ops().await.is_empty());
}

/// The alert's text and data
async fn alert_of(r: &Rig) -> (String, Option<String>) {
    match call(r, Request::AlertCheck).await {
        Response::Text { text, data: Some(Data::Alert { text: alert }), .. } => (text, alert),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn permission_dialog_is_an_alert() {
    let dialog = fixture_tree("permission-dialog");
    let r = rig(device().with_surface(|s| s.with_foregrounds([Some(PERMISSIONS)]).with_trees([dialog]))).await;
    let question = "Allow Camera to take pictures and record video?";
    assert_eq!(
        alert_of(&r).await,
        (
            format!(
                "\nNote: a system alert is on screen: “{question}”, taps and swipes land on the alert; first tap a \
                 button on the alert with iphone_tap_element"
            ),
            Some(question.to_owned())
        )
    );
    assert!(r.ops().await.is_empty());
}

#[tokio::test]
async fn app_in_front_is_not_an_alert() {
    // the app's own dialog is the settled tree's note, not a system alert
    let dialog = fixture_tree("app-alert");
    let r = rig(device().with_surface(|s| s.with_foregrounds([Some(SETTINGS)]).with_trees([dialog]))).await;
    assert_eq!(alert_of(&r).await, (String::new(), None));
    assert_eq!(calls(&r, Method::Tree).await, 0, "not read for an app");
}

#[tokio::test]
async fn a_page_of_a_dialog_package_is_no_alert() {
    // Settings › Permissions is the permission controller's, full screen: no dialog in the tree
    let page = fixture_tree("settings-home");
    let r = rig(device().with_surface(|s| s.with_foregrounds([Some(PERMISSIONS)]).with_trees([page]))).await;
    assert_eq!(alert_of(&r).await, (String::new(), None));
}

#[tokio::test]
async fn systemui_dialog_is_an_alert_but_its_shade_is_not() {
    let dialog = fixture_tree("permission-dialog");
    let shade = fixture_tree("settings-home");
    let systemui = Some("com.android.systemui");
    let r = rig(device().with_surface(|s| s.with_foregrounds([systemui]).with_trees([dialog, shade]))).await;
    assert!(alert_of(&r).await.1.is_some());
    assert_eq!(alert_of(&r).await, (String::new(), None));
}

/// Fix round 1: a lock state still uncertain once woken and dismissed refuses input alone. A screenshot and the
/// element tree go on as before phase 3b (nothing kept as unlocked); a tap is refused and nothing is sent
#[tokio::test(start_paused = true)]
async fn an_uncertain_lock_refuses_input_but_not_a_look() {
    let r = rig(device().with_surface(|s| s.with_locks([UNCERTAIN]).with_pngs([blue()]))).await;
    caption(call(&r, shot(0)).await);
    text(call(&r, list(false)).await);
    assert!(r.d.inner.lock().await.unlock.unlocked_at.is_none(), "not kept as unlocked");
    let (message, failure) = error(call(&r, Request::Tap { x: 10.0, y: 20.0, count: 1 }).await);
    assert_eq!((message.as_str(), failure), (PASSCODE, PREFLIGHT));
    let ops = r.d.inner.lock().await.surface().expect("a device").fake().ops();
    let sent: Vec<_> = ops.iter().filter(|o| !o.starts_with("shell(dumpsys power)")).collect();
    assert_eq!(sent, ["key(224)", "shell(wm dismiss-keyguard)"], "woken and dismissed once, nothing tapped");
}

/// The status's lock line says what is saved for the phone: nothing yet, a PIN, a PIN whose auto-unlock is off
#[test]
fn lock_line_follows_what_is_saved() {
    use crate::tools::lock_text;
    let en = |locked, uncertain, seen, saved, disabled| {
        ictl_l10n::with_lang(ictl_l10n::Lang::En, || lock_text(locked, uncertain, seen, saved, disabled))
    };
    assert_eq!(en(false, false, false, true, true), "unlocked");
    assert_eq!(en(true, false, true, true, false), "locked (actions unlock automatically)");
    let off = en(true, false, true, true, true);
    assert!(off.contains("disabled") && off.contains("iphone-control unlock-reset"), "{off}");
    let none = en(true, false, true, false, false);
    assert!(none.contains("iphone-control passcode set"), "{none}");
    assert!(!none.contains("isn't available"), "{none}");
    let swipe = en(true, false, false, false, false);
    assert_eq!(swipe, "locked (actions unlock automatically unless a passcode is set)");
    let zh = ictl_l10n::with_lang(ictl_l10n::Lang::Zh, || lock_text(true, false, true, true, true));
    assert!(zh.contains("unlock-reset") && zh.contains("已锁屏"), "{zh}");
}
