//! `scroll_collect` (`ictl-daemon/src/tools/scroll.rs:8` at `46b36f6`)

use ictl_protocol::{Data, Delivery, ElementData, FailureStage, ScrollCollect, ScrollMatch, ScrollRow, ScrollStop};
use ictl_ui::Tree;

use super::{SCREEN, en, labels};
use crate::fake::{FakeSurface, Input, Method, Row, tree_of};
use crate::run::scroll_collect;
use crate::surface::{Caches, Failure};

/// The swipe of a downward scroll on [`SCREEN`] (`search_stroke`, 1 s), at `x`
fn swipe_down_at(x: f64) -> Input {
    Input::Swipe { from: (x, 544.0), to: (x, 264.0), secs: 1.0 }
}

/// A downward collection of up to 100 rows, at most 5 swipes, nothing filtered, no target
fn scan() -> ScrollCollect {
    ScrollCollect { down: true, max_scrolls: 5, filter: String::new(), until: String::new(), limit: 100, x: None }
}

/// A list viewport: a fixed "Header" on top, the rows "Item {first}" to "Item {first + 11}" 20 dp apart from y = 100
/// (so 12 rows, enough to compare reads), and a fixed "Footer" button at the bottom. Two pages `first` 8 apart
/// overlap by four rows
fn page(first: usize) -> Tree {
    let items: Vec<String> = (first..first + 12).map(|i| format!("Item {i}")).collect();
    let mut all: Vec<Row<'_>> = vec![("StaticText", "Header", (20.0, 40.0, 200.0, 18.0))];
    all.extend(
        items.iter().enumerate().map(|(k, l)| ("StaticText", l.as_str(), (20.0, 100.0 + 20.0 * k as f64, 200.0, 18.0))),
    );
    all.push(("Button", "Footer", (20.0, 760.0, 200.0, 18.0)));
    tree_of(SCREEN, &all)
}

/// The labels `"Item {i}"` for `i` in `range`
fn items(range: std::ops::Range<usize>) -> Vec<String> {
    range.map(|i| format!("Item {i}")).collect()
}

/// The collected rows of `data`, by label
fn row_labels(data: &Data) -> Vec<String> {
    let Data::ScrollCollection { rows, .. } = data else { panic!("not a scroll collection: {data:?}") };
    rows.iter().map(|r| r.label.clone()).collect()
}

/// A row as `scroll_collect` reports it: `tree_of` names each element after its label, and gives it no value
fn row(kind: &str, label: &str) -> ScrollRow {
    ScrollRow { kind: kind.into(), label: label.into(), name: label.into(), value: String::new() }
}

/// What `Element::describe_text` says about a row of [`page`]
fn line(kind: &str, label: &str) -> String {
    format!("{kind} \"{label}\"")
}

/// Three pages with overlapping rows, the last one read again after the third swipe: every page's new rows once, in
/// order, the fixed header and footer once, and the stop reason `End`
#[tokio::test(start_paused = true)]
async fn collects_until_end() {
    let (p1, p2, p3) = (page(0), page(8), page(16));
    // the first read; each swipe reads until two reads agree the list stopped (`wait_scrolled`), and that read is the
    // screen after it; after the third swipe the list stood still on the last page
    let mut s = FakeSurface::new(SCREEN).with_trees([p1, p2.clone(), p2, p3.clone()]);
    let mut c = Caches::default();
    let (text, data) = en(scroll_collect(&mut s, &mut c, &scan(), || true)).await.unwrap();

    let mut want = vec!["Header".to_owned()];
    want.extend(items(0..12));
    want.push("Footer".into());
    want.extend(items(12..28));
    assert_eq!(row_labels(&data), want, "each row once, in the order they came into view");

    let mut rows = vec![row("StaticText", "Header")];
    rows.extend(items(0..12).iter().map(|l| row("StaticText", l)));
    rows.push(row("Button", "Footer"));
    rows.extend(items(12..28).iter().map(|l| row("StaticText", l)));
    assert_eq!(data, Data::ScrollCollection { stop_reason: ScrollStop::End, scrolls: 3, rows, matched: None });

    let mut lines = vec![line("StaticText", "Header")];
    lines.extend(items(0..12).iter().map(|l| line("StaticText", l)));
    lines.push(line("Button", "Footer"));
    lines.extend(items(12..28).iter().map(|l| line("StaticText", l)));
    assert_eq!(
        text,
        format!(
            "Scrolled 3 times, collected 30 rows, visible content stayed the same after scrolling\n{}",
            lines.join("\n")
        )
    );
    assert_eq!(s.inputs(), vec![swipe_down_at(200.0); 3]);
    assert_eq!(
        s.calls(Method::Tree),
        7,
        "one read, then two a swipe: the read that saw the list stop is not read again"
    );
    assert_eq!(labels(&c.elements.as_ref().unwrap().1), labels(&p3), "the last viewport is cached");
}

