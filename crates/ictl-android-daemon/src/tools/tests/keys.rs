//! The buttons (Home, Back, Recents, the volume, locking the screen) through the request pipeline against a scripted
//! device ([`ictl_android::fake::FakeDevice`])

use std::time::Duration;

use ictl_android::fake::{FakeDevice, stdout};
use ictl_behavior::LockCheck;
use ictl_behavior::fake::{Method, tree_of};
use ictl_protocol::{Delivery, FailureStage, Request, Response};

use crate::core::CallCtx;
use crate::dispatch::tests::{PREFLIGHT, Rig, SCREEN, device, error, rig, text};

const LOCKED: LockCheck = LockCheck { locked: true, uncertain: false };
const UNLOCKED: LockCheck = LockCheck { locked: false, uncertain: false };
const LAUNCHER: &str = "com.google.android.apps.nexuslauncher";
const APP: &str = "com.example.app";
const PERMISSIONS: &str = "com.google.android.permissioncontroller";

fn press(button: &str) -> Request {
    Request::PressButton { button: button.into() }
}

async fn call(r: &Rig, req: Request) -> Response {
    r.call(req, CallCtx::default()).await
}

/// The text and whether it reports a system alert
fn reported(r: Response) -> (String, bool) {
    match r {
        Response::Text { text, outcome, .. } => (text, outcome.is_some_and(|o| o.alert_reported)),
        other => panic!("not a text: {other:?}"),
    }
}

async fn calls(r: &Rig, method: Method) -> usize {
    r.d.inner.lock().await.surface().expect("a device").fake().surface().calls(method)
}

/// Home is "pressed" once the launcher is in front, looked for every 150 ms
#[tokio::test(start_paused = true)]
async fn home_waits_for_launcher() {
    let fronts = [Some(APP), Some(APP), Some(LAUNCHER)];
    let r = rig(device().with_surface(|s| s.with_foregrounds(fronts))).await;
    let t0 = tokio::time::Instant::now();
    assert_eq!(reported(call(&r, press("home")).await), ("Pressed home".into(), false));
    assert_eq!(t0.elapsed(), Duration::from_millis(300), "two looks 150 ms apart before the launcher");
    assert_eq!(r.ops().await, ["key(3)"]);
    assert_eq!(calls(&r, Method::Foreground).await, 3);
}

/// The iOS daemon's words when the home screen didn't come within 2 s; pressed once, never again
#[tokio::test(start_paused = true)]
async fn home_that_stays_in_the_app_says_so() {
    let r = rig(device().with_surface(|s| s.with_foregrounds([Some(APP)]))).await;
    let t0 = tokio::time::Instant::now();
    assert_eq!(
        reported(call(&r, press("home")).await),
        ("Pressed home, but the foreground is still com.example.app; take a screenshot".into(), false)
    );
    assert!(t0.elapsed() >= Duration::from_secs(2), "{:?}", t0.elapsed());
    assert_eq!(r.ops().await, ["key(3)"]);
}

/// A system dialog that Home didn't close is reported as the iOS daemon reports an alert in the way of Home: not
/// pressed again
#[tokio::test(start_paused = true)]
async fn home_behind_a_system_dialog_reports_it() {
    let dialog = tree_of(SCREEN, &[("Alert", "Allow Example to send notifications?", (20.0, 300.0, 360.0, 200.0))]);
    let fake = || device().with_surface(|s| s.with_foregrounds([Some(PERMISSIONS)]).with_trees([dialog.clone()]));
    let r = rig(fake()).await;
    assert_eq!(
        reported(call(&r, press("home")).await),
        (
            "a system alert is on screen: “Allow Example to send notifications?”, pressing Home had no effect, not \
             pressed again; first tap a button on the alert with iphone_tap_element"
                .into(),
            true
        )
    );
    assert_eq!(r.ops().await, ["key(3)"]);
    // someone watches the screen: they tap it there
    let r = rig(fake()).await;
    let watched = CallCtx { watched: true, ..CallCtx::default() };
    assert_eq!(
        reported(r.call(press("home"), watched).await),
        (
            "a system alert is on screen: “Allow Example to send notifications?”, pressing Home had no effect; first \
             tap a button on the alert"
                .into(),
            true
        )
    );
}

#[tokio::test]
async fn back_and_recents_keycodes() {
    let r = rig(device()).await;
    assert_eq!(text(call(&r, press("back")).await), "Pressed back");
    assert_eq!(text(call(&r, press("recents")).await), "Pressed recents");
    assert_eq!(text(call(&r, press("volume_up")).await), "Pressed volume_up");
    assert_eq!(text(call(&r, press("volume-down")).await), "Pressed volume-down");
    assert_eq!(r.ops().await, ["key(4)", "key(187)", "key(24)", "key(25)"]);
}

