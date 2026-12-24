//! The gestures (tap, a sequence of taps, long press, swipe, tap by name) and the lock screen before them, through
//! the request pipeline against a scripted device ([`ictl_android::fake::FakeDevice`])

use std::time::{Duration, Instant};

use ictl_android::fake::{FakeDevice, stdout};
use ictl_android::ops::ShellOutput;
use ictl_behavior::fake::{Method, tree_of};
use ictl_behavior::{Failure, LockCheck};
use ictl_protocol::{ActionFailure, Delivery, FailureStage, Request, Response};
use ictl_ui::Tree;

use crate::core::CallCtx;
use crate::dispatch::tests::{PREFLIGHT, Rig, SCREEN, SCREEN_STATE, device, error, rig, text};

const LOCKED: LockCheck = LockCheck { locked: true, uncertain: false };
const UNLOCKED: LockCheck = LockCheck { locked: false, uncertain: false };
const UNCERTAIN: LockCheck = LockCheck { locked: false, uncertain: true };
/// A passcode and no PIN saved for the phone ([`crate::unlock`])
const PASSCODE: &str = "The phone is locked with a passcode and no PIN is saved for it; unlock it by hand, or, if it is \
                        a PIN, save it with iphone-control passcode set to unlock automatically";
const UNLOCK_NOTE: &str = " (the phone was locked and was unlocked first, which took ";
/// The iOS daemon's words (`ictl-daemon/src/tools/input/gesture.rs` `prepare_coordinates`)
const VIEW_CHANGED: &str = "The display changed or its geometry is unavailable. Retry on the new picture.";
const WAKE_AND_DISMISS: [&str; 2] = ["key(224)", "shell(wm dismiss-keyguard)"];

fn tap() -> Request {
    Request::Tap { x: 10.0, y: 20.0, count: 1 }
}

fn swipe(hold: f64) -> Request {
    Request::Swipe { from: (200.0, 600.0), to: (200.0, 200.0), seconds: 0.3, hold }
}

async fn call(r: &Rig, req: Request) -> Response {
    r.call(req, CallCtx::default()).await
}

async fn calls(r: &Rig, method: Method) -> usize {
    r.d.inner.lock().await.surface().expect("a device").fake().surface().calls(method)
}

/// A list of 15 rows, moved up by `offset` dp: enough elements for a swipe to wait for it to stop
fn list(offset: f64) -> Tree {
    let labels: Vec<String> = (0..15).map(|i| format!("Row {i}")).collect();
    let rows: Vec<_> = labels
        .iter()
        .enumerate()
        .map(|(i, l)| ("Cell", l.as_str(), (0.0, 50.0 * i as f64 - offset, 400.0, 48.0)))
        .collect();
    tree_of(SCREEN, &rows)
}

#[tokio::test]
async fn locked_with_passcode_sends_nothing() {
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED, LOCKED]))).await;
    let (message, failure) = error(call(&r, tap()).await);
    assert_eq!((message.as_str(), failure), (PASSCODE, PREFLIGHT));
    assert_eq!(r.ops().await, WAKE_AND_DISMISS, "woken and dismissed, nothing tapped");
}

#[tokio::test]
async fn locked_without_passcode_unlocks_then_taps() {
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED, UNLOCKED]))).await;
    let tapped = text(call(&r, tap()).await);
    assert!(tapped.starts_with(&format!("Tapped (10,20){UNLOCK_NOTE}")), "{tapped}");
    assert_eq!(r.ops().await, ["key(224)", "shell(wm dismiss-keyguard)", "tap_count(10,20, 1)"]);
}

/// Carried from D7: a keyguard that can't be told gone after the dismiss isn't counted as gone: refused, nothing
/// tapped, nothing remembered as unlocked
#[tokio::test(start_paused = true)]
async fn an_uncertain_read_after_the_dismiss_is_not_unlocked() {
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED, UNCERTAIN]))).await;
    let (message, failure) = error(call(&r, tap()).await);
    assert_eq!((message.as_str(), failure), (PASSCODE, PREFLIGHT));
    assert_eq!(r.ops().await, WAKE_AND_DISMISS);
    assert!(r.d.inner.lock().await.unlock.unlocked_at.is_none(), "not cached as unlocked");
    // asked again until the wait ran out, an uncertain answer each time
    assert!(calls(&r, Method::LockState).await > 3);
}

