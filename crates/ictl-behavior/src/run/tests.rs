//! The ported loops over [`FakeSurface`], on a paused clock. English wording is copied verbatim from the iOS
//! daemon (`ictl-daemon/src/tools/observe.rs` and `input/search.rs` at `46b36f6`) or built with the copied
//! functions in English.

use std::future::Future;
use std::time::Duration;

use ictl_l10n::{Lang, with_lang};
use ictl_protocol::{Data, Delivery, ElementSelector, FailureStage, ScrollSearch};
use ictl_ui::{ScreenSize, TapPoint, Tree};

use super::tap::swiped_with;
use super::{SHOT_VIA, TapTarget, list_elements, settle, tap_element, tree, wait_for};
use crate::fake::{FakeSurface, Input, Method, Row, tree_of};
use crate::notes::{alert_note, element_data, incomplete_note, no_elements_text};
use crate::settle::{Change, Seen, change_text};
use crate::surface::{Caches, Failure, LockCheck, Surface, Swiped};
use crate::wait::{Waited, wait_locked, wait_timeout};

const SCREEN: ScreenSize = ScreenSize { width: 400.0, height: 800.0 };

/// Run a loop as a request in English
async fn en<F: Future>(f: F) -> F::Output {
    ictl_l10n::scope(Lang::En, f).await
}

