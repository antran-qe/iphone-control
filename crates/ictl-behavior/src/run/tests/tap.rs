//! `tap_element` and its scroll search (`ictl-daemon/src/tools/input/search.rs:171` at `46b36f6`)

use std::time::Duration;

use ictl_protocol::{Delivery, ElementSelector, FailureStage, ScrollSearch};
use ictl_ui::{ScreenSize, Selector, TapPoint, Tree};

use super::{SCREEN, en, find, labels, plain, rows, screen_with};
use crate::fake::{FakeSurface, Input, Method, tree_in};
use crate::run::tap::{swiped_with, target_at_rest};
use crate::run::{TapTarget, tap_element};
use crate::surface::{Caches, Failure, Swiped};
use crate::target::{TARGET_REST_GAP, TARGET_REST_MAX, target_place};

fn target<'a>(text: &'a str, selector: &'a ElementSelector) -> TapTarget<'a> {
    TapTarget { text, index: 0, max_age: Duration::ZERO, scroll: None, selector }
}

fn scrolling<'a>(text: &'a str, selector: &'a ElementSelector, max: u32) -> TapTarget<'a> {
    TapTarget { scroll: Some(ScrollSearch { down: true, max }), ..target(text, selector) }
}

/// The swipe of a downward scroll search on [`SCREEN`] (`search_stroke`, 1 s)
const SEARCH_SWIPE: Input = Input::Swipe { from: (200.0, 544.0), to: (200.0, 264.0), secs: 1.0 };

#[tokio::test(start_paused = true)]
async fn taps_center_of_visible_match() {
    let t = screen_with(true);
    let mut s = FakeSurface::new(SCREEN).with_trees([t.clone()]);
    let mut c = Caches::default();
    let sel = plain();
    let (msg, missed) = en(tap_element(&mut s, &mut c, target("OK", &sel), &mut || true)).await.unwrap();
    assert_eq!(msg, "Tapped Button \"OK\" @(60,620) 100x40");
    assert!(!missed);
    assert_eq!(s.taps(), [(60.0, 620.0)]);
    assert_eq!(s.attempts().len(), 1, "exactly one input");
    assert!(s.attempts()[0].failure.is_none());
    // the tree read right before tapping is the screen before the action (search.rs:260)
    let before = c.before_action.as_ref().expect("the screen before the tap is kept");
    assert_eq!(labels(before.tree.as_ref().unwrap()), labels(&t));
    assert!(c.seen.tree.is_none(), "what was seen became the screen before the action");
}

/// `true` is iOS's `missed`: nothing was tapped (dispatch.rs:820 sets `outcome.tapped_nothing` from it, and drops
/// `before_action` as there is nothing to compare the screen with)
#[tokio::test(start_paused = true)]
async fn covered_target_taps_nothing() {
    let t = rows(
        12,
        "Row",
        &[("Button", "Send", (10.0, 600.0, 100.0, 40.0)), ("Keyboard", "", (0.0, 500.0, 400.0, 300.0))],
    );
    let send = find(&t, "Send");
    let TapPoint::Covered { by } = t.tap_point(send) else { panic!("the keyboard covers it") };
    let mut s = FakeSurface::new(SCREEN).with_trees([t.clone()]);
    let sel = plain();
    let (msg, missed) =
        en(tap_element(&mut s, &mut Caches::default(), target("Send", &sel), &mut || true)).await.unwrap();
    assert_eq!(
        msg,
        format!(
            "Covered: {} is completely covered by “{by}”, not tapped; scroll to reveal it first, or tap by coordinates from a screenshot",
            send.describe()
        )
    );
    assert!(missed, "true = tapped nothing");
    assert!(s.attempts().is_empty(), "no input at all");
}

