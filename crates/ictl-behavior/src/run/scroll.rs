//! Collecting the text of a list as it scrolls, keeping the last viewport for a following action.
//!
//! Ported from the WDA path of `ictl-daemon/src/tools/scroll.rs` at commit `46b36f6`. The decisions (which rows are
//! new, when to stop, what `until` matches) are the copied [`crate::scroll`] functions; the swipes are the scroll
//! search's ([`super::tap`]). Left out: `ensure_unlocked`, which the daemon does before calling this, and the native
//! route's overlay walk at the end.

use std::time::Duration;

use ictl_protocol::{Data, ElementData, ScrollCollect, ScrollMatch, ScrollRow, ScrollStop};
use ictl_ui::TapPoint;

use super::observe;
use super::tap::search_scroll;
use crate::notes::{element_data, incomplete_note};
use crate::scroll::{new_rows, stop_reason, unchanged_viewport, visible_match, visible_page};
use crate::surface::{Caches, Failure, Surface};

/// Collect the visible rows of a list, swiping `scan.down` between viewports, until `scan.until` shows, `scan.limit`
/// rows matching `scan.filter` were collected, the list stops moving, `scan.max_scrolls` swipes were made, or
/// `may_continue` says to stop (the task was paused or the caller went away). Returns the text (the rows, one a line)
/// and [`Data::ScrollCollection`]; the last viewport stays cached in [`Caches::elements`].
///
/// An `x` outside the screen is refused before anything is read or sent ([`Failure::preflight`]). A failed swipe is
/// returned as it is, its delivery kept, and never sent again.
///
/// Port of `Daemon::scroll_collect` (`ictl-daemon/src/tools/scroll.rs:8`, commit `46b36f6`), WDA path. Left out:
/// `ensure_unlocked`, which the daemon does before calling this; the native route's overlay walk once scrolling ends
/// (`with_overlays_or`, `last_screen`): a [`Surface::tree`] read is the whole screen. `snapshot_note` is
/// [`incomplete_note`] only, as in [`super::list_elements`]. `may_continue` is `Send` so that the future is.
pub async fn scroll_collect<S: Surface>(
    s: &mut S,
    c: &mut Caches,
    scan: &ScrollCollect,
    mut may_continue: impl FnMut() -> bool + Send,
) -> Result<(String, Data), Failure> {
    if let Some(x) = scan.x {
        let width = s.screen().await.map_err(Failure::preflight)?.width;
        if !x.is_finite() || x < 0.0 || x > width {
            return Err(Failure::preflight(ictl_l10n::trf!(
                "x 必须在 0 到屏幕宽度（{} 点）之间，什么都没做",
                "x must be between 0 and the screen's width ({} points); nothing was done",
                width
            )));
        }
    }
    let filter = scan.filter.to_lowercase();
    let until = scan.until.to_lowercase();
    let limit = scan.limit;
    let mut tree = observe::tree(s, c, Duration::ZERO).await?;
    let mut previous = None;
    let mut rows = Vec::new();
    let mut lines = Vec::new();
    let mut scrolls = 0;
    loop {
        let matched_found = {
            let page = visible_page(&tree, scan.down);
            let before = previous.as_ref().map(|t| visible_page(t, scan.down)).unwrap_or_default();
            for e in new_rows(&before, &page).into_iter().filter(|e| e.matches_filter(&filter)).take(limit - rows.len())
            {
                lines.push(e.describe_text());
                rows.push(ScrollRow {
                    kind: e.kind.clone(),
                    label: e.label.clone(),
                    name: e.name.clone(),
                    value: e.value.clone(),
                });
            }
            visible_match(&page, &until).is_some()
        };
        let end = previous.as_ref().is_some_and(|p| unchanged_viewport(p, &tree));
        if let Some(reason) = stop_reason(matched_found, rows.len() == limit, end, scrolls == scan.max_scrolls)
            .or_else(|| (!may_continue()).then_some(ScrollStop::Interrupted))
        {
            let final_page = visible_page(&tree, scan.down);
            let matched = visible_match(&final_page, &until);
            let why = match reason {
                ScrollStop::Interrupted => ictl_l10n::tr!("滚动已中断", "collection interrupted"),
                ScrollStop::Found => ictl_l10n::tr!("找到目标", "found the target"),
                ScrollStop::End => {
                    ictl_l10n::tr!("滚动后可见内容没有变化", "visible content stayed the same after scrolling")
                }
                ScrollStop::Limit => ictl_l10n::tr!("已达到行数上限", "row limit reached"),
                ScrollStop::MaxScrolls => ictl_l10n::tr!("已达到滚动次数上限", "scroll limit reached"),
                ScrollStop::Unknown => ictl_l10n::tr!("滚动已停止", "scrolling stopped"),
            };
            let n = rows.len();
            let mut text = ictl_l10n::trf!(
                "滑动 {scrolls} 次，收集 {n} 行，{why}",
                "Scrolled {scrolls} times, collected {n} rows, {why}"
            );
            let matched = matched.map(|e| {
                let point = match tree.tap_point(e) {
                    TapPoint::Center(p) | TapPoint::Moved { at: p, .. } => p,
                    TapPoint::Covered { .. } => unreachable!("visible_page excludes covered rows"),
                };
                text += &format!("\n{} @({},{})", e.describe_text(), point.0, point.1);
                let r = e.visible;
                let element = ElementData { x: r.x, y: r.y, width: r.w, height: r.h, ..element_data(e) };
                Box::new(ScrollMatch { element, point })
            });
            for line in lines {
                text.push('\n');
                text.push_str(&line);
            }
            text += &incomplete_note(&tree).map(|n| format!("\n{n}")).unwrap_or_default();
            return Ok((text, Data::ScrollCollection { stop_reason: reason, scrolls, rows, matched }));
        }
        previous = Some(tree);
        tree = search_scroll(s, c, scan.down, scan.x).await?;
        scrolls += 1;
    }
}