/// `n` text rows labelled `"{prefix} {i}"`, 20 dp apart from y = 100, then `extra`
fn rows(n: usize, prefix: &str, extra: &[Row<'_>]) -> Tree {
    let labels: Vec<String> = (0..n).map(|i| format!("{prefix} {i}")).collect();
    let mut all: Vec<Row<'_>> = labels
        .iter()
        .enumerate()
        .map(|(i, l)| ("StaticText", l.as_str(), (20.0, 100.0 + 20.0 * i as f64, 200.0, 18.0)))
        .collect();
    all.extend_from_slice(extra);
    tree_of(SCREEN, &all)
}

fn labels(t: &Tree) -> Vec<String> {
    t.elements.iter().map(|e| e.label.clone()).collect()
}

/// A one-color PNG at thumbnail size
fn png(gray: u8) -> Vec<u8> {
    ictl_imaging::solid_png_for_test(ictl_imaging::THUMB_W, ictl_imaging::THUMB_H, [gray, gray, gray, 255])
}

/// PNGs that never repeat the previous one
fn flicker(n: usize) -> Vec<Vec<u8>> {
    (0..n).map(|i| png(if i % 2 == 0 { 0 } else { 255 })).collect()
}

fn seen_tree(t: &Tree) -> Seen {
    let mut s = Seen::default();
    s.saw_tree(t);
    s
}

#[tokio::test(start_paused = true)]
async fn two_equal_reads_settle() {
    let a = rows(12, "Row", &[]);
    let mut s = FakeSurface::new(SCREEN).with_trees([a.clone(), a.clone()]);
    let mut c = Caches::default();
    let msg = en(settle(&mut s, &mut c, Duration::from_secs(3))).await.unwrap();
    // observe.rs:640, 30 ms after the first read on the paused clock
    assert_eq!(msg, "Screen settled (0.0 s)");
    assert_eq!(s.calls(Method::Tree), 2);
    assert_eq!(s.calls(Method::Screenshot), 0, "a full middle needs no picture");
    // the settled tree is what the next list_elements reuses, and what the next action compares against
    let (_, cached) = c.elements.as_ref().expect("settle caches the tree");
    assert_eq!(labels(cached), labels(&a));
    assert_eq!(labels(c.seen.tree.as_ref().expect("settle records what was seen")), labels(&a));
}

#[tokio::test(start_paused = true)]
async fn few_elements_fall_back_to_pictures() {
    let mut s = FakeSurface::new(SCREEN).with_trees([rows(3, "Row", &[])]).with_pngs([png(200), png(200)]);
    let mut c = Caches::default();
    let msg = en(settle(&mut s, &mut c, Duration::from_secs(3))).await.unwrap();
    // observe.rs:291, second picture 150 ms after the first
    assert_eq!(msg, "Picture still (0.1 s)");
    assert!(msg.contains("Picture still"));
    assert_eq!(s.calls(Method::Tree), 1, "one read shows there are too few elements");
    assert_eq!(s.calls(Method::Screenshot), 2);
    let shot = c.screenshot.as_ref().expect("the last picture is kept for then=screenshot");
    assert_eq!((shot.via, shot.png_len), (SHOT_VIA, png(200).len()));
    assert_eq!(c.seen.thumb.as_deref(), Some(&shot.thumb[..]), "the last picture is what was seen");
    assert!(c.elements.is_none(), "the picture path leaves the tree cache alone, as on iOS");
}

#[tokio::test(start_paused = true)]
async fn moving_picture_times_out() {
    let mut s = FakeSurface::new(SCREEN).with_trees([rows(3, "Row", &[])]).with_pngs(flicker(40));
    let mut c = Caches::default();
    let msg = en(settle(&mut s, &mut c, Duration::from_secs(1))).await.unwrap();
    assert_eq!(msg, "The picture kept moving for 1.0 s, returning the last state");
    assert!(s.calls(Method::Screenshot) > 2);
}

#[tokio::test(start_paused = true)]
async fn alert_note_is_appended() {
    let t = rows(12, "Row", &[("Alert", "Allow access?", (50.0, 500.0, 300.0, 150.0))]);
    let note = with_lang(Lang::En, || alert_note(&t));
    assert!(note.contains("Allow access?"), "{note}");
    let mut s = FakeSurface::new(SCREEN).with_trees([t.clone(), t.clone()]);
    let msg = en(settle(&mut s, &mut Caches::default(), Duration::from_secs(3))).await.unwrap();
    assert!(msg.starts_with("Screen settled ("), "{msg}");
    assert!(msg.ends_with(&note), "{msg}");

    // also on the picture path, from the single read
    let few = rows(2, "Row", &[("Alert", "Allow access?", (50.0, 500.0, 300.0, 150.0))]);
    let mut s = FakeSurface::new(SCREEN).with_trees([few.clone()]).with_pngs([png(90)]);
    let msg = en(settle(&mut s, &mut Caches::default(), Duration::from_secs(3))).await.unwrap();
    assert!(msg.starts_with("Picture still (") && msg.ends_with(&note), "{msg}");
}

#[tokio::test(start_paused = true)]
async fn change_note_after_action() {
    let before = rows(12, "Before", &[]);
    let after = rows(12, "After", &[]);

    let mut c = Caches { before_action: Some(seen_tree(&before)), ..Caches::default() };
    let mut s = FakeSurface::new(SCREEN).with_trees([after.clone(), after.clone()]);
    let msg = en(settle(&mut s, &mut c, Duration::from_secs(3))).await.unwrap();
    let changed = with_lang(Lang::En, || change_text(Change::Changed));
    assert_eq!(changed, "; the screen changed since before the action");
    assert_eq!(msg, format!("Screen settled (0.0 s){changed}"));
    assert!(c.before_action.is_none(), "the screen before the action is compared once");

    let mut c = Caches { before_action: Some(seen_tree(&before)), ..Caches::default() };
    let mut s = FakeSurface::new(SCREEN).with_trees([before.clone(), before.clone()]);
    let msg = en(settle(&mut s, &mut c, Duration::from_secs(3))).await.unwrap();
    let same = with_lang(Lang::En, || change_text(Change::Same));
    assert!(same.starts_with("; but the screen is the same as before the action"), "{same}");
    assert!(msg.ends_with(&same), "{msg}");

    // only a picture before, and a screen judged by its picture: the pictures are compared
    let mut thumb_before = Seen::default();
    thumb_before.saw_thumb(ictl_imaging::thumbnail(&png(120)).unwrap());
    let mut c = Caches { before_action: Some(thumb_before), ..Caches::default() };
    let mut s = FakeSurface::new(SCREEN).with_trees([rows(3, "Row", &[])]).with_pngs([png(120)]);
    let msg = en(settle(&mut s, &mut c, Duration::from_secs(3))).await.unwrap();
    assert!(msg.starts_with("Picture still (") && msg.ends_with(&same), "{msg}");
}

/// A picture taken before the action and a tree read after it: change_note takes one more picture to compare
#[tokio::test(start_paused = true)]
async fn change_note_takes_a_picture_when_only_one_was_seen_before() {
    let mut thumb_before = Seen::default();
    thumb_before.saw_thumb(ictl_imaging::thumbnail(&png(10)).unwrap());
    let mut c = Caches { before_action: Some(thumb_before), ..Caches::default() };
    let t = rows(12, "Row", &[]);
    let mut s = FakeSurface::new(SCREEN).with_trees([t.clone(), t]).with_pngs([png(250)]);
    let msg = en(settle(&mut s, &mut c, Duration::from_secs(3))).await.unwrap();
    assert_eq!(msg, "Screen settled (0.0 s); the screen changed since before the action");
    assert_eq!(s.calls(Method::Screenshot), 1);
    assert!(c.screenshot.is_some(), "that picture is kept for then=screenshot");
}

#[tokio::test(start_paused = true)]
async fn changing_screen_times_out() {
    let trees: Vec<Tree> = (0..60)
        .map(|i| {
            rows(12, "Row", &[("StaticText", if i % 2 == 0 { "tick" } else { "tock" }, (20.0, 700.0, 100.0, 18.0))])
        })
        .collect();
    let mut s = FakeSurface::new(SCREEN).with_trees(trees);
    let mut c = Caches::default();
    let msg = en(settle(&mut s, &mut c, Duration::from_secs(1))).await.unwrap();
    assert_eq!(msg, "The screen kept changing for 1.0 s (perhaps an animation), returning the last state");
    assert!(c.elements.is_some(), "the last read is still cached");
}

/// Android never reports a spinner (ProgressBar maps to Other), but another surface may (ruling R16)
#[tokio::test(start_paused = true)]
async fn loading_screen_times_out_with_spinner_text() {
    let mut t = rows(12, "Row", &[]);
    t.loading = true;
    let mut s = FakeSurface::new(SCREEN).with_trees([t]);
    let msg = en(settle(&mut s, &mut Caches::default(), Duration::from_secs(1))).await.unwrap();
    assert_eq!(
        msg,
        "The page kept loading for 1.0 s (spinner shown), returning the last state; to wait for the result use iphone_wait_for"
    );
}

#[tokio::test(start_paused = true)]
async fn empty_middle_still_moving_gets_motion_note() {
    let mut edge: Vec<(String, (f64, f64, f64, f64))> =
        (0..6).map(|i| (format!("Top {i}"), (20.0, 20.0 + 25.0 * i as f64, 200.0, 18.0))).collect();
    edge.extend((0..6).map(|i| (format!("Bottom {i}"), (20.0, 690.0 + 18.0 * i as f64, 200.0, 16.0))));
    let edge: Vec<Row<'_>> = edge.iter().map(|(l, f)| ("StaticText", l.as_str(), *f)).collect();
    let t = tree_of(SCREEN, &edge);
    assert_eq!(t.elements.len(), 12);
    assert!(crate::notes::middle_is_empty(&t, SCREEN.height));

    let mut s = FakeSurface::new(SCREEN).with_trees([t.clone(), t.clone()]).with_pngs([png(230), png(200)]);
    let mut c = Caches::default();
    let msg = en(settle(&mut s, &mut c, Duration::from_secs(3))).await.unwrap();
    assert_eq!(
        msg,
        "Screen settled (0.0 s); but the middle of the screen is empty and something is still moving (perhaps still loading); to wait for a result use iphone_wait_for or take a screenshot later"
    );
    assert!(c.screenshot.is_none(), "a frame caught mid-loading is never kept");

    // still pictures: nothing to add
    let mut s = FakeSurface::new(SCREEN).with_trees([t.clone(), t]).with_pngs([png(230)]);
    let msg = en(settle(&mut s, &mut Caches::default(), Duration::from_secs(3))).await.unwrap();
    assert_eq!(msg, "Screen settled (0.0 s)");
}

/// The tree read as a swiped list stopped is where comparing starts: one more equal read settles
#[tokio::test(start_paused = true)]
async fn swiped_tree_seeds_the_poll() {
    let a = rows(12, "Row", &[]);
    let mut c = Caches { swiped_tree: Some(Swiped::now(a.clone(), true)), ..Caches::default() };
    let mut s = FakeSurface::new(SCREEN).with_trees([a]);
    let msg = en(settle(&mut s, &mut c, Duration::from_secs(3))).await.unwrap();
    assert_eq!(msg, "Screen settled (0.0 s)");
    assert_eq!(s.calls(Method::Tree), 1);
    assert!(c.swiped_tree.is_none(), "the seed is used once");
}

#[tokio::test(start_paused = true)]
async fn failed_read_fails_the_settle() {
    let mut s = FakeSurface::new(SCREEN).fail_on(Method::Tree, 1, Failure::msg("agent gone"));
    let err = settle(&mut s, &mut Caches::default(), Duration::from_secs(3)).await.unwrap_err();
    assert_eq!(err, Failure::msg("agent gone"));
}

#[tokio::test(start_paused = true)]
async fn tree_reuses_a_fresh_cache() {
    let a = rows(3, "A", &[]);
    let b = rows(3, "B", &[]);
    let mut s = FakeSurface::new(SCREEN).with_trees([a.clone(), b.clone()]);
    let mut c = Caches::default();
    assert_eq!(labels(&tree(&mut s, &mut c, Duration::ZERO).await.unwrap()), labels(&a));
    assert_eq!(labels(&tree(&mut s, &mut c, Duration::from_secs(5)).await.unwrap()), labels(&a));
    assert_eq!(s.calls(Method::Tree), 1, "a fresh cache is reused");
    assert_eq!(labels(&tree(&mut s, &mut c, Duration::ZERO).await.unwrap()), labels(&b), "0 always reads again");
    assert_eq!(labels(&c.elements.as_ref().unwrap().1), labels(&b));
    assert_eq!(labels(c.seen.tree.as_ref().unwrap()), labels(&b));
}

#[tokio::test(start_paused = true)]
async fn list_elements_truncates_with_more_line() {
    let t = rows(30, "Row", &[]);
    let mut s = FakeSurface::new(SCREEN).with_trees([t.clone()]);
    let (text, data) = en(list_elements(&mut s, &mut Caches::default(), "", 10, Duration::ZERO)).await.unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 11, "{text}");
    assert_eq!(lines[0], t.elements[0].describe());
    assert_eq!(lines[10], "…20 more not listed, narrow it down with filter");
    let Data::Elements { elements, matched_count, truncated, incomplete, incomplete_reason } = data else {
        panic!("not elements: {data:?}")
    };
    assert_eq!(elements, t.elements.iter().take(10).map(element_data).collect::<Vec<_>>());
    assert_eq!((matched_count, truncated, incomplete, incomplete_reason), (Some(30), Some(true), None, None));

    // a filter narrows before the limit
    let mut s = FakeSurface::new(SCREEN).with_trees([t.clone()]);
    let (text, data) = en(list_elements(&mut s, &mut Caches::default(), "row 2", 30, Duration::ZERO)).await.unwrap();
    assert_eq!(text.lines().count(), 11, "Row 2 and Row 20..29: {text}");
    let Data::Elements { matched_count, truncated, .. } = data else { panic!() };
    assert_eq!((matched_count, truncated), (Some(11), Some(false)));
}