#[tokio::test(start_paused = true)]
async fn scrolls_to_find_then_taps() {
    let (a, b, found) =
        (rows(12, "A", &[]), rows(12, "B", &[]), rows(12, "C", &[("Button", "OK", (10.0, 600.0, 100.0, 40.0))]));
    // the first read; each swipe reads until two agree the list stopped; one more read checks the target is at rest
    let mut s = FakeSurface::new(SCREEN).with_trees([a, b.clone(), b, found.clone(), found.clone(), found.clone()]);
    let mut c = Caches::default();
    let sel = plain();
    let (msg, missed) = en(tap_element(&mut s, &mut c, scrolling("OK", &sel, 5), &mut || true)).await.unwrap();
    assert_eq!(msg, "Tapped Button \"OK\" @(60,620) 100x40 (found after 2 scrolls)");
    assert!(!missed);
    assert_eq!(s.inputs(), [SEARCH_SWIPE, SEARCH_SWIPE, Input::Tap((60.0, 620.0))]);
    assert_eq!(s.calls(Method::Tree), 6, "the read that saw the list stop is not read again");
    assert!(c.swiped_tree.is_none(), "the swiped read is used once");
    assert_eq!(labels(&c.elements.as_ref().unwrap().1), labels(&found));
}

/// Only an element containing the text was seen, and the search went past it: it swipes back to it and says so
#[tokio::test(start_paused = true)]
async fn search_swipes_back_to_a_partial_match() {
    let partial = rows(12, "A", &[("Button", "OK button", (10.0, 600.0, 100.0, 40.0))]);
    let past = rows(12, "B", &[]);
    let mut s =
        FakeSurface::new(SCREEN).with_trees([partial.clone(), past.clone(), past, partial.clone(), partial.clone()]);
    let sel = plain();
    let (msg, missed) =
        en(tap_element(&mut s, &mut Caches::default(), scrolling("OK", &sel, 1), &mut || true)).await.unwrap();
    assert_eq!(
        msg,
        "Tapped Button \"OK button\" @(60,620) 100x40 (scrolled 1 times without an exact match, then 1 back) (no exact match, tapped one that contains it)"
    );
    assert!(!missed);
    let up = Input::Swipe { from: (200.0, 264.0), to: (200.0, 544.0), secs: 1.0 };
    assert_eq!(s.inputs(), [SEARCH_SWIPE, up, Input::Tap((60.0, 620.0))]);
}

/// A target a search found still moving (a list easing out) is read again until it stays put, and tapped there
#[tokio::test(start_paused = true)]
async fn scroll_found_target_is_tapped_where_it_came_to_rest() {
    let a = rows(12, "A", &[]);
    let at = |y: f64| rows(12, "C", &[("Button", "OK", (10.0, y, 100.0, 40.0))]);
    let mut s = FakeSurface::new(SCREEN).with_trees([a, at(600.0), at(600.0), at(580.0), at(580.0)]);
    let sel = plain();
    let (msg, _) =
        en(tap_element(&mut s, &mut Caches::default(), scrolling("OK", &sel, 5), &mut || true)).await.unwrap();
    assert_eq!(msg, "Tapped Button \"OK\" @(60,600) 100x40 (found after 1 scrolls)");
    assert_eq!(s.inputs(), [SEARCH_SWIPE, Input::Tap((60.0, 600.0))]);
    assert_eq!(s.calls(Method::Tree), 5, "two reads after the swipe, then two until it stayed put");
}

/// A swiped read not confirmed still (a screen with few elements) is not the screen now: it is read again
#[tokio::test(start_paused = true)]
async fn unconfirmed_swiped_read_is_read_again() {
    let a = rows(3, "A", &[]);
    let found = rows(3, "C", &[("Button", "OK", (10.0, 600.0, 100.0, 40.0))]);
    let mut s = FakeSurface::new(SCREEN).with_trees([a, found.clone()]);
    let sel = plain();
    let (msg, _) =
        en(tap_element(&mut s, &mut Caches::default(), scrolling("OK", &sel, 5), &mut || true)).await.unwrap();
    assert_eq!(msg, "Tapped Button \"OK\" @(60,620) 100x40 (found after 1 scrolls)");
    // first read, the one read after the swipe, read again, then the target-at-rest check
    assert_eq!(s.calls(Method::Tree), 4);
}

