//! The gestures: a tap (of one or several touches), taps on several points, a long press, a swipe (held first for a
//! drag) and a tap by name. The iOS daemon's `tools/input/gesture.rs` and `tools/input/search.rs` `tap_element`, their
//! words, on the agent's route alone: no HID to fall back on. Each is sent once; one that fails is never sent again.

use std::time::Duration;

use ictl_behavior::run::{self, TapTarget};
use ictl_behavior::settle::{STILL_TOLERANCE, VISUAL_SETTLE_BELOW};
use ictl_behavior::{Failure, Surface, Swiped};
use ictl_imaging::fmt_g;
use ictl_protocol::{MAX_SEQUENCE_POINTS, MAX_TAP_COUNT};
use ictl_ui::Tree;
use tokio::time::Instant;

use ictl_android::ops::AndroidOps;

use super::{device, parts};
use crate::core::Inner;
use crate::unlock::ensure_unlocked;

/// How long a swipe waits for the list to stop at most (the iOS daemon's `SCROLL_SETTLE`, `ictl-daemon/src/tools/mod.rs`)
pub(crate) const SCROLL_SETTLE: Duration = Duration::from_millis(2500);
/// Between two reads of a list that may still be scrolling (the iOS daemon's `wait_scrolled`)
const SCROLL_POLL: Duration = Duration::from_millis(30);

/// A swipe ([`swipe`]): from `from` to `to` in `seconds`; with `hold` seconds above 0, held still at `from` first.
/// The iOS daemon's `Stroke`
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Stroke {
    pub(crate) from: (f64, f64),
    pub(crate) to: (f64, f64),
    pub(crate) seconds: f64,
    pub(crate) hold: f64,
}

/// A point measured on a display (`view`, [`ictl_types::DisplayGeometry::id`]) other than the device's acts on
/// nothing, and doesn't unlock either. Unlocking may turn the app in front, so the display is read again once it is
/// done. As the iOS daemon's `prepare_coordinates`, its words
async fn prepare_coordinates(g: &mut Inner, view: Option<&str>) -> Result<(), Failure> {
    let changed = || {
        Failure::preflight(ictl_l10n::tr!(
            "画面已变化或尺寸尚未确认，请在新画面上重试",
            "The display changed or its geometry is unavailable. Retry on the new picture."
        ))
    };
    if let Some(id) = view
        && device(g)?.geometry().id != id
    {
        return Err(changed());
    }
    ensure_unlocked(g).await?;
    let Some(id) = view else { return Ok(()) };
    let dev = device(g)?;
    // the display now ([`AndroidOps::geometry`] is that of the latest read)
    dev.screen().await.map_err(|_| changed())?;
    if dev.geometry().id != id {
        return Err(changed());
    }
    Ok(())
}

/// A tap of `count` touches at `(x, y)` (1: a plain tap), one gesture. The iOS daemon's `tap`, its words
pub(crate) async fn tap(g: &mut Inner, x: f64, y: f64, count: u32, view: Option<&str>) -> Result<String, Failure> {
    if !(1..=MAX_TAP_COUNT).contains(&count) {
        return Err(Failure::preflight(ictl_l10n::trf!(
            "count 要是 1 到 {MAX_TAP_COUNT} 的整数",
            "count must be a whole number from 1 to {MAX_TAP_COUNT}"
        )));
    }
    prepare_coordinates(g, view).await?;
    device(g)?.tap_count((x, y), count).await?;
    let pos = format!("({},{})", fmt_g(x), fmt_g(y));
    let times = if count > 1 { ictl_l10n::trf!(",连点 {count} 下", ", {count} times") } else { String::new() };
    Ok(ictl_l10n::trf!("已点击 {pos}{times}", "Tapped {pos}{times}"))
}

/// The `points` tapped one after the other, one gesture (`iphone_batch`'s `one_gesture`). The iOS daemon's
/// `tap_sequence`, its words
pub(crate) async fn tap_sequence(g: &mut Inner, points: &[(f64, f64)]) -> Result<String, Failure> {
    if points.is_empty() || points.len() > MAX_SEQUENCE_POINTS {
        return Err(Failure::preflight(ictl_l10n::trf!(
            "一个手势要点 1 到 {} 个点",
            "a gesture takes 1 to {} points",
            MAX_SEQUENCE_POINTS
        )));
    }
    prepare_coordinates(g, None).await?;
    device(g)?.tap_sequence(points).await?;
    let n = points.len();
    let list: Vec<String> = points.iter().map(|(x, y)| format!("({},{})", fmt_g(*x), fmt_g(*y))).collect();
    let list = list.join(" ");
    Ok(ictl_l10n::trf!("在一个手势里依次点了 {n} 个点:{list}", "Tapped {n} points in one gesture: {list}"))
}

