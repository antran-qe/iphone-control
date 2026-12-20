//! Tapping an element by its text, and finding it by scrolling.
//!
//! Ported from the WDA path of `ictl-daemon/src/tools/input/search.rs` at commit `46b36f6`, with the part of
//! `Daemon::swipe` (`input/gesture.rs`) a scroll search swipes with. Left out everywhere: the native (CoreDevice
//! accessibility) and HID routes, and `ensure_unlocked`, which the daemon does before calling these.
//!
//! The loops time themselves with [`tokio::time::Instant`]; cache ages ([`Caches`]) stay on `std::time::Instant`, as
//! on iOS (see `observe`).

use std::time::Duration;

use ictl_imaging::fmt_g;
use ictl_protocol::{ElementSelector, ScrollSearch};
use ictl_ui::{self as elements, TapPoint, Tree};
use tokio::time::Instant;

use super::observe::{self, SWIPED_TREE_FRESH};
use crate::notes::incomplete_note;
use crate::scroll::unchanged_viewport;
use crate::selector::{describe_selector, ui_selector};
use crate::settle::{STILL_TOLERANCE, VISUAL_SETTLE_BELOW};
use crate::surface::{Caches, Failure, Surface, Swiped};
use crate::target::{
    SEARCH_SWIPE_SECONDS, TARGET_REST_GAP, TARGET_REST_MAX, TargetDrift, reachable, reachable_exact, search_stroke,
    target_context_drift, target_place,
};

/// 滑动后最多等这么久让列表停下. Copy of `SCROLL_SETTLE` (`ictl-daemon/src/tools/mod.rs:51` at `46b36f6`)
const SCROLL_SETTLE: Duration = Duration::from_millis(2500);

/// Target specification for [`tap_element`].
///
/// Copy of `TapTarget` (`ictl-daemon/src/tools/input/search.rs:104`, commit `46b36f6`)
pub struct TapTarget<'a> {
    pub text: &'a str,
    pub index: usize,
    pub max_age: Duration,
    pub scroll: Option<ScrollSearch>,
    pub selector: &'a ElementSelector,
}

/// One slow swipe of a scroll search ([`search_stroke`]), then a fresh tree once the list stopped. `x`: swipe on
/// this x (the left column of an iPad split view) instead of the middle of the screen.
///
/// Port of `Daemon::search_scroll` / `Daemon::search_scroll_with` (`ictl-daemon/src/tools/input/search.rs:115` and
/// `:128`, commit `46b36f6`), WDA path: `overlays` only matters under native control, so it is left out.
pub(super) async fn search_scroll<S: Surface>(
    s: &mut S,
    c: &mut Caches,
    down: bool,
    x: Option<f64>,
) -> Result<Tree, Failure> {
    let screen = s.screen().await.map_err(Failure::preflight)?;
    let (mut from, mut to) = search_stroke(screen.width, screen.height, down);
    if let Some(x) = x {
        (from.0, to.0) = (x, x);
    }
    swipe(s, c, from, to, SEARCH_SWIPE_SECONDS).await?;
    // the read that saw the list stop is the screen now: not read again (about 0.3 s a swipe, 8 to 15 a search)
    if let Some(tree) = swiped_with(c) {
        c.elements = Some((std::time::Instant::now(), tree.clone()));
        c.seen.saw_tree(&tree);
        return Ok(tree);
    }
    observe::tree(s, c, Duration::ZERO).await
}

/// The tree read as the last swipe's list stopped, if still fresh ([`SWIPED_TREE_FRESH`]) and confirmed still by
/// two reads (a screen with few elements isn't); taken either way.
///
/// Port of `Daemon::swiped_with` (`ictl-daemon/src/tools/input/search.rs:158`, commit `46b36f6`) without its native
/// branch (`swiped_snap` and the SpringBoard overlays).
pub(super) fn swiped_with(c: &mut Caches) -> Option<Tree> {
    c.swiped_tree.take().filter(|s| s.still && s.at.elapsed() < SWIPED_TREE_FRESH).map(|s| s.read)
}

/// A swipe from `from` to `to` over `seconds`, then a wait for the list to stop ([`wait_scrolled`]); the read that
/// saw it stop becomes [`Caches::swiped_tree`], replacing any earlier one (none when the wait read nothing usable).
///
/// Port of the WDA path of `Daemon::swipe` (`ictl-daemon/src/tools/input/gesture.rs:315`, commit `46b36f6`) for the
/// swipe a scroll search makes: no hold, nobody watching, no page `view`. Left out: `prepare_coordinates` (on the
/// WDA route with no `view` it only runs `ensure_unlocked`), the HID fallback when WDA is unavailable, WDA's polling
/// mode, and the result text (`search_scroll` drops it, with its "still moving" note).
async fn swipe<S: Surface>(
    s: &mut S,
    c: &mut Caches,
    from: (f64, f64),
    to: (f64, f64),
    seconds: f64,
) -> Result<(), Failure> {
    s.swipe(from, to, seconds).await?;
    let vertical = (to.1 - from.1).abs() >= (to.0 - from.0).abs();
    let read = wait_scrolled(s, vertical).await;
    c.swiped_tree = read.map(|(t, still)| Swiped::now(t, still));
    Ok(())
}