/// Hazard from the C11 review: cache ages are `std::time::Instant`, which a paused clock doesn't move, so the old
/// read is built with an old instant
#[test]
fn swiped_read_is_used_only_fresh_and_still() {
    let a = rows(12, "A", &[]);
    let old = std::time::Instant::now().checked_sub(Duration::from_secs(2)).unwrap();
    assert!(old.elapsed() > crate::run::SWIPED_TREE_FRESH);
    let mut c = Caches { swiped_tree: Some(Swiped { at: old, read: a.clone(), still: true }), ..Caches::default() };
    assert!(swiped_with(&mut c).is_none(), "older than SWIPED_TREE_FRESH");
    assert!(c.swiped_tree.is_none(), "taken even when not used");

    c.swiped_tree = Some(Swiped::now(a.clone(), false));
    assert!(swiped_with(&mut c).is_none(), "not confirmed still");

    c.swiped_tree = Some(Swiped::now(a.clone(), true));
    assert_eq!(labels(&swiped_with(&mut c).unwrap()), labels(&a));
    assert!(c.swiped_tree.is_none());
}

/// Each search swipe replaces the swiped read, even with none (its read failed): an earlier one, however fresh and
/// still, is never taken for the screen after it (gesture.rs:342)
#[tokio::test(start_paused = true)]
async fn earlier_swiped_read_is_not_the_screen_after_a_swipe() {
    let a = rows(3, "A", &[]);
    let found = rows(3, "C", &[("Button", "OK", (10.0, 600.0, 100.0, 40.0))]);
    let earlier = rows(12, "Earlier", &[("Button", "OK", (10.0, 300.0, 100.0, 40.0))]);
    // the read after the swipe fails: the swipe leaves no read, so the screen is read again
    let mut s = FakeSurface::new(SCREEN).with_trees([a, found.clone()]).fail_on(Method::Tree, 2, Failure::msg("slow"));
    let mut c = Caches { swiped_tree: Some(Swiped::now(earlier, true)), ..Caches::default() };
    let sel = plain();
    let (msg, _) = en(tap_element(&mut s, &mut c, scrolling("OK", &sel, 5), &mut || true)).await.unwrap();
    assert_eq!(msg, "Tapped Button \"OK\" @(60,620) 100x40 (found after 1 scrolls)");
    assert_eq!(s.taps(), [(60.0, 620.0)], "tapped where the fresh read has it, not the stale one");
}

#[tokio::test(start_paused = true)]
async fn sent_tap_failure_is_not_retried() {
    for (delivery, stage) in [
        (Delivery::Sent, FailureStage::Reply),
        (Delivery::Unknown, FailureStage::Send),
        (Delivery::NotSent, FailureStage::Connect),
    ] {
        let failure = Failure::action(delivery, stage, "no reply from the agent");
        let mut s = FakeSurface::new(SCREEN).with_trees([screen_with(true)]).fail_on(Method::Tap, 1, failure.clone());
        let sel = plain();
        let err = tap_element(&mut s, &mut Caches::default(), target("OK", &sel), &mut || true).await.unwrap_err();
        assert_eq!(err, failure, "returned unchanged");
        assert_eq!(err.action.unwrap().delivery, delivery);
        assert_eq!(s.calls(Method::Tap), 1, "{delivery:?}: exactly one tap");
        assert_eq!(s.taps(), [(60.0, 620.0)]);
        assert_eq!(s.inputs().len(), 1, "nothing else was sent either");
    }
}