/// A press at `(x, y)` held `seconds`. The iOS daemon's `long_press`, its words
pub(crate) async fn long_press(
    g: &mut Inner,
    x: f64,
    y: f64,
    seconds: f64,
    view: Option<&str>,
) -> Result<String, Failure> {
    prepare_coordinates(g, view).await?;
    device(g)?.long_press((x, y), seconds).await?;
    let (px, py, s) = (fmt_g(x), fmt_g(y), fmt_g(seconds));
    Ok(ictl_l10n::trf!("已长按 ({px},{py}) {s} 秒", "Long-pressed ({px},{py}) for {s} s"))
}

/// A swipe, held first when the stroke says so. Unless someone watches the screen (they see when it stops), it then
/// waits for the list to stop ([`wait_scrolled`]): a list still scrolling only stops at the next tap, which taps
/// nothing. The read that saw it stop is kept for what follows ([`ictl_behavior::Caches::swiped_tree`]). The iOS
/// daemon's `swipe`, its words
pub(crate) async fn swipe(g: &mut Inner, stroke: Stroke, view: Option<&str>, watched: bool) -> Result<String, Failure> {
    let Stroke { from, to, seconds, hold } = stroke;
    prepare_coordinates(g, view).await?;
    let mut desc = format!("({},{}) → ({},{})", fmt_g(from.0), fmt_g(from.1), fmt_g(to.0), fmt_g(to.1));
    if hold > 0.0 {
        desc = ictl_l10n::trf!("{desc},先按住 {} 秒", "{desc}, held {} s first", fmt_g(hold));
    }
    let (dev, cache) = parts(g)?;
    if hold > 0.0 {
        dev.held_swipe(from, to, hold, seconds).await?;
    } else {
        dev.swipe(from, to, seconds).await?;
    }
    if watched {
        cache.swiped_tree = None;
        return Ok(ictl_l10n::trf!("已滑动 {desc}", "Swiped {desc}"));
    }
    let vertical = (to.1 - from.1).abs() >= (to.0 - from.0).abs();
    let (note, tree) = wait_scrolled(dev, vertical).await;
    cache.swiped_tree = tree.map(|(t, still)| Swiped::now(t, still));
    Ok(ictl_l10n::trf!("已滑动 {desc}{note}", "Swiped {desc}{note}"))
}

/// After a swipe, waits for the list to stop (at most [`SCROLL_SETTLE`]): two reads in a row whose positions along the
/// swipe differ by at most [`STILL_TOLERANCE`]. A note when it didn't stop; a screen with few elements (a game, a map)
/// can't show it and isn't waited for. Also returns the last read, with whether two reads agreed it stood still (the
/// one read of a screen with few elements comes back unconfirmed). The iOS daemon's `wait_scrolled`, its words,
/// without WDA's polling mode
async fn wait_scrolled<S: Surface>(s: &mut S, vertical: bool) -> (String, Option<(Tree, bool)>) {
    let t0 = Instant::now();
    // (stopped, confirmed by two reads, the last read)
    let r: Result<(bool, bool, Tree), Failure> = async {
        let mut prev = s.tree().await?;
        if prev.elements.len() < VISUAL_SETTLE_BELOW {
            return Ok((true, false, prev));
        }
        while t0.elapsed() < SCROLL_SETTLE {
            tokio::time::sleep(SCROLL_POLL).await;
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
        Ok((true, still, tree)) => (String::new(), Some((tree, still))),
        Ok((false, _, _)) => (
            ictl_l10n::trf!(
                "({:.1} 秒后列表还在动,可能还在滚动)",
                " (the list was still moving after {:.1} s, it may still be scrolling)",
                SCROLL_SETTLE.as_secs_f64()
            ),
            None,
        ),
        Err(_) => (String::new(), None),
    }
}

/// Taps the element `target` names ([`run::tap_element`]), the phone unlocked first. Returns the text and whether
/// nothing was tapped (not found, out of range, covered, or the screen changed under a cached tree). As the iOS
/// daemon's `tap_element` (`ictl-daemon/src/tools/input/search.rs`)
pub(crate) async fn tap_element(
    g: &mut Inner,
    target: TapTarget<'_>,
    may_continue: &mut (dyn FnMut() -> bool + Send),
) -> Result<(String, bool), Failure> {
    ensure_unlocked(g).await?;
    let (dev, cache) = parts(g)?;
    run::tap_element(dev, cache, target, may_continue).await
}