/// After a swipe, wait for the list to stop (at most [`SCROLL_SETTLE`]): two reads in a row whose positions along
/// the swipe differ by at most [`STILL_TOLERANCE`]. A screen with few elements (a game, a map) can't show it, so its
/// one read comes back unconfirmed (`false`). None when the list didn't stop or a read failed.
///
/// Port of `wait_scrolled` (`ictl-daemon/src/tools/input/gesture.rs:381`, commit `46b36f6`) without WDA's view read
/// and polling mode, and without the "still moving" note no caller here uses.
async fn wait_scrolled<S: Surface>(s: &mut S, vertical: bool) -> Option<(Tree, bool)> {
    let t0 = Instant::now();
    // (stopped, confirmed by two reads, the last read)
    let r: Result<(bool, bool, Tree), Failure> = async {
        let mut prev = s.tree().await?;
        if prev.elements.len() < VISUAL_SETTLE_BELOW {
            return Ok((true, false, prev));
        }
        while t0.elapsed() < SCROLL_SETTLE {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let cur = s.tree().await?;
            if cur.still_along(&prev, vertical, STILL_TOLERANCE) {
                return Ok((true, true, cur));
            }
            prev = cur;
        }
        Ok((false, false, prev))
    }
    .await;
    match r {
        Ok((true, still, tree)) => Some((tree, still)),
        Ok((false, ..)) | Err(_) => None,
    }
}

