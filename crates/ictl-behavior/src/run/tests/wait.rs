//! `wait_for` (`ictl-daemon/src/tools/observe.rs:362` at `46b36f6`)

use std::time::Duration;

use ictl_l10n::{Lang, with_lang};
use ictl_protocol::ElementSelector;
use ictl_ui::Tree;

use super::{SCREEN, en, find, plain, screen_with};
use crate::fake::{FakeSurface, Method};
use crate::run::wait_for;
use crate::surface::{Failure, LockCheck};
use crate::wait::{Waited, wait_locked, wait_timeout};

#[tokio::test(start_paused = true)]
async fn wait_appears_after_two_reads() {
    let shown = screen_with(true);
    let mut s = FakeSurface::new(SCREEN).with_trees([screen_with(false), shown.clone()]);
    let msg = en(wait_for(&mut s, "OK", &plain(), Duration::from_secs(5), false, &mut || true)).await.unwrap();
    // one read every 300 ms: the second is 0.3 s in
    assert_eq!(msg, format!("Appeared: {} (0.3 s)", find(&shown, "OK").describe()));
    assert_eq!(msg, "Appeared: Button \"OK\" @(60,620) 100x40 (0.3 s)");
    assert_eq!(s.calls(Method::Tree), 2);
    assert_eq!(s.calls(Method::LockState), 0, "the lock state is asked only when the text would count as gone");
}

#[tokio::test(start_paused = true)]
async fn wait_timeout_says_why() {
    let second = Duration::from_secs(1);
    let wait = async |trees: Vec<Tree>, text: &str, sel: &ElementSelector, disappeared: bool| {
        let mut s = FakeSurface::new(SCREEN).with_trees(trees);
        en(wait_for(&mut s, text, sel, second, disappeared, &mut || true)).await.unwrap_err()
    };
    let timeout = |text: &str, composite: bool, why: Waited| {
        Failure::msg(with_lang(Lang::En, || wait_timeout(text, composite, second, why)))
    };

    let err = wait(vec![screen_with(false)], "OK", &plain(), false).await;
    assert_eq!(err, timeout("OK", false, Waited::NotAppeared));
    assert_eq!(
        err.message,
        "No element containing \"OK\" appeared within 1 s; take a screenshot to look at the screen"
    );

    let button = ElementSelector { kind: Some("Button".into()), ..ElementSelector::default() };
    let err = wait(vec![screen_with(false)], "OK", &button, false).await;
    assert_eq!(err, timeout("\"OK\", kind=Button", true, Waited::NotAppeared));
    assert_eq!(
        err.message,
        "No element matching \"OK\", kind=Button appeared within 1 s; take a screenshot to look at the screen"
    );

    let err = wait(vec![screen_with(true)], "OK", &plain(), true).await;
    assert_eq!(err, timeout("OK", false, Waited::Present));
    assert_eq!(err.message, "\"OK\" did not disappear within 1.0 s; take a screenshot");

    // nothing read: can't tell it is gone
    let err = wait(vec![Tree::default()], "OK", &plain(), true).await;
    assert_eq!(err, timeout("OK", false, Waited::Unread));
    assert_eq!(
        err.message,
        "Couldn't confirm within 1.0 s that \"OK\" disappeared: the screen wasn't read, or not in full (too many elements, a slow read); take a screenshot"
    );
}

#[tokio::test(start_paused = true)]
async fn wait_disappear_on_locked_screen_is_refused() {
    let locked = LockCheck { locked: true, uncertain: false };
    let mut s = FakeSurface::new(SCREEN).with_trees([screen_with(false)]).with_locks([locked]);
    let err = en(wait_for(&mut s, "OK", &plain(), Duration::from_secs(5), true, &mut || true)).await.unwrap_err();
    assert_eq!(err, Failure::msg(with_lang(Lang::En, wait_locked)));
    assert_eq!(
        err.message,
        "The phone locked while waiting, so disappearance can't be confirmed; wait again once it is unlocked"
    );
    assert_eq!((s.calls(Method::Tree), s.calls(Method::LockState)), (1, 1));
}

/// Gone counts only when the phone is known to be unlocked: an uncertain answer or a failed check is
/// `Waited::Covered`, and asked again on the next read
#[tokio::test(start_paused = true)]
async fn wait_disappear_needs_a_certain_unlocked_phone() {
    let unlocked = LockCheck::default();
    let unsure = LockCheck { locked: false, uncertain: true };
    let covered = "Couldn't confirm within 1.0 s that \"OK\" disappeared: notification center, control center or the lock screen is over the screen, or the lock state couldn't be found out; take a screenshot";
    assert_eq!(covered, with_lang(Lang::En, || wait_timeout("OK", false, Duration::from_secs(1), Waited::Covered)));

    let mut s = FakeSurface::new(SCREEN).with_trees([screen_with(false)]).with_locks([unlocked]);
    let msg = en(wait_for(&mut s, "OK", &plain(), Duration::from_secs(1), true, &mut || true)).await.unwrap();
    assert_eq!(msg, "Disappeared: \"OK\" (0.0 s)");

    let mut s = FakeSurface::new(SCREEN).with_trees([screen_with(false)]).with_locks([unsure]);
    let err = en(wait_for(&mut s, "OK", &plain(), Duration::from_secs(1), true, &mut || true)).await.unwrap_err();
    assert_eq!(err, Failure::msg(covered));

    let mut s = FakeSurface::new(SCREEN).with_trees([screen_with(false)]).fail_from(
        Method::LockState,
        1,
        Failure::msg("dumpsys failed"),
    );
    let err = en(wait_for(&mut s, "OK", &plain(), Duration::from_secs(1), true, &mut || true)).await.unwrap_err();
    assert_eq!(err, Failure::msg(covered));

    // unsure at first, then known unlocked on the next read
    let mut s = FakeSurface::new(SCREEN).with_trees([screen_with(false)]).with_locks([unsure, unlocked]);
    let msg = en(wait_for(&mut s, "OK", &plain(), Duration::from_secs(1), true, &mut || true)).await.unwrap();
    assert_eq!(msg, "Disappeared: \"OK\" (0.3 s)");
    assert_eq!(s.calls(Method::LockState), 2);
}

#[tokio::test(start_paused = true)]
async fn wait_interrupted_when_paused() {
    let mut s = FakeSurface::new(SCREEN).with_trees([screen_with(false)]);
    let err = en(wait_for(&mut s, "OK", &plain(), Duration::from_secs(5), false, &mut || false)).await.unwrap_err();
    assert_eq!(
        err,
        Failure::msg(
            "Waiting for \"OK\" was interrupted (the task was paused or taken over, or the caller went away) after 0.0 s"
        )
    );
    assert_eq!(s.calls(Method::Tree), 1);
}

#[tokio::test(start_paused = true)]
async fn wait_read_failure_fails_the_wait() {
    let mut s = FakeSurface::new(SCREEN).fail_on(Method::Tree, 1, Failure::msg("agent gone"));
    let err = wait_for(&mut s, "OK", &plain(), Duration::from_secs(5), false, &mut || true).await.unwrap_err();
    assert_eq!(err, Failure::msg("agent gone"));
}