/// An uncertain read while the keyguard goes is waited past: a definite unlocked read lets the tap through
#[tokio::test(start_paused = true)]
async fn an_uncertain_read_is_waited_past() {
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED, UNCERTAIN, UNLOCKED]))).await;
    let tapped = text(call(&r, tap()).await);
    assert!(tapped.contains(UNLOCK_NOTE), "{tapped}");
    assert_eq!(r.ops().await, ["key(224)", "shell(wm dismiss-keyguard)", "tap_count(10,20, 1)"]);
}

/// Minor 3 of the 3a final review: a first read that can't tell whether the phone is locked isn't taken as unlocked.
/// The phone is woken and its keyguard dismissed once, and read again: sure it is unlocked, then tapped (no unlock
/// note, it may not have been locked)
#[tokio::test(start_paused = true)]
async fn uncertain_lock_read_is_checked_again_before_a_tap() {
    let r = rig(device().with_surface(|s| s.with_locks([UNCERTAIN, UNLOCKED]))).await;
    assert_eq!(text(call(&r, tap()).await), "Tapped (10,20)");
    assert_eq!(r.ops().await, ["key(224)", "shell(wm dismiss-keyguard)", "tap_count(10,20, 1)"]);
    assert!(r.d.inner.lock().await.unlock.unlocked_at.is_some(), "seen unlocked for sure");
}

/// Still uncertain once woken and dismissed: refused before anything of the tool is sent, in the words of a lock
/// with a passcode
#[tokio::test(start_paused = true)]
async fn uncertain_twice_is_refused_preflight() {
    let r = rig(device().with_surface(|s| s.with_locks([UNCERTAIN, UNCERTAIN]))).await;
    let (message, failure) = error(call(&r, tap()).await);
    assert_eq!((message.as_str(), failure), (PASSCODE, PREFLIGHT));
    assert_eq!(r.ops().await, WAKE_AND_DISMISS, "woken and dismissed once, nothing tapped");
    assert!(r.d.inner.lock().await.unlock.unlocked_at.is_none(), "not cached as unlocked");
}

/// Fix round 1: a lock state that stays uncertain isn't woken and dismissed at every call (its PIN screen raised each
/// time): once, then only read for a while
#[tokio::test(start_paused = true)]
async fn an_uncertain_lock_is_woken_once_not_at_every_call() {
    let r = rig(device().with_surface(|s| s.with_locks([UNCERTAIN]))).await;
    for _ in 0..2 {
        let (message, failure) = error(call(&r, tap()).await);
        assert_eq!((message.as_str(), failure), (PASSCODE, PREFLIGHT));
    }
    assert_eq!(r.ops().await, WAKE_AND_DISMISS, "one wake and dismiss for both");
    let g = r.d.inner.lock().await;
    assert!(g.unlock.uncertain_at.is_some());
    assert!(g.unlock.passcode_at.is_none(), "no passcode is said to be known");
}

/// Fix round 2: uncertain, then surely locked within the uncertain lock's while: refused at once, not woken and
/// dismissed again (the PIN screen raised twice), and no passcode said to be known
#[tokio::test(start_paused = true)]
async fn a_locked_read_within_the_uncertain_cooldown_is_refused_unwoken() {
    // the first read can't tell; every later one is surely locked
    let r = rig(device().with_surface(|s| s.with_locks([UNCERTAIN, LOCKED]))).await;
    let (message, failure) = error(call(&r, tap()).await);
    assert_eq!((message.as_str(), failure), (PASSCODE, PREFLIGHT));
    assert_eq!(r.ops().await, WAKE_AND_DISMISS, "the one round");
    assert!(r.d.inner.lock().await.unlock.uncertain_at.is_some());
    let (message, failure) = error(call(&r, tap()).await);
    assert_eq!((message.as_str(), failure), (PASSCODE, PREFLIGHT));
    assert_eq!(r.ops().await, WAKE_AND_DISMISS, "not woken nor dismissed again");
    assert!(r.d.inner.lock().await.unlock.passcode_at.is_none(), "no passcode said to be known");
}

/// D7 kept: a phone found to have a passcode a moment ago isn't woken for an uncertain read either
#[tokio::test(start_paused = true)]
async fn an_uncertain_read_within_the_passcode_cooldown_is_refused_unwoken() {
    let r = rig(device().with_surface(|s| s.with_locks([UNCERTAIN]))).await;
    r.d.inner.lock().await.unlock.passcode_at = Some(Instant::now());
    let (message, failure) = error(call(&r, tap()).await);
    assert_eq!((message.as_str(), failure), (PASSCODE, PREFLIGHT));
    assert!(r.ops().await.is_empty(), "not woken nor dismissed");
}