/// Tap the `index`-th element matching `text` / `selector`. With `scroll`, a target not on screen is looked for by
/// slow swipes until one with exactly that text shows (or the list ends, or `scroll.max` swipes), going back to one
/// that only contains it if the search passed it. Returns the result text and whether nothing was tapped (`true`:
/// not found, index out of range, covered, or refused because the cached tree no longer fits the screen or the
/// foreground app changed).
///
/// The tree read right before tapping becomes [`Caches::before_action`] (taken from [`Caches::seen`]); the daemon
/// drops it again when nothing was tapped, as iOS's `dispatch` does. A failed [`Surface::tap`] is returned as it
/// is and never sent again.
///
/// Port of `Daemon::tap_element` (`ictl-daemon/src/tools/input/search.rs:171`, commit `46b36f6`), WDA path. Left
/// out: `ensure_unlocked`, which the daemon does before calling this; `known_target` (`IPHONE_CONTROL_TAP_KNOWN`,
/// native only) and with it the `by_known` text and the case where `before_action` is kept; the native rotation
/// passed to the tap. `snapshot_note` is [`incomplete_note`] only, as in `list_elements`.
pub async fn tap_element<S: Surface>(
    s: &mut S,
    c: &mut Caches,
    target: TapTarget<'_>,
    may_continue: &mut (dyn FnMut() -> bool + Send),
) -> Result<(String, bool), Failure> {
    let TapTarget { text, index, max_age, scroll, selector } = target;
    let sel = ui_selector(text, selector);
    let target_desc = describe_selector(text, selector);
    let (mut tree, mut from_cache) = observe::tree_with_source(s, c, max_age).await.map_err(Failure::preflight)?;
    // 屏幕上没有、又要边滑边找：慢滑一小段（不带惯性，不会把要找的甩过去）、等停下再读树，
    // 找到文字完全相同的或滑到底为止。一路上记下第一次看到包含它的是滑了几次的时候
    let mut scrolled = 0;
    let mut back = 0;
    let mut at_end = false;
    if let Some(sc) = scroll {
        let failed_scroll = |e: Failure, completed: u32| {
            let message = ictl_l10n::trf!(
                "查找目标时滚动失败（此前已完成 {completed} 次滑动），尚未点击目标；请查看屏幕：{e}",
                "Scroll search failed after {completed} completed swipes; the target was not tapped. Inspect the screen: {e}"
            );
            // the swipe's delivery stays what it was
            Failure { message, action: e.action }
        };
        let mut partial_at = None;
        loop {
            if reachable_exact(&tree, sel, index) {
                break;
            }
            if partial_at.is_none() && reachable(&tree, sel, index) {
                partial_at = Some(scrolled);
            }
            if at_end || scrolled >= sc.max {
                break;
            }
            // the task was paused or the caller went away: no more swiping, and nothing tapped
            if !may_continue() {
                return Err(Failure::preflight(stopped_searching(scrolled)));
            }
            let next = search_scroll(s, c, sc.down, None).await.map_err(|e| failed_scroll(e, scrolled))?;
            scrolled += 1;
            at_end = unchanged_viewport(&tree, &next);
            tree = next;
        }
        // 没有文字完全相同的，包含它的又已经滑过去了：往回滑到看到它的地方（多滑一次，前后两屏有重叠）
        if !reachable_exact(&tree, sel, index)
            && !reachable(&tree, sel, index)
            && let Some(k) = partial_at
        {
            while back <= scrolled - k && !reachable(&tree, sel, index) {
                if !may_continue() {
                    return Err(Failure::preflight(stopped_searching(scrolled + back)));
                }
                tree = search_scroll(s, c, !sc.down, None).await.map_err(|e| failed_scroll(e, scrolled + back))?;
                back += 1;
            }
        }
    }
    if scrolled + back > 0 {
        from_cache = false;
        tree = target_at_rest(s, c, tree, sel, index).await;
    }
    let searched = match (scrolled, at_end, back) {
        (0, ..) => String::new(),
        (n, _, b @ 1..) => ictl_l10n::trf!(
            "(滑了 {n} 次没有文字完全相同的,又往回滑了 {b} 次)",
            " (scrolled {n} times without an exact match, then {b} back)"
        ),
        (n, true, 0) => ictl_l10n::trf!("(滑了 {n} 次,已到尽头)", " (scrolled {n} times, reached the end)"),
        (n, false, 0) => ictl_l10n::trf!("(滑了 {n} 次)", " (scrolled {n} times)"),
    };
    // 边滑边找了、最后点的却不是文字完全相同的：明说，Agent 看得出这和它要找的不一样
    let partial_only = scroll.is_some()
        && sel.mode == elements::MatchMode::Auto
        && !text.is_empty()
        && !reachable_exact(&tree, sel, index);
    // 点之前刚读的树就是操作前的界面（比操作开始前记下的更新）
    c.before_action = Some(std::mem::take(&mut c.seen));
    let matches = elements::find_matching(&tree.elements, sel);
    if matches.is_empty() {
        let limited = incomplete_note(&tree).map(|n| format!("\n{n}")).unwrap_or_default();
        let hint = if scroll.is_some() {
            String::new()
        } else {
            ictl_l10n::tr!(";可能在屏幕外,可带 scroll 边滑边找", "; it may be off screen: pass scroll to look further")
                .to_owned()
        };
        return Ok((
            if selector.is_empty() {
                ictl_l10n::trf!(
                    "没找到包含 \"{text}\" 的元素{searched},先用 iphone_list_elements 或截图看看屏幕{limited}{hint}",
                    "Not found: no element contains \"{text}\"{searched}; look at the screen with iphone_list_elements or a screenshot first{limited}{hint}",
                )
            } else {
                ictl_l10n::trf!(
                    "没找到匹配 {target_desc} 的元素{searched},先用 iphone_list_elements 或截图看看屏幕{limited}{hint}",
                    "Not found: no element matches {target_desc}{searched}; look at the screen with iphone_list_elements or a screenshot first{limited}{hint}",
                )
            },
            true,
        ));
    }
    if index >= matches.len() {
        let list: Vec<_> = matches.iter().map(|e| e.describe()).collect();
        return Ok((
            ictl_l10n::trf!(
                "只匹配到 {} 个:\n{}",
                "Only matched {} (index out of range):\n{}",
                matches.len(),
                list.join("\n")
            ),
            true,
        ));
    }
    let e = matches[index];
    // 中心被悬浮栏、键盘、浮层之类盖住时，点上去会落在盖着的东西上
    let ((x, y), moved) = match tree.tap_point(e) {
        TapPoint::Center(p) => (p, String::new()),
        TapPoint::Moved { at, by } => (
            at,
            ictl_l10n::trf!(
                ";它的中心被「{by}」盖住,改点没被盖住的 ({},{})",
                "; its center is covered by “{by}”, tapped an uncovered part at ({},{}) instead",
                fmt_g(at.0),
                fmt_g(at.1)
            ),
        ),
        TapPoint::Covered { by } => {
            return Ok((
                ictl_l10n::trf!(
                    "被挡住:{} 整个被「{by}」盖住,没有点;先滑动让它露出来,或截图后按坐标点",
                    "Covered: {} is completely covered by “{by}”, not tapped; scroll to reveal it first, or tap by coordinates from a screenshot",
                    e.describe()
                ),
                true,
            ));
        }
    };
    // paused, taken over or left while the tree was read or the list moved: nothing is tapped
    if !may_continue() {
        return Err(Failure::preflight(stopped_searching(scrolled + back)));
    }
    if let Some(drift) = check_tap_target_context(s, &tree, from_cache, x, y).await {
        c.elements = None;
        return Ok((drift, true));
    }
    // sent once: a failure (whether it reached the device or not) goes back to the caller as it is
    s.tap((x, y)).await?;
    let note = if matches.len() > 1 {
        ictl_l10n::trf!("(共匹配 {} 个,点的是第 {index} 个)", " ({} matches, tapped number {index})", matches.len())
    } else {
        String::new()
    };
    let found = match (scrolled, partial_only) {
        (0, false) => String::new(),
        (0, true) => {
            ictl_l10n::tr!("(没有文字完全相同的,点的是包含它的)", " (no exact match, tapped one that contains it)")
                .to_owned()
        }
        (_, true) => ictl_l10n::trf!(
            "{searched}(没有文字完全相同的,点的是包含它的)",
            "{searched} (no exact match, tapped one that contains it)"
        ),
        (n, false) => ictl_l10n::trf!("(滑了 {n} 次后找到)", " (found after {n} scrolls)"),
    };
    Ok((ictl_l10n::trf!("已点击 {}{found}{note}{moved}", "Tapped {}{found}{note}{moved}", e.describe()), false))
}