/// The keys but lock unlock the phone first, as every action
#[tokio::test]
async fn back_unlocks_first() {
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED, UNLOCKED]))).await;
    let pressed = text(call(&r, press("back")).await);
    assert!(pressed.starts_with("Pressed back (the phone was locked and was unlocked first"), "{pressed}");
    assert_eq!(r.ops().await, ["key(224)", "shell(wm dismiss-keyguard)", "key(4)"]);
}

/// The screen's states `dumpsys power` gives, one per read, the last repeating
fn screen(mut d: FakeDevice, states: &[&str]) -> FakeDevice {
    for state in states {
        d = d.with_shell("dumpsys power", stdout(&format!("Power Manager State:\n  mWakefulness={state}\n")));
    }
    d
}

/// What was sent, but the reads of the screen's state
async fn sent(r: &Rig) -> Vec<String> {
    r.ops().await.into_iter().filter(|o| o != "shell(dumpsys power)").collect()
}

/// Power on a dark screen would turn it on: a phone already locked isn't pressed, nor unlocked
#[tokio::test]
async fn lock_when_already_locked_presses_nothing() {
    let r = rig(screen(device(), &["Awake"]).with_surface(|s| s.with_locks([LOCKED]))).await;
    assert_eq!(text(call(&r, press("lock")).await), "Locked");
    assert!(sent(&r).await.is_empty(), "{:?}", r.ops().await);
}

/// A dark screen with no lock screen yet (it comes a while after, or never without a screen lock): done already,
/// nothing pressed
#[tokio::test]
async fn dark_unlocked_screen_presses_nothing() {
    for state in ["Asleep", "Dozing"] {
        let r = rig(screen(device(), &[state]).with_surface(|s| s.with_locks([UNLOCKED]))).await;
        assert_eq!(text(call(&r, press("lock")).await), "Locked");
        assert_eq!(r.ops().await, ["shell(dumpsys power)"], "{state}");
    }
}

/// Pressed once, then waited for until it is locked
#[tokio::test(start_paused = true)]
async fn lock_presses_power_and_waits_for_the_lock() {
    let r =
        rig(screen(device(), &["Awake"]).with_surface(|s| s.with_locks([UNLOCKED, UNLOCKED, UNLOCKED, LOCKED]))).await;
    r.d.inner.lock().await.unlock.unlocked_at = Some(std::time::Instant::now());
    assert_eq!(text(call(&r, press("lock")).await), "Locked");
    assert_eq!(sent(&r).await, ["key(26)"], "not unlocked first, pressed once");
    assert!(r.d.inner.lock().await.unlock.unlocked_at.is_none(), "no longer known unlocked");
}

/// Without a screen lock no lock screen ever shows: the screen going dark is the phone locked
#[tokio::test(start_paused = true)]
async fn lock_without_keyguard_succeeds_when_screen_goes_dark() {
    let r = rig(screen(device(), &["Awake", "Awake", "Asleep"]).with_surface(|s| s.with_locks([UNLOCKED]))).await;
    assert_eq!(text(call(&r, press("lock")).await), "Locked");
    assert_eq!(sent(&r).await, ["key(26)"]);
    // and locking again presses nothing: that would turn the screen back on
    assert_eq!(text(call(&r, press("lock")).await), "Locked");
    assert_eq!(sent(&r).await, ["key(26)"]);
}

/// Neither dark nor locked within 3 s: said so, the key known delivered; never pressed again
#[tokio::test(start_paused = true)]
async fn lock_that_doesnt_lock_says_so() {
    let r = rig(screen(device(), &["Awake"]).with_surface(|s| s.with_locks([UNLOCKED]))).await;
    let (message, failure) = error(call(&r, press("lock")).await);
    assert_eq!(
        message,
        "Pressed the power key, but 3 s later the screen was still on and the phone not locked; take a screenshot \
         to see the screen as it is now"
    );
    assert_eq!(failure.map(|f| (f.delivery, f.stage)), Some((Delivery::Sent, FailureStage::Readback)));
    assert_eq!(sent(&r).await, ["key(26)"]);
}

/// A screen whose state can't be read may be dark, so nothing is pressed
#[tokio::test]
async fn lock_with_an_unknown_screen_presses_nothing() {
    for d in [device(), screen(device(), &["Unknown"])] {
        let r = rig(d.with_surface(|s| s.with_locks([UNLOCKED]))).await;
        let (message, failure) = error(call(&r, press("lock")).await);
        assert_eq!(
            message,
            "Can't tell whether the screen is on, so the power key wasn't pressed (on a dark screen it would turn it \
             on); take a screenshot first"
        );
        assert_eq!(failure, PREFLIGHT);
        assert!(sent(&r).await.is_empty());
    }
}