/// Unlocked by hand within the uncertain lock's while: a sure read lets the tap through at once
#[tokio::test(start_paused = true)]
async fn a_sure_unlocked_read_within_the_uncertain_cooldown_goes_ahead() {
    let r = rig(device().with_surface(|s| s.with_locks([UNLOCKED]))).await;
    r.d.inner.lock().await.unlock.uncertain_at = Some(Instant::now());
    assert_eq!(text(call(&r, tap()).await), "Tapped (10,20)");
    assert_eq!(r.ops().await, ["tap_count(10,20, 1)"]);
    assert!(r.d.inner.lock().await.unlock.uncertain_at.is_none(), "seen unlocked: forgotten");
}

/// Carried from D7: a phone found to have a passcode a moment ago isn't woken again at every call
#[tokio::test]
async fn a_passcode_found_lately_is_not_woken_again() {
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED, LOCKED]))).await;
    error(call(&r, tap()).await);
    let reads = calls(&r, Method::LockState).await;
    let (message, failure) = error(call(&r, tap()).await);
    assert_eq!((message.as_str(), failure), (PASSCODE, PREFLIGHT));
    assert_eq!(r.ops().await, WAKE_AND_DISMISS, "not woken nor dismissed again");
    assert_eq!(calls(&r, Method::LockState).await, reads + 1, "only looked at");
    // a while later it is tried again
    {
        let mut g = r.d.inner.lock().await;
        g.unlock.passcode_at = Instant::now().checked_sub(Duration::from_secs(31));
        assert!(g.unlock.passcode_at.is_some());
    }
    error(call(&r, tap()).await);
    assert_eq!(r.ops().await.len(), 4, "woken and dismissed again");
}

/// Unlocked by hand, as the refusal asks: the next tap goes through at once, even right after a passcode was found
#[tokio::test]
async fn unlocked_by_hand_taps_at_once() {
    let r = rig(device().with_surface(|s| s.with_locks([UNLOCKED]))).await;
    r.d.inner.lock().await.unlock.passcode_at = Some(Instant::now());
    assert_eq!(text(call(&r, tap()).await), "Tapped (10,20)");
    assert_eq!(r.ops().await, ["tap_count(10,20, 1)"]);
    assert!(r.d.inner.lock().await.unlock.passcode_at.is_none(), "seen unlocked: no passcode known any more");
    let status = text(call(&r, Request::Status).await);
    assert!(status.contains("\nLocked: unlocked\n"), "{status}");
}

/// The screen's states `dumpsys power` gives, one per read, the last repeating
fn screen(mut d: FakeDevice, states: &[&str]) -> FakeDevice {
    for state in states {
        d = d.with_shell("dumpsys power", stdout(&format!("Power Manager State:\n  mWakefulness={state}\n")));
    }
    d
}

/// Review I2: no screen lock and the screen timed out: no keyguard, but a dark display drops what is injected. Woken
/// once (`WAKEUP`, not an input of the tool), seen lit, then tapped; no unlock note, nothing was unlocked
#[tokio::test(start_paused = true)]
async fn dark_unlocked_screen_is_woken_before_a_tap() {
    for dark in ["Asleep", "Dozing"] {
        let r = rig(screen(device(), &[dark, dark, "Awake"]).with_surface(|s| s.with_locks([UNLOCKED]))).await;
        assert_eq!(text(call(&r, tap()).await), "Tapped (10,20)", "{dark}");
        assert_eq!(
            r.all_ops().await,
            [SCREEN_STATE, "key(224)", SCREEN_STATE, SCREEN_STATE, "tap_count(10,20, 1)"],
            "{dark}: woken once, looked at until lit"
        );
    }
}

/// A screen that stays dark once woken: refused before anything of the tool is sent, the wake key not sent again
#[tokio::test(start_paused = true)]
async fn a_screen_that_stays_dark_is_refused() {
    let r = rig(screen(device(), &["Asleep"]).with_surface(|s| s.with_locks([UNLOCKED]))).await;
    let (message, failure) = error(call(&r, tap()).await);
    assert_eq!(
        (message.as_str(), failure),
        ("The screen is dark and didn't turn on after the wake key; nothing else was sent. Check the phone", PREFLIGHT)
    );
    assert_eq!(r.ops().await, ["key(224)"]);
    assert!(r.d.inner.lock().await.unlock.unlocked_at.is_none(), "not cached as ready");
}