/// `until` (any case) shows: it stops there, with the rows of that viewport collected, and the match's visible frame
/// and an uncovered point to tap it at
#[tokio::test(start_paused = true)]
async fn stops_at_until_match() {
    let (p1, p2) = (page(0), page(8));
    let mut s = FakeSurface::new(SCREEN).with_trees([p1, p2.clone(), p2]);
    let until = ScrollCollect { until: "ITEM 14".into(), ..scan() };
    let (text, data) = en(scroll_collect(&mut s, &mut Caches::default(), &until, || true)).await.unwrap();

    let Data::ScrollCollection { stop_reason, scrolls, matched, .. } = &data else { panic!("{data:?}") };
    assert_eq!((*stop_reason, *scrolls), (ScrollStop::Found, 1));
    // "Item 14" is the 7th row of the page starting at 8: (20, 220) 200x18
    let element = ElementData {
        kind: "StaticText".into(),
        label: "Item 14".into(),
        x: 20.0,
        y: 220.0,
        width: 200.0,
        height: 18.0,
    };
    assert_eq!(matched.as_deref(), Some(&ScrollMatch { element, point: (120.0, 229.0) }));
    let mut want = vec!["Header".to_owned()];
    want.extend(items(0..12));
    want.push("Footer".into());
    want.extend(items(12..20));
    assert_eq!(row_labels(&data), want, "the whole viewport the target showed in");
    let first = text.lines().take(2).collect::<Vec<_>>();
    assert_eq!(first, ["Scrolled 1 times, collected 22 rows, found the target", "StaticText \"Item 14\" @(120,229)"]);
    assert_eq!(text.lines().count(), 2 + 22);
    assert_eq!(s.inputs(), [swipe_down_at(200.0)]);

    // already on screen: no swipe at all
    let mut s = FakeSurface::new(SCREEN).with_trees([page(0)]);
    let first_page = ScrollCollect { until: "item 3".into(), ..scan() };
    let (text, data) = en(scroll_collect(&mut s, &mut Caches::default(), &first_page, || true)).await.unwrap();
    assert!(
        text.starts_with("Scrolled 0 times, collected 14 rows, found the target\nStaticText \"Item 3\" @(120,169)\n")
    );
    assert!(matches!(data, Data::ScrollCollection { stop_reason: ScrollStop::Found, scrolls: 0, .. }));
    assert!(s.inputs().is_empty());
}