/// Before tapping a target a scroll search found, read again ([`TARGET_REST_GAP`] apart) until it is at the same
/// place twice in a row, at most [`TARGET_REST_MAX`]: a list still easing out moves it, and a tap then only stops
/// the list. Returns the last tree read; stops waiting when a read fails or the target is gone.
///
/// The loop of the copied [`crate::target::target_at_rest`] (`ictl-daemon/src/tools/input/search.rs:24`, commit
/// `46b36f6`), reading through the surface itself: an async closure borrowing the surface, as that copy takes, keeps
/// the compiler from proving [`tap_element`]'s future `Send` for a generic surface ("higher-ranked lifetime error").
/// Timed with [`tokio::time::Instant`] where the copy uses `std::time::Instant`. `rest_loop_matches_the_copy` (in
/// `run/tests/tap.rs`) runs both on the same scripts, so the two can't drift apart unnoticed.
pub(super) async fn target_at_rest<S: Surface>(
    s: &mut S,
    c: &mut Caches,
    mut tree: Tree,
    sel: elements::Selector<'_>,
    index: usize,
) -> Tree {
    let t0 = Instant::now();
    while t0.elapsed() < TARGET_REST_MAX {
        let Some(was) = target_place(&tree, sel, index) else { break };
        tokio::time::sleep(TARGET_REST_GAP).await;
        let Ok(next) = observe::tree(s, c, Duration::ZERO).await else { break };
        let still = target_place(&next, sel, index) == Some(was);
        tree = next;
        if still {
            break;
        }
    }
    tree
}

/// A check right before tapping an element: the tap point stays inside the tree's screen and, when tapping from a
/// cached tree, neither did the foreground app change nor the orientation flip since it was read. The message when
/// one did, else None.
///
/// Port of `Daemon::check_tap_target_context` (`ictl-daemon/src/tools/input/search.rs:436`, commit `46b36f6`), WDA
/// path. [`Surface::foreground`] answers where WDA's `active_app` does: asked only when the cached tree names its app,
/// and skipped when it fails or names none (`Ok(None)`, or empty), as iOS skips a failed or empty `active_app`. The
/// orientation is the shape of [`Surface::screen`] (in the current orientation) where WDA asks for it. Left out: the
/// native route's PID check and measured rotation.
async fn check_tap_target_context<S: Surface>(
    s: &mut S,
    tree: &Tree,
    from_cache: bool,
    x: f64,
    y: f64,
) -> Option<String> {
    let mut current_bundle = None;
    let mut current_landscape = None;
    if from_cache {
        if tree.app_bundle.is_some()
            && let Ok(Some(bundle)) = s.foreground().await
            && !bundle.is_empty()
        {
            current_bundle = Some(bundle);
        }
        if tree.screen.is_some()
            && let Ok(screen) = s.screen().await
        {
            current_landscape = Some(screen.width > screen.height);
        }
    }
    target_context_drift(
        tree.screen,
        (x, y),
        current_landscape,
        tree.app_pid,
        None,
        tree.app_bundle.as_deref(),
        current_bundle.as_deref(),
    )
    .map(TargetDrift::message)
}

/// [`tap_element`] stopped before tapping: the task was paused or taken over, or the caller went away.
///
/// Copy of `stopped_searching` (`ictl-daemon/src/tools/input/search.rs:562`, commit `46b36f6`)
fn stopped_searching(completed: u32) -> String {
    ictl_l10n::trf!(
        "点击前被打断（任务暂停、被接管或调用方已离开），此前已完成 {completed} 次滑动，没有点击；请先查看屏幕",
        "Interrupted before tapping (the task was paused or taken over, or the caller went away) after {completed} swipes; nothing was tapped. Look at the screen first"
    )
}
