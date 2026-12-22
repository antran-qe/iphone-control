//! The element tree's tools: listing the elements, waiting for the screen to settle or for a text, collecting a list
//! as it scrolls. The loops are `ictl_behavior::run`'s, ported from the iOS daemon's `tools/observe.rs` and
//! `tools/scroll.rs`; what the iOS daemon does around them is here: the lock screen first, a look for someone who
//! only watches, and `x` off the edges where a swipe is the system's back gesture.

use std::time::Duration;

use ictl_behavior::{Failure, Surface, run};
use ictl_imaging::fmt_g;
use ictl_protocol::{Data, ElementSelector, ScrollCollect};

use super::{device, parts};
use crate::core::Inner;
use crate::unlock::{ensure_unlocked, ensure_unlocked_for_look};

/// How far from the left and right edges a scroll collection swipes, in dp: with gesture navigation a swipe from an
/// edge is the system's back gesture, not a scroll
pub(crate) const EDGE_MARGIN: f64 = 24.0;

/// The elements on screen, narrowed by `filter` and cut at `limit` ([`run::list_elements`]). `keep_locked`: someone
/// who only watches, for whom the phone isn't unlocked: refused while it is locked. As the iOS daemon's
/// `list_elements` (`ictl-daemon/src/tools/observe.rs`)
pub(crate) async fn list_elements(
    g: &mut Inner,
    filter: &str,
    limit: usize,
    max_age: Duration,
    keep_locked: bool,
) -> Result<(String, Data), Failure> {
    if keep_locked {
        // only looking (a read-only viewer): the phone isn't unlocked for it
        if device(g)?.lock_state().await?.locked {
            g.unlock.unlocked_at = None;
            return Err(Failure::msg(ictl_l10n::tr!(
                "手机锁着：只看不操作时不会替你解锁",
                "The phone is locked: it isn't unlocked for someone who only watches"
            )));
        }
    } else {
        ensure_unlocked_for_look(g).await?;
    }
    let (dev, cache) = parts(g)?;
    run::list_elements(dev, cache, filter, limit, max_age).await
}

/// Waits for the screen to settle, at most `max` ([`run::settle`]). Like the iOS daemon's, it doesn't unlock
pub(crate) async fn settle(g: &mut Inner, max: Duration) -> Result<String, Failure> {
    let (dev, cache) = parts(g)?;
    run::settle(dev, cache, max).await
}

/// Waits for `text` (or the `selector`'s match) to show, or with `disappeared` to be gone, at most `timeout`
/// ([`run::wait_for`]); the phone unlocked first, as the iOS daemon's `wait_for` (`ictl-daemon/src/tools/observe.rs`)
pub(crate) async fn wait_for(
    g: &mut Inner,
    text: &str,
    selector: &ElementSelector,
    timeout: Duration,
    disappeared: bool,
    may_continue: &mut (dyn FnMut() -> bool + Send),
) -> Result<String, Failure> {
    ensure_unlocked_for_look(g).await?;
    let dev = device(g)?;
    run::wait_for(dev, text, selector, timeout, disappeared, may_continue).await
}

/// Collects a list's rows as it scrolls ([`run::scroll_collect`]), the phone unlocked first, as the iOS daemon's
/// `scroll_collect` (`ictl-daemon/src/tools/scroll.rs`). An `x` off the screen is refused with its words; one nearer
/// an edge than [`EDGE_MARGIN`] is moved to it, and the answer says so
pub(crate) async fn scroll_collect(
    g: &mut Inner,
    scan: &ScrollCollect,
    may_continue: impl FnMut() -> bool + Send,
) -> Result<(String, Data), Failure> {
    ensure_unlocked(g).await?;
    let (dev, cache) = parts(g)?;
    let mut scan = scan.clone();
    let mut note = String::new();
    if let Some(x) = scan.x {
        let width = dev.screen().await.map_err(Failure::preflight)?.width;
        if !x.is_finite() || x < 0.0 || x > width {
            return Err(Failure::preflight(ictl_l10n::trf!(
                "x 必须在 0 到屏幕宽度（{} 点）之间，什么都没做",
                "x must be between 0 and the screen's width ({} points); nothing was done",
                width
            )));
        }
        let kept = if width > 2.0 * EDGE_MARGIN { x.clamp(EDGE_MARGIN, width - EDGE_MARGIN) } else { width / 2.0 };
        if kept != x {
            scan.x = Some(kept);
            note = ictl_l10n::trf!(
                "\n注意:x={} 离屏幕边缘太近(手势导航时从边缘滑动是返回手势),改在 x={} 滑动",
                "\nNote: x={} is too close to the screen's edge, where a swipe is the back gesture with gesture navigation; swiped at x={} instead",
                fmt_g(x),
                fmt_g(kept)
            );
        }
    }
    let (text, data) = run::scroll_collect(dev, cache, &scan, may_continue).await?;
    Ok((text + &note, data))
}
