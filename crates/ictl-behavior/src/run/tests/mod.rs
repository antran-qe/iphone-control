//! The ported loops over [`FakeSurface`], on a paused clock. English wording is copied verbatim from the iOS
//! daemon (`ictl-daemon/src/tools/observe.rs`, `input/search.rs` and `scroll.rs` at `46b36f6`) or built with the copied
//! functions in English.
//!
//! Shared helpers and the `Send` asserts live here; each loop's tests are in the file named after its module.

use std::future::Future;
use std::time::Duration;

use ictl_l10n::Lang;
use ictl_protocol::{ElementSelector, ScrollCollect, ScrollSearch};
use ictl_ui::{ScreenSize, Tree};

use super::{TapTarget, list_elements, scroll_collect, settle, tap_element, tree, wait_for};
use crate::fake::{FakeSurface, Row, tree_of};
use crate::surface::{Caches, Surface};

mod observe;
mod scroll;
mod tap;
mod wait;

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

/// Ruling R6: the ported loops' futures are `Send`
#[test]
fn loop_futures_are_send() {
    fn is_send<T: Send>(_: T) {}
    let mut s = FakeSurface::new(SCREEN);
    let mut c = Caches::default();
    is_send(settle(&mut s, &mut c, Duration::ZERO));
    is_send(tree(&mut s, &mut c, Duration::ZERO));
    is_send(list_elements(&mut s, &mut c, "", 1, Duration::ZERO));
    is_send(scroll_collect(&mut s, &mut c, &any_scan(), || true));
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
        is_send(scroll_collect(s, c, &any_scan(), &mut *go));
    }
    let _ = check::<FakeSurface>;
}

/// A scroll collection with every option set
fn any_scan() -> ScrollCollect {
    ScrollCollect { down: true, max_scrolls: 1, filter: "x".into(), until: "y".into(), limit: 1, x: Some(1.0) }
}