/// A failed search swipe ends the search: not swiped again, nothing tapped, the swipe's delivery kept
#[tokio::test(start_paused = true)]
async fn failed_search_swipe_keeps_its_delivery() {
    let mut s = FakeSurface::new(SCREEN).with_trees([screen_with(false)]).fail_on(
        Method::Swipe,
        1,
        Failure::action(Delivery::Sent, FailureStage::Reply, "timed out"),
    );
    let sel = plain();
    let err =
        en(tap_element(&mut s, &mut Caches::default(), scrolling("OK", &sel, 5), &mut || true)).await.unwrap_err();
    assert_eq!(
        err,
        Failure::action(
            Delivery::Sent,
            FailureStage::Reply,
            "Scroll search failed after 0 completed swipes; the target was not tapped. Inspect the screen: timed out"
        )
    );
    assert_eq!(s.inputs(), [SEARCH_SWIPE]);
}

#[tokio::test(start_paused = true)]
async fn index_out_of_range_message_matches_ios() {
    let t =
        rows(12, "Row", &[("Button", "OK", (10.0, 600.0, 100.0, 40.0)), ("Button", "OK", (200.0, 600.0, 100.0, 40.0))]);
    let sel = plain();
    let mut s = FakeSurface::new(SCREEN).with_trees([t.clone()]);
    let out = TapTarget { index: 2, ..target("OK", &sel) };
    let (msg, missed) = en(tap_element(&mut s, &mut Caches::default(), out, &mut || true)).await.unwrap();
    assert_eq!(
        msg,
        "Only matched 2 (index out of range):\nButton \"OK\" @(60,620) 100x40\nButton \"OK\" @(250,620) 100x40"
    );
    assert!(missed);
    assert!(s.attempts().is_empty());

    let mut s = FakeSurface::new(SCREEN).with_trees([t]);
    let second = TapTarget { index: 1, ..target("OK", &sel) };
    let (msg, missed) = en(tap_element(&mut s, &mut Caches::default(), second, &mut || true)).await.unwrap();
    assert_eq!(msg, "Tapped Button \"OK\" @(250,620) 100x40 (2 matches, tapped number 1)");
    assert!(!missed);
    assert_eq!(s.taps(), [(250.0, 620.0)]);
}

#[tokio::test(start_paused = true)]
async fn not_found_says_how_to_look_further() {
    let sel = plain();
    let mut s = FakeSurface::new(SCREEN).with_trees([screen_with(false)]);
    let (msg, missed) =
        en(tap_element(&mut s, &mut Caches::default(), target("OK", &sel), &mut || true)).await.unwrap();
    assert_eq!(
        msg,
        "Not found: no element contains \"OK\"; look at the screen with iphone_list_elements or a screenshot first; it may be off screen: pass scroll to look further"
    );
    assert!(missed);

    // searched to the end: says how far, no hint
    let mut s = FakeSurface::new(SCREEN).with_trees([screen_with(false)]);
    let (msg, missed) =
        en(tap_element(&mut s, &mut Caches::default(), scrolling("OK", &sel, 5), &mut || true)).await.unwrap();
    assert_eq!(
        msg,
        "Not found: no element contains \"OK\" (scrolled 1 times, reached the end); look at the screen with iphone_list_elements or a screenshot first"
    );
    assert!(missed);
    assert_eq!(s.inputs(), [SEARCH_SWIPE]);
}

#[tokio::test(start_paused = true)]
async fn interrupted_before_tapping_taps_nothing() {
    let sel = plain();
    let mut s = FakeSurface::new(SCREEN).with_trees([screen_with(true)]);
    let err = en(tap_element(&mut s, &mut Caches::default(), target("OK", &sel), &mut || false)).await.unwrap_err();
    assert_eq!(
        err,
        Failure::preflight(
            "Interrupted before tapping (the task was paused or taken over, or the caller went away) after 0 swipes; nothing was tapped. Look at the screen first"
        )
    );
    assert!(s.attempts().is_empty());

    // paused during a search: no more swiping
    let mut s = FakeSurface::new(SCREEN).with_trees([screen_with(false)]);
    let err =
        en(tap_element(&mut s, &mut Caches::default(), scrolling("OK", &sel, 5), &mut || false)).await.unwrap_err();
    assert_eq!(err.action.unwrap().delivery, Delivery::NotSent);
    assert!(s.attempts().is_empty());
}