/// A screen whose state can't be read (the read fails, exits non-zero, or doesn't say) goes ahead as before: nothing
/// woken
#[tokio::test]
async fn wakefulness_unreadable_goes_ahead() {
    let failed = ShellOutput { stdout: Vec::new(), stderr: b"no".to_vec(), code: 1 };
    let fakes = [
        device().fail_op("shell", Failure::msg("adb went away")),
        device().with_shell("dumpsys power", failed),
        screen(device(), &["Unknown"]),
        device(),
    ];
    for d in fakes {
        let r = rig(d.with_surface(|s| s.with_locks([UNLOCKED]))).await;
        assert_eq!(text(call(&r, tap()).await), "Tapped (10,20)");
        assert_eq!(r.all_ops().await, [SCREEN_STATE, "tap_count(10,20, 1)"]);
    }
}

#[tokio::test]
async fn stale_view_token_is_refused() {
    // locked too: refused before it is woken
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED, UNLOCKED]))).await;
    let ctx = CallCtx { expect_view: Some("1080x2400@420r90".into()), ..CallCtx::default() };
    let (message, failure) = error(r.call(tap(), ctx).await);
    assert_eq!((message.as_str(), failure), (VIEW_CHANGED, PREFLIGHT));
    assert!(r.ops().await.is_empty(), "nothing sent, not even the wake");
    // as on iOS, a sequence of taps has no display to check
    for req in [Request::LongPress { x: 1.0, y: 2.0, seconds: 1.0 }, swipe(0.0)] {
        let ctx = CallCtx { expect_view: Some("other".into()), ..CallCtx::default() };
        let (message, failure) = error(r.call(req, ctx).await);
        assert_eq!((message.as_str(), failure), (VIEW_CHANGED, PREFLIGHT));
    }
    assert!(r.ops().await.is_empty());
    // the display the point was measured on: tapped, once unlocked
    let ctx = CallCtx { expect_view: Some("400x800r0".into()), ..CallCtx::default() };
    let tapped = text(r.call(tap(), ctx).await);
    assert!(tapped.starts_with("Tapped (10,20)"), "{tapped}");
    assert_eq!(r.ops().await, ["key(224)", "shell(wm dismiss-keyguard)", "tap_count(10,20, 1)"]);
}

#[tokio::test]
async fn double_tap_is_one_gesture() {
    let r = rig(device()).await;
    assert_eq!(text(call(&r, Request::Tap { x: 10.0, y: 20.0, count: 2 }).await), "Tapped (10,20), 2 times");
    assert_eq!(r.ops().await, ["tap_count(10,20, 2)"]);
}

#[tokio::test]
async fn failed_tap_is_not_resent() {
    let lost = Failure::action(Delivery::Sent, FailureStage::Reply, "lost on the way back");
    let r = rig(device().fail_op("tap_count", lost)).await;
    let (message, failure) = error(call(&r, tap()).await);
    assert_eq!(message, "lost on the way back");
    assert_eq!(failure, Some(ActionFailure { delivery: Delivery::Sent, stage: FailureStage::Reply }));
    assert_eq!(r.ops().await, ["tap_count(10,20, 1)"], "sent once, not again nor another way");
    assert_eq!(calls(&r, Method::Tap).await, 0);
}

#[tokio::test]
async fn tap_sequence_is_one_gesture() {
    let r = rig(device()).await;
    let req = Request::TapSequence { points: vec![(60.0, 548.0), (23.5, 548.0)] };
    assert_eq!(text(call(&r, req).await), "Tapped 2 points in one gesture: (60,548) (23.5,548)");
    assert_eq!(r.ops().await, ["tap_sequence(60,548 23.5,548)"]);
}

#[tokio::test]
async fn long_press_says_how_long() {
    let r = rig(device()).await;
    let req = Request::LongPress { x: 10.0, y: 20.5, seconds: 1.5 };
    assert_eq!(text(call(&r, req).await), "Long-pressed (10,20.5) for 1.5 s");
    assert_eq!(r.ops().await, ["long_press(10,20.5, 1.5)"]);
}

#[tokio::test]
async fn swipe_waits_until_list_stops() {
    let r = rig(device().with_surface(|s| s.with_trees([list(0.0), list(50.0), list(80.0), list(80.0)]))).await;
    assert_eq!(text(call(&r, swipe(0.0)).await), "Swiped (200,600) → (200,200)");
    assert_eq!(r.ops().await, ["swipe(200,600 -> 200,200, 0.3)"]);
    assert_eq!(calls(&r, Method::Tree).await, 4, "read until two reads agree");
    let g = r.d.inner.lock().await;
    let swiped = g.cache.swiped_tree.as_ref().expect("the read that saw it stop");
    assert!(swiped.still);
    let row = swiped.read.elements.iter().find(|e| e.label == "Row 5").expect("a row");
    assert_eq!(row.center.1, 250 - 80 + 24, "the last read");
}

