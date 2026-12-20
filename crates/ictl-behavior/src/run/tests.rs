//! The ported loops over [`FakeSurface`], on a paused clock. English wording is copied verbatim from the iOS
//! daemon (`ictl-daemon/src/tools/observe.rs` at `46b36f6`) or built with the copied functions in English.

use std::future::Future;
use std::time::Duration;

use ictl_l10n::{Lang, with_lang};
use ictl_protocol::Data;
use ictl_ui::{ScreenSize, Tree};

use super::{SHOT_VIA, list_elements, settle, tree};
use crate::fake::{FakeSurface, Method, Row, tree_of};
use crate::notes::{alert_note, element_data, incomplete_note, no_elements_text};
use crate::settle::{Change, Seen, change_text};
use crate::surface::{Caches, Failure, Swiped};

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