/// A cached tree read in portrait, a surface now in landscape: refused before any input (search.rs:436)
#[tokio::test(start_paused = true)]
async fn cached_tree_in_another_orientation_is_not_tapped() {
    let landscape = ScreenSize { width: SCREEN.height, height: SCREEN.width };
    let mut s = FakeSurface::new(landscape);
    let mut c = Caches { elements: Some((std::time::Instant::now(), screen_with(true))), ..Caches::default() };
    let sel = plain();
    let cached = TapTarget { max_age: Duration::from_secs(5), ..target("OK", &sel) };
    let (msg, missed) = en(tap_element(&mut s, &mut c, cached, &mut || true)).await.unwrap();
    assert_eq!(
        msg,
        "The screen orientation changed before tapping, not tapped; read the screen or take a screenshot and try again"
    );
    assert!(missed);
    assert!(s.attempts().is_empty());
    assert_eq!(s.calls(Method::Tree), 0, "the cached tree was used");
    assert!(c.elements.is_none(), "the cached tree is dropped");

    // a fresh read is not checked against the screen again
    let mut s = FakeSurface::new(SCREEN).with_trees([screen_with(true)]);
    en(tap_element(&mut s, &mut Caches::default(), target("OK", &sel), &mut || true)).await.unwrap();
    assert_eq!(s.calls(Method::Screen), 0);
}

// ---- the foreground check of a tap from a cached tree (search.rs:463, ruling R21) ----

/// A cached tree read in app `app` with a button "OK" at (10, 600) 100x40, and the target that uses it
fn cached_in(app: &str) -> Caches {
    let t = tree_in(app, SCREEN, &[("Button", "OK", (10.0, 600.0, 100.0, 40.0))]);
    Caches { elements: Some((std::time::Instant::now(), t)), ..Caches::default() }
}

fn from_cache(selector: &ElementSelector) -> TapTarget<'_> {
    TapTarget { max_age: Duration::from_secs(5), ..target("OK", selector) }
}

#[tokio::test(start_paused = true)]
async fn cached_tree_of_another_app_is_not_tapped() {
    let sel = plain();
    let mut s = FakeSurface::new(SCREEN).with_foregrounds([Some("b")]);
    let mut c = cached_in("a");
    let (msg, missed) = en(tap_element(&mut s, &mut c, from_cache(&sel), &mut || true)).await.unwrap();
    assert_eq!(
        msg,
        "The foreground app changed before tapping, not tapped; take a screenshot or list elements to inspect the new screen"
    );
    assert!(missed, "true = tapped nothing");
    assert!(s.attempts().is_empty(), "no input at all");
    assert_eq!((s.calls(Method::Tree), s.calls(Method::Foreground)), (0, 1));
    assert!(c.elements.is_none(), "the cached tree is dropped");
}

#[tokio::test(start_paused = true)]
async fn cached_tree_of_the_same_app_is_tapped() {
    let sel = plain();
    let mut s = FakeSurface::new(SCREEN).with_foregrounds([Some("a")]);
    let (msg, missed) = en(tap_element(&mut s, &mut cached_in("a"), from_cache(&sel), &mut || true)).await.unwrap();
    assert_eq!(msg, "Tapped Button \"OK\" @(60,620) 100x40");
    assert!(!missed);
    assert_eq!(s.taps(), [(60.0, 620.0)]);
    assert_eq!(s.calls(Method::Foreground), 1);
}