/// `max_scrolls` swipes, then it stops; `filter` keeps the rows mentioning it; `x` swipes on that x
#[tokio::test(start_paused = true)]
async fn stops_at_max_scrolls() {
    let mut s = FakeSurface::new(SCREEN).with_trees([page(0), page(8), page(8), page(16)]);
    let one = ScrollCollect { max_scrolls: 1, filter: "ITEM 1".into(), x: Some(100.0), ..scan() };
    let (text, data) = en(scroll_collect(&mut s, &mut Caches::default(), &one, || true)).await.unwrap();
    let mut want = vec!["Item 1".to_owned(), "Item 10".into(), "Item 11".into()];
    want.extend(items(12..20));
    assert_eq!(row_labels(&data), want);
    assert!(matches!(
        data,
        Data::ScrollCollection { stop_reason: ScrollStop::MaxScrolls, scrolls: 1, matched: None, .. }
    ));
    let lines: Vec<_> = want.iter().map(|l| line("StaticText", l)).collect();
    assert_eq!(text, format!("Scrolled 1 times, collected 11 rows, scroll limit reached\n{}", lines.join("\n")));
    assert_eq!(s.inputs(), [swipe_down_at(100.0)]);

    // no swipe allowed: the first viewport only
    let mut s = FakeSurface::new(SCREEN).with_trees([page(0)]);
    let none = ScrollCollect { max_scrolls: 0, ..scan() };
    let (text, data) = en(scroll_collect(&mut s, &mut Caches::default(), &none, || true)).await.unwrap();
    assert!(text.starts_with("Scrolled 0 times, collected 14 rows, scroll limit reached\n"));
    assert!(matches!(data, Data::ScrollCollection { stop_reason: ScrollStop::MaxScrolls, scrolls: 0, .. }));
    assert!(s.inputs().is_empty());
}

/// `limit` rows collected: it stops, even with more on screen
#[tokio::test(start_paused = true)]
async fn stops_at_row_limit() {
    let mut s = FakeSurface::new(SCREEN).with_trees([page(0)]);
    let five = ScrollCollect { limit: 5, ..scan() };
    let (text, data) = en(scroll_collect(&mut s, &mut Caches::default(), &five, || true)).await.unwrap();
    assert_eq!(row_labels(&data), ["Header", "Item 0", "Item 1", "Item 2", "Item 3"]);
    assert!(matches!(data, Data::ScrollCollection { stop_reason: ScrollStop::Limit, scrolls: 0, .. }));
    assert!(text.starts_with("Scrolled 0 times, collected 5 rows, row limit reached\n"));
    assert!(s.inputs().is_empty());
}

/// An `x` off the screen is refused before anything is read or sent, with iOS's wording (scroll.rs:17)
#[tokio::test(start_paused = true)]
async fn x_outside_screen_is_preflight() {
    for x in [401.0, -1.0, f64::NAN, f64::INFINITY] {
        let mut s = FakeSurface::new(SCREEN).with_trees([page(0)]);
        let off = ScrollCollect { x: Some(x), ..scan() };
        let err = en(scroll_collect(&mut s, &mut Caches::default(), &off, || true)).await.unwrap_err();
        assert_eq!(
            err,
            Failure::preflight("x must be between 0 and the screen's width (400 points); nothing was done"),
            "x = {x}"
        );
        assert!(s.inputs().is_empty());
        assert_eq!(s.calls(Method::Tree), 0, "nothing read");
    }
    // the edges are on the screen
    for x in [0.0, 400.0] {
        let mut s = FakeSurface::new(SCREEN).with_trees([page(0)]);
        let edge = ScrollCollect { x: Some(x), max_scrolls: 0, ..scan() };
        assert!(en(scroll_collect(&mut s, &mut Caches::default(), &edge, || true)).await.is_ok(), "x = {x}");
    }
    // the screen size can't be read: refused before anything was sent
    let mut s = FakeSurface::new(SCREEN).fail_on(Method::Screen, 1, Failure::msg("agent gone"));
    let at = ScrollCollect { x: Some(10.0), ..scan() };
    let err = en(scroll_collect(&mut s, &mut Caches::default(), &at, || true)).await.unwrap_err();
    assert_eq!(err, Failure::preflight("agent gone"));
    assert!(s.inputs().is_empty());
}