#[tokio::test(start_paused = true)]
async fn list_elements_empty_uses_no_elements_text() {
    let mut s = FakeSurface::new(SCREEN).with_trees([Tree::default()]);
    let (text, data) = en(list_elements(&mut s, &mut Caches::default(), "", 10, Duration::ZERO)).await.unwrap();
    assert_eq!(text, "No elements with text found");
    assert_eq!(text, with_lang(Lang::En, || no_elements_text("", 0)));
    let Data::Elements { elements, matched_count, truncated, .. } = data else { panic!() };
    assert!(elements.is_empty());
    assert_eq!((matched_count, truncated), (Some(0), Some(false)));

    let mut s = FakeSurface::new(SCREEN).with_trees([rows(3, "Row", &[])]);
    let (text, _) = en(list_elements(&mut s, &mut Caches::default(), "Nope", 10, Duration::ZERO)).await.unwrap();
    assert_eq!(
        text,
        "No element containing \"Nope\" (3 other elements with text on screen; leave out filter to list them all)"
    );
}

#[tokio::test(start_paused = true)]
async fn list_elements_notes_an_incomplete_read() {
    let mut t = rows(3, "Row", &[]);
    t.incomplete = true;
    t.incomplete_reason = Some(ictl_ui::IncompleteReason::Timeout);
    let note = with_lang(Lang::En, || incomplete_note(&t)).unwrap();
    let mut s = FakeSurface::new(SCREEN).with_trees([t]);
    let (text, data) = en(list_elements(&mut s, &mut Caches::default(), "", 10, Duration::ZERO)).await.unwrap();
    assert!(text.ends_with(&format!("\n{note}")), "{text}");
    let Data::Elements { incomplete, incomplete_reason, .. } = data else { panic!() };
    assert_eq!((incomplete, incomplete_reason.as_deref()), (Some(true), Some("timeout")));
}