/// As iOS skips a failed or empty `active_app`: an unknown foreground is no reason to refuse
#[tokio::test(start_paused = true)]
async fn unknown_foreground_does_not_refuse_a_cached_tap() {
    let sel = plain();
    for mut s in [
        FakeSurface::new(SCREEN),
        FakeSurface::new(SCREEN).with_foregrounds([Some("")]),
        FakeSurface::new(SCREEN).fail_on(Method::Foreground, 1, Failure::msg("dumpsys failed")),
    ] {
        let (_, missed) = tap_element(&mut s, &mut cached_in("a"), from_cache(&sel), &mut || true).await.unwrap();
        assert!(!missed);
        assert_eq!(s.taps(), [(60.0, 620.0)]);
        assert_eq!(s.calls(Method::Foreground), 1);
    }
}

/// Asked only for a cached tree that names its app (`tree.app_bundle.is_some()`), and never for a fresh read
#[tokio::test(start_paused = true)]
async fn foreground_is_asked_only_for_a_cached_tree_naming_its_app() {
    let sel = plain();
    let mut s = FakeSurface::new(SCREEN).with_foregrounds([Some("b")]);
    let mut c = Caches { elements: Some((std::time::Instant::now(), screen_with(true))), ..Caches::default() };
    let (_, missed) = tap_element(&mut s, &mut c, from_cache(&sel), &mut || true).await.unwrap();
    assert!(!missed);
    assert_eq!(s.calls(Method::Foreground), 0, "the tree names no app");

    let fresh = tree_in("a", SCREEN, &[("Button", "OK", (10.0, 600.0, 100.0, 40.0))]);
    let mut s = FakeSurface::new(SCREEN).with_trees([fresh]).with_foregrounds([Some("b")]);
    let (_, missed) = tap_element(&mut s, &mut Caches::default(), target("OK", &sel), &mut || true).await.unwrap();
    assert!(!missed);
    assert_eq!(s.taps(), [(60.0, 620.0)]);
    assert_eq!(s.calls(Method::Foreground), 0, "a fresh read is not checked");
}

// ---- the private rest loop pinned to the copied `target::target_at_rest` ----

/// 12 rows and "OK" centred at y + 20
fn ok_at(y: f64) -> Tree {
    rows(12, "C", &[("Button", "OK", (10.0, y, 100.0, 40.0))])
}

/// What a rest loop returned: where "OK" ended up, the labels, and how many reads it took
type Rested = (Option<((i64, i64), (i64, i64))>, Vec<String>, usize);

/// Run the copy and the private loop over the same script (`make` builds a fresh surface for each)
async fn both_rest_loops(first: Tree, make: impl Fn() -> FakeSurface) -> (Rested, Rested) {
    let sel = Selector::text("OK");
    let mut s = make();
    let mut c = Caches::default();
    let pace = (TARGET_REST_GAP, TARGET_REST_MAX);
    let copy = crate::target::target_at_rest(first.clone(), (sel, 0), pace, async || {
        crate::run::tree(&mut s, &mut c, Duration::ZERO).await.ok()
    })
    .await;
    let copy = (target_place(&copy, sel, 0), labels(&copy), s.calls(Method::Tree));
    let mut s = make();
    let ours = target_at_rest(&mut s, &mut Caches::default(), first, sel, 0).await;
    let ours = (target_place(&ours, sel, 0), labels(&ours), s.calls(Method::Tree));
    (copy, ours)
}

#[tokio::test(start_paused = true)]
async fn rest_loop_matches_the_copy() {
    // comes to rest: moved once, then read at the same place
    let (copy, ours) =
        both_rest_loops(ok_at(600.0), || FakeSurface::new(SCREEN).with_trees([ok_at(580.0), ok_at(580.0)])).await;
    assert_eq!(copy, ours);
    assert_eq!(ours, (Some(((60, 600), (100, 40))), labels(&ok_at(580.0)), 2));

    // the target vanishes: the read without it is returned
    let gone = rows(12, "D", &[]);
    let (copy, ours) =
        both_rest_loops(ok_at(600.0), || FakeSurface::new(SCREEN).with_trees([ok_at(580.0), gone.clone()])).await;
    assert_eq!(copy, ours);
    assert_eq!(ours, (None, labels(&gone), 2));

    // a read fails: the last good one is returned
    let (copy, ours) = both_rest_loops(ok_at(600.0), || {
        FakeSurface::new(SCREEN).with_trees([ok_at(580.0)]).fail_on(Method::Tree, 2, Failure::msg("slow"))
    })
    .await;
    assert_eq!(copy, ours);
    assert_eq!(ours, (Some(((60, 600), (100, 40))), labels(&ok_at(580.0)), 2));

    // no target to begin with: nothing read
    let (copy, ours) = both_rest_loops(gone.clone(), || FakeSurface::new(SCREEN).with_trees([ok_at(580.0)])).await;
    assert_eq!(copy, ours);
    assert_eq!(ours, (None, labels(&gone), 0));
}