#[tokio::test(start_paused = true)]
async fn a_list_still_moving_is_said_so() {
    // up and down by 20 dp at every read: never still
    let moving: Vec<Tree> = (0..200).map(|i| list(if i % 2 == 0 { 0.0 } else { 20.0 })).collect();
    let r = rig(device().with_surface(|s| s.with_trees(moving))).await;
    assert_eq!(
        text(call(&r, swipe(0.0)).await),
        "Swiped (200,600) → (200,200) (the list was still moving after 2.5 s, it may still be scrolling)"
    );
    assert!(r.d.inner.lock().await.cache.swiped_tree.is_none());
}

#[tokio::test]
async fn a_screen_with_few_elements_is_not_waited_for() {
    let r = rig(device().with_surface(|s| s.with_trees([Tree::default()]))).await;
    assert_eq!(text(call(&r, swipe(0.0)).await), "Swiped (200,600) → (200,200)");
    assert_eq!(calls(&r, Method::Tree).await, 1);
    let g = r.d.inner.lock().await;
    assert!(!g.cache.swiped_tree.as_ref().expect("its one read").still, "unconfirmed");
}

#[tokio::test]
async fn a_watched_swipe_does_not_wait() {
    let r = rig(device().with_surface(|s| s.with_trees([list(0.0), list(50.0)]))).await;
    let ctx = CallCtx { watched: true, ..CallCtx::default() };
    assert_eq!(text(r.call(swipe(0.0), ctx).await), "Swiped (200,600) → (200,200)");
    assert_eq!(calls(&r, Method::Tree).await, 0);
    assert!(r.d.inner.lock().await.cache.swiped_tree.is_none());
}

#[tokio::test]
async fn a_held_swipe_is_one_drag() {
    let r = rig(device()).await;
    let ctx = CallCtx { watched: true, ..CallCtx::default() };
    assert_eq!(text(r.call(swipe(0.6), ctx).await), "Swiped (200,600) → (200,200), held 0.6 s first");
    assert_eq!(r.ops().await, ["held_swipe(200,600 -> 200,200, hold 0.6, 0.3)"]);
}

#[tokio::test]
async fn swipe_unlocks_first() {
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED, UNLOCKED]))).await;
    let ctx = CallCtx { watched: true, ..CallCtx::default() };
    let swiped = text(r.call(swipe(0.0), ctx).await);
    assert!(swiped.starts_with(&format!("Swiped (200,600) → (200,200){UNLOCK_NOTE}")), "{swiped}");
    assert_eq!(r.ops().await, ["key(224)", "shell(wm dismiss-keyguard)", "swipe(200,600 -> 200,200, 0.3)"]);
}

fn tap_element(text: &str) -> Request {
    Request::TapElement { text: text.into(), index: 0, max_age_ms: 0, scroll: None, selector: Default::default() }
}

/// Whether the answer said nothing was tapped
fn tapped_nothing(r: &Response) -> bool {
    match r {
        Response::Text { outcome, .. } => outcome.as_ref().is_some_and(|o| o.tapped_nothing),
        other => panic!("not a text: {other:?}"),
    }
}

#[tokio::test]
async fn tap_element_taps_the_match() {
    let screen = tree_of(SCREEN, &[("Button", "OK", (100.0, 300.0, 200.0, 40.0))]);
    let r = rig(device().with_surface(|s| s.with_trees([screen]))).await;
    let resp = call(&r, tap_element("OK")).await;
    assert!(!tapped_nothing(&resp));
    assert!(text(resp).starts_with("Tapped "));
    assert_eq!(r.ops().await, ["tap(200,320)"]);
}

#[tokio::test]
async fn tap_element_not_found_is_a_miss() {
    let screen = tree_of(SCREEN, &[("Button", "OK", (100.0, 300.0, 200.0, 40.0))]);
    let r = rig(device().with_surface(|s| s.with_trees([screen]))).await;
    let resp = call(&r, tap_element("Cancel")).await;
    assert!(tapped_nothing(&resp));
    assert!(text(resp).starts_with("Not found: no element contains \"Cancel\""));
    assert!(r.ops().await.is_empty());
    assert!(r.d.inner.lock().await.cache.before_action.is_none(), "nothing tapped: no screen before an action");
}

#[tokio::test]
async fn tap_element_with_a_passcode_sends_nothing() {
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED, LOCKED]))).await;
    let (message, failure) = error(call(&r, tap_element("OK")).await);
    assert_eq!((message.as_str(), failure), (PASSCODE, PREFLIGHT));
    assert_eq!(r.ops().await, WAKE_AND_DISMISS);
    assert_eq!(calls(&r, Method::Tree).await, 0);
}