#[tokio::test(start_paused = true)]
async fn list_elements_reuses_the_settled_tree() {
    let a = rows(12, "Row", &[]);
    let mut s = FakeSurface::new(SCREEN).with_trees([a.clone(), a]);
    let mut c = Caches::default();
    settle(&mut s, &mut c, Duration::from_secs(3)).await.unwrap();
    list_elements(&mut s, &mut c, "", 50, Duration::from_secs(2)).await.unwrap();
    assert_eq!(s.calls(Method::Tree), 2, "then=elements reads nothing more");
}

/// Ruling R6: the ported loops' futures are `Send`
#[test]
fn loop_futures_are_send() {
    fn is_send<T: Send>(_: T) {}
    let mut s = FakeSurface::new(SCREEN);
    let mut c = Caches::default();
    is_send(settle(&mut s, &mut c, Duration::ZERO));
    is_send(tree(&mut s, &mut c, Duration::ZERO));
    is_send(list_elements(&mut s, &mut c, "", 1, Duration::ZERO));
}

/// Ruling R6, for any surface that is `Send` (not only the fake): the daemon spawns these futures
#[test]
fn loop_futures_are_send_for_any_send_surface() {
    fn is_send<T: Send>(_: T) {}
    fn check<S: Surface + Send>(
        s: &mut S,
        c: &mut Caches,
        sel: &ElementSelector,
        go: &mut (dyn FnMut() -> bool + Send),
    ) {
        is_send(settle(s, c, Duration::ZERO));
        is_send(tree(s, c, Duration::ZERO));
        is_send(list_elements(s, c, "", 1, Duration::ZERO));
        is_send(wait_for(s, "x", sel, Duration::ZERO, true, go));
        let target = TapTarget {
            text: "x",
            index: 0,
            max_age: Duration::ZERO,
            scroll: Some(ScrollSearch { down: true, max: 1 }),
            selector: sel,
        };
        is_send(tap_element(s, c, target, go));
    }
    let _ = check::<FakeSurface>;
}

// ---- wait_for (observe.rs:362) ----

/// The selector of a plain text
fn plain() -> ElementSelector {
    ElementSelector::default()
}

/// 12 rows (so a screen to compare, not a picture) and, with `ok`, a button "OK" at (10, 600) 100x40
fn screen_with(ok: bool) -> Tree {
    if ok { rows(12, "Row", &[("Button", "OK", (10.0, 600.0, 100.0, 40.0))]) } else { rows(12, "Row", &[]) }
}

fn find<'a>(t: &'a Tree, label: &str) -> &'a ictl_ui::Element {
    t.elements.iter().find(|e| e.label == label).unwrap()
}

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

// ---- tap_element (input/search.rs:171) ----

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
    assert!(old.elapsed() > super::SWIPED_TREE_FRESH);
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