/// Paused (or the caller left) between two swipes: it stops with what it collected, not swiping again
#[tokio::test(start_paused = true)]
async fn interrupted_when_paused() {
    let mut s = FakeSurface::new(SCREEN).with_trees([page(0), page(8), page(8), page(16)]);
    let mut asked = 0;
    let once = move || {
        asked += 1;
        asked == 1
    };
    let (text, data) = en(scroll_collect(&mut s, &mut Caches::default(), &scan(), once)).await.unwrap();
    assert!(matches!(data, Data::ScrollCollection { stop_reason: ScrollStop::Interrupted, scrolls: 1, .. }));
    assert_eq!(row_labels(&data).len(), 22);
    assert!(text.starts_with("Scrolled 1 times, collected 22 rows, collection interrupted\n"));
    assert_eq!(s.inputs(), [swipe_down_at(200.0)], "one swipe, then none");

    // paused before the first swipe
    let mut s = FakeSurface::new(SCREEN).with_trees([page(0)]);
    let (text, data) = en(scroll_collect(&mut s, &mut Caches::default(), &scan(), || false)).await.unwrap();
    assert!(matches!(data, Data::ScrollCollection { stop_reason: ScrollStop::Interrupted, scrolls: 0, .. }));
    assert!(text.starts_with("Scrolled 0 times, collected 14 rows, collection interrupted\n"));
    assert!(s.inputs().is_empty());
}

/// A swipe that failed is returned as it is, its delivery kept, and never sent again (scroll.rs:105 `?`)
#[tokio::test(start_paused = true)]
async fn failed_swipe_is_not_sent_again() {
    for (delivery, stage) in [
        (Delivery::Sent, FailureStage::Reply),
        (Delivery::Unknown, FailureStage::Send),
        (Delivery::NotSent, FailureStage::Connect),
    ] {
        let failure = Failure::action(delivery, stage, "no reply from the agent");
        let mut s = FakeSurface::new(SCREEN).with_trees([page(0), page(8)]).fail_on(Method::Swipe, 1, failure.clone());
        let err = en(scroll_collect(&mut s, &mut Caches::default(), &scan(), || true)).await.unwrap_err();
        assert_eq!(err, failure, "{delivery:?}: returned unchanged");
        assert_eq!(s.inputs(), [swipe_down_at(200.0)], "{delivery:?}: exactly one swipe, nothing else");
        assert_eq!(s.calls(Method::Tree), 1, "not read again after the failed swipe");
    }
}

/// The first read fails: the error comes back as it is, nothing sent
#[tokio::test(start_paused = true)]
async fn failed_first_read_sends_nothing() {
    let mut s = FakeSurface::new(SCREEN).fail_on(Method::Tree, 1, Failure::msg("tree read timed out"));
    let err = en(scroll_collect(&mut s, &mut Caches::default(), &scan(), || true)).await.unwrap_err();
    assert_eq!(err, Failure::msg("tree read timed out"));
    assert!(s.inputs().is_empty());
}

/// A list that stopped moving only counts as the end when both reads are complete: an incomplete last read is
/// swiped past, and the note after the rows says the read was incomplete
#[tokio::test(start_paused = true)]
async fn incomplete_read_is_not_the_end_and_is_noted() {
    let mut cut = page(0);
    cut.incomplete = true;
    let mut s = FakeSurface::new(SCREEN).with_trees([cut]);
    let two = ScrollCollect { max_scrolls: 2, ..scan() };
    let (text, data) = en(scroll_collect(&mut s, &mut Caches::default(), &two, || true)).await.unwrap();
    assert!(matches!(data, Data::ScrollCollection { stop_reason: ScrollStop::MaxScrolls, scrolls: 2, .. }));
    assert!(text.starts_with("Scrolled 2 times, collected 14 rows, scroll limit reached\n"));
    assert!(text.ends_with(
        "\nNote: this screen read was incomplete, so some elements may be missing; take a screenshot if the target is absent"
    ));
    assert_eq!(s.inputs().len(), 2);
}

/// The pages have enough elements for a swipe's two reads to confirm the list stopped (`wait_scrolled`)
#[test]
fn page_rows_are_compared_not_pictured() {
    assert!(page(0).elements.len() >= crate::settle::VISUAL_SETTLE_BELOW);
}