/// The cap (`TARGET_REST_MAX`, 2 s, one read every 250 ms), which the copy's `std::time::Instant` never reaches on a
/// paused clock: a target that never stops is read 8 times, and the last read is returned
#[tokio::test(start_paused = true)]
async fn rest_loop_gives_up_after_target_rest_max() {
    let moving: Vec<Tree> = (1..=20).map(|i| ok_at(600.0 - 10.0 * f64::from(i))).collect();
    let mut s = FakeSurface::new(SCREEN).with_trees(moving);
    let sel = Selector::text("OK");
    let t0 = tokio::time::Instant::now();
    let rested = target_at_rest(&mut s, &mut Caches::default(), ok_at(600.0), sel, 0).await;
    assert_eq!(s.calls(Method::Tree), 8);
    assert_eq!(target_place(&rested, sel, 0), Some(((60, 540), (100, 40))), "the 8th read");
    assert_eq!(t0.elapsed(), TARGET_REST_MAX);
}

// ---- the swipe back to a partial match ----

/// A swipe back that fails ends the search like a forward one: its delivery kept, not swiped again, nothing tapped
#[tokio::test(start_paused = true)]
async fn failed_swipe_back_keeps_its_delivery() {
    let partial = rows(12, "A", &[("Button", "OK button", (10.0, 600.0, 100.0, 40.0))]);
    let past = rows(12, "B", &[]);
    let mut s = FakeSurface::new(SCREEN).with_trees([partial, past.clone(), past]).fail_on(
        Method::Swipe,
        2,
        Failure::action(Delivery::Sent, FailureStage::Reply, "timed out"),
    );
    let sel = plain();
    let err =
        en(tap_element(&mut s, &mut Caches::default(), scrolling("OK", &sel, 1), &mut || true)).await.unwrap_err();
    assert_eq!(
        err,
        Failure::action(
            Delivery::Sent,
            FailureStage::Reply,
            "Scroll search failed after 1 completed swipes; the target was not tapped. Inspect the screen: timed out"
        )
    );
    let up = Input::Swipe { from: (200.0, 264.0), to: (200.0, 544.0), secs: 1.0 };
    assert_eq!(s.inputs(), [SEARCH_SWIPE, up]);
}

#[tokio::test(start_paused = true)]
async fn interrupted_before_swiping_back_taps_nothing() {
    let partial = rows(12, "A", &[("Button", "OK button", (10.0, 600.0, 100.0, 40.0))]);
    let past = rows(12, "B", &[]);
    let mut s = FakeSurface::new(SCREEN).with_trees([partial, past.clone(), past]);
    let sel = plain();
    // goes on for the first swipe, then is paused
    let mut asked = 0;
    let mut once = move || {
        asked += 1;
        asked == 1
    };
    let err = en(tap_element(&mut s, &mut Caches::default(), scrolling("OK", &sel, 1), &mut once)).await.unwrap_err();
    assert_eq!(
        err,
        Failure::preflight(
            "Interrupted before tapping (the task was paused or taken over, or the caller went away) after 1 swipes; nothing was tapped. Look at the screen first"
        )
    );
    assert_eq!(s.inputs(), [SEARCH_SWIPE]);
}
