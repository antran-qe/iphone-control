//! Looking at the screen: the element tree, listing elements, waiting for the screen to settle.
//!
//! Ported from the WDA path of `ictl-daemon/src/tools/observe.rs` at commit `46b36f6`. The native (CoreDevice
//! accessibility), HID-only and live-feed branches are left out: a [`Surface`] has one way to read the tree and one
//! to take a picture.
//!
//! The loops time themselves with [`tokio::time::Instant`] where iOS uses `std::time::Instant`: the same clock in
//! a running daemon, and one a paused test clock drives. Cache ages ([`Caches`]) stay on `std::time::Instant`, as
//! on iOS.

use std::sync::Arc;
use std::time::Duration;

use ictl_imaging as imaging;
use ictl_ui::{self as elements, Tree};
use tokio::time::Instant;

use crate::notes::{alert_note, element_data, incomplete_note, middle_is_empty, no_elements_text};
use crate::settle::{
    LOCAL_MOTION, STILL_TOLERANCE, VISUAL_SETTLE_BELOW, VISUAL_STILL, change_text, compare, repeat_text,
};
use crate::surface::{CachedShot, Caches, Failure, Surface};

/// A tree read as a swiped list stopped is where [`settle`] starts comparing, if it is younger than this.
/// Copy of `SWIPED_TREE_FRESH` (`ictl-daemon/src/tools/mod.rs:53` at `46b36f6`)
pub const SWIPED_TREE_FRESH: Duration = Duration::from_secs(1);

/// [`CachedShot::via`] for the pictures these loops keep: where iOS writes `"WDA"` or `"CoreDevice"`, the source
/// of [`Surface::screenshot_png`]. The Android surface takes its screenshots through UiAutomator2
pub const SHOT_VIA: &str = "UiAutomator2";

/// The element tree of the current screen. A cached one no older than `max_age` is used as is (0 = always read
/// again); a fresh read is cached.
///
/// Port of `Daemon::tree` / `Daemon::tree_with_source` (`ictl-daemon/src/tools/observe.rs:7` and `:12`, commit
/// `46b36f6`), WDA path. The native and unavailable routes are left out.
pub async fn tree<S: Surface>(s: &mut S, c: &mut Caches, max_age: Duration) -> Result<Tree, Failure> {
    tree_with_source(s, c, max_age).await.map(|(tree, _)| tree)
}

/// Like [`tree`], also returning whether the tree came from the cache (`true`) or a fresh read (`false`).
///
/// Port of `Daemon::tree_with_source` (`ictl-daemon/src/tools/observe.rs:12`, commit `46b36f6`), WDA path.
pub(crate) async fn tree_with_source<S: Surface>(
    s: &mut S,
    c: &mut Caches,
    max_age: Duration,
) -> Result<(Tree, bool), Failure> {
    if !max_age.is_zero()
        && let Some((t, tree)) = &c.elements
        && t.elapsed() <= max_age
    {
        let tree = tree.clone();
        c.seen.saw_tree(&tree);
        return Ok((tree, true));
    }
    let tree = s.tree().await?;
    c.elements = Some((std::time::Instant::now(), tree.clone()));
    c.seen.saw_tree(&tree);
    Ok((tree, false))
}

/// The elements on screen as text lines and as data, narrowed by `filter` and cut at `limit`.
///
/// Port of `Daemon::list_elements` (`ictl-daemon/src/tools/observe.rs:56`, commit `46b36f6`). Left out: the lock
/// check (`keep_locked`) and `ensure_unlocked`, which the daemon does before calling this; and WDA's own
/// `snapshot_note`, so the note after the list is [`incomplete_note`] only (`Daemon::snapshot_note`, `:113`).
pub async fn list_elements<S: Surface>(
    s: &mut S,
    c: &mut Caches,
    filter: &str,
    limit: usize,
    max_age: Duration,
) -> Result<(String, ictl_protocol::Data), Failure> {
    let tree = tree(s, c, max_age).await?;
    let els = &tree.elements;
    let shown: Vec<&elements::Element> =
        if filter.is_empty() { els.iter().collect() } else { elements::filter(els, filter) };
    let lines: Vec<_> = shown.iter().take(limit).map(|e| e.describe()).collect();
    let matched_count = shown.len();
    let truncated = matched_count > limit;
    let data = ictl_protocol::Data::Elements {
        elements: shown.iter().take(limit).map(|e| element_data(e)).collect(),
        matched_count: Some(matched_count),
        truncated: Some(truncated),
        incomplete: tree.incomplete.then_some(true),
        incomplete_reason: tree.incomplete_reason.map(|r| r.as_str().to_owned()),
    };
    let more = if truncated {
        ictl_l10n::trf!(
            "\n……另有 {} 个未列出,可用 filter 缩小范围",
            "\n…{} more not listed, narrow it down with filter",
            shown.len() - limit
        )
    } else {
        String::new()
    };
    let limited = incomplete_note(&tree).map(|n| format!("\n{n}")).unwrap_or_default();
    Ok((if lines.is_empty() { no_elements_text(filter, els.len()) } else { lines.join("\n") } + &more + &limited, data))
}

/// Wait for the screen to settle, at most `max`:
/// - a screen with a tree: two reads in a row agree and show no spinner;
/// - a screen with few elements (a game, a map, whose changes don't show in the tree): two pictures in a row
///   are nearly the same.
///
/// An alert on screen is mentioned in the result, and so is whether the screen changed since
/// [`Caches::before_action`]. The settled tree is recorded in [`Caches::seen`] and cached in [`Caches::elements`].
///
/// Port of `Daemon::settle` (`ictl-daemon/src/tools/observe.rs:128`, commit `46b36f6`), WDA path. Left out: the
/// native route (`settle_native`, its `swiped_snap` seed), the HID/unavailable route, and WDA's
/// `begin_polling`/`end_polling` (a WDA setting that skips its idle wait while polling).
pub async fn settle<S: Surface>(s: &mut S, c: &mut Caches, max: Duration) -> Result<String, Failure> {
    let t0 = Instant::now();
    // a starting point only, confirmed or not: it still has to be read the same again
    let seed = c.swiped_tree.take().filter(|s| s.at.elapsed() < SWIPED_TREE_FRESH).map(|s| s.read);
    let (msg, settled, tree) = match poll_stable(s, t0, max, seed).await? {
        Polled::FewElements(first) => {
            // few elements: judge by the picture
            let note = alert_note(&first);
            let msg = settle_visually(s, c, t0, max).await?;
            let change = change_note(s, c, None).await;
            return Ok(msg + &change + &note);
        }
        Polled::Done { msg, settled, tree } => (msg, settled, tree),
    };
    let note = alert_note(&tree);
    // a spinner the app draws itself is not in the tree, so a settled tree may still be loading. A loading page
    // is empty in the middle: only then look at the picture once more (about 0.5 s)
    let msg = if settled {
        let height = match tree.screen {
            Some(sz) => sz.height,
            None => s.screen().await?.height,
        };
        if middle_is_empty(&tree, height) { msg + &motion_note(s, c).await } else { msg }
    } else {
        msg
    };
    let change = change_note(s, c, Some(&tree)).await;
    c.seen.saw_tree(&tree);
    // a then=elements right after uses this tree
    c.elements = Some((std::time::Instant::now(), tree));
    Ok(msg + &change + &note)
}

/// What polling the tree found
enum Polled {
    /// Too few elements (a game, a map): the tree can't show the screen changing, look at the picture
    FewElements(Tree),
    Done {
        msg: String,
        /// Really settled (not given up at `max`)
        settled: bool,
        tree: Tree,
    },
}

/// Read the tree until two reads in a row agree (positions within [`STILL_TOLERANCE`], no spinner) or `max` runs
/// out. When the first read has few elements, returns it for the caller to judge the picture instead.
/// No request is abandoned midway: one dropped still runs on the device, and later ones queue behind it.
///
/// Port of `poll_stable` (`ictl-daemon/src/tools/observe.rs:605`, commit `46b36f6`). iOS reads WDA's view once
/// and parses every read with it; a [`Surface::tree`] read is already placed on the screen.
async fn poll_stable<S: Surface>(s: &mut S, t0: Instant, max: Duration, seed: Option<Tree>) -> Result<Polled, Failure> {
    let first = match seed {
        Some(t) => t,
        None => s.tree().await?,
    };
    if first.elements.len() < VISUAL_SETTLE_BELOW {
        return Ok(Polled::FewElements(first));
    }
    let mut prev = first;
    let (msg, settled) = loop {
        if t0.elapsed() >= max {
            let msg = if prev.loading {
                ictl_l10n::trf!(
                    "{:.1} 秒内页面一直在加载(有加载圈),按最后的状态返回;要等结果出来用 iphone_wait_for",
                    "The page kept loading for {:.1} s (spinner shown), returning the last state; to wait for the result use iphone_wait_for",
                    max.as_secs_f64()
                )
            } else {
                ictl_l10n::trf!(
                    "{:.1} 秒内界面一直在变(可能有动画),按最后的状态返回",
                    "The screen kept changing for {:.1} s (perhaps an animation), returning the last state",
                    max.as_secs_f64()
                )
            };
            break (msg, false);
        }
        // a tree read itself takes about 0.2 s, no need to wait longer between two
        tokio::time::sleep(Duration::from_millis(30)).await;
        let cur = s.tree().await?;
        let same = cur.close_to(&prev, STILL_TOLERANCE);
        prev = cur;
        if same && !prev.loading {
            let msg = ictl_l10n::trf!("界面已稳定({:.1} 秒)", "Screen settled ({:.1} s)", t0.elapsed().as_secs_f64());
            break (msg, true);
        }
    };
    Ok(Polled::Done { msg, settled, tree: prev })
}

/// Take one picture and its motion thumbnail. With `cache`, keep the decoded picture in [`Caches::screenshot`] for
/// an immediately following `then=screenshot` (`motion_note` passes `false`: a frame caught mid-loading is never
/// reused).
///
/// Port of `Daemon::capture_thumb` (`ictl-daemon/src/tools/observe.rs:210`, commit `46b36f6`); the picture comes
/// from [`Surface::screenshot_png`] where iOS's `raw_png` picks WDA or CoreDevice.
async fn capture_thumb<S: Surface>(s: &mut S, c: &mut Caches, cache: bool) -> Result<Vec<u8>, Failure> {
    let png = s.screenshot_png().await?;
    let captured_at = std::time::Instant::now();
    if cache {
        let png_len = png.len();
        let (img, thumb) = decode_with_thumb(png).await?;
        c.screenshot =
            Some(CachedShot { at: captured_at, img: Arc::new(img), thumb: thumb.clone(), png_len, via: SHOT_VIA });
        Ok(thumb)
    } else {
        thumbnail(Arc::new(png)).await
    }
}

/// After an action, once the screen settled: whether it changed since [`Caches::before_action`], as the note
/// after the settle result. `tree` is the settled tree (None when the picture was judged, using the recorded
/// thumbnail). When only a picture was taken before the action, take one now to compare (about 0.3 s); when
/// nothing was seen before, say nothing.
///
/// Port of `Daemon::change_note` (`ictl-daemon/src/tools/observe.rs:232`, commit `46b36f6`).
async fn change_note<S: Surface>(s: &mut S, c: &mut Caches, tree: Option<&Tree>) -> String {
    let Some(before) = c.before_action.take() else { return String::new() };
    let mut thumb = c.seen.thumb.clone();
    if before.tree.as_ref().zip(tree).is_none()
        && before.thumb.is_some()
        && thumb.is_none()
        && let Ok(t) = capture_thumb(s, c, true).await
    {
        c.seen.saw_thumb(t.clone());
        thumb = Some(t);
    }
    let change = compare(&before, tree, thumb.as_deref());
    let n = c.repeats.settled(change);
    change_text(change) + &repeat_text(n)
}

/// Wait until two pictures in a row are nearly the same, at most until `t0 + max`.
///
/// Port of `Daemon::settle_visually` (`ictl-daemon/src/tools/observe.rs:256`, commit `46b36f6`) without the live
/// HEVC feed branch.
async fn settle_visually<S: Surface>(s: &mut S, c: &mut Caches, t0: Instant, max: Duration) -> Result<String, Failure> {
    let deadline = t0 + max;
    let mut prev: Option<Vec<u8>> = None;
    loop {
        let cur = capture_thumb(s, c, true).await?;
        // the last picture is the screen after the action: compared with before it (`change_note`), and the
        // "before" of the next action
        c.seen.saw_thumb(cur.clone());
        if let Some(p) = &prev {
            let m = imaging::thumb_motion(p, &cur);
            if m.mean < VISUAL_STILL {
                let local = if m.max_tile >= LOCAL_MOTION && imaging::mostly_blank(&cur) {
                    ictl_l10n::tr!(
                        ";但有一小块还在动(可能是加载圈或小动画),内容可能还没加载完,要等结果用 iphone_wait_for 或稍后再截图",
                        "; but a small area is still moving (perhaps a spinner or a small animation), content may still be loading; to wait for a result use iphone_wait_for or take a screenshot later"
                    )
                } else {
                    ""
                };
                return Ok(ictl_l10n::trf!(
                    "画面已静止({:.1} 秒){local}",
                    "Picture still ({:.1} s){local}",
                    t0.elapsed().as_secs_f64()
                ));
            }
        }
        // no time left for one more picture (about 0.2 s) and a pause before comparing
        if deadline.saturating_duration_since(Instant::now()) < Duration::from_millis(300) {
            return Ok(ictl_l10n::trf!(
                "{:.1} 秒内画面一直在动,按最后的状态返回",
                "The picture kept moving for {:.1} s, returning the last state",
                max.as_secs_f64()
            ));
        }
        prev = Some(cur);
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

/// Look at two pictures a moment apart: a note when the picture is still moving on a mostly blank screen, else
/// an empty string.
///
/// Port of `Daemon::motion_note` (`ictl-daemon/src/tools/observe.rs:312`, commit `46b36f6`) without the live HEVC
/// feed branch.
async fn motion_note<S: Surface>(s: &mut S, c: &mut Caches) -> String {
    let moving_msg = || {
        ictl_l10n::tr!(
            ";但画面中间是空的、还有东西在动(可能还在加载),要等结果用 iphone_wait_for 或稍后再截图",
            "; but the middle of the screen is empty and something is still moving (perhaps still loading); to wait for a result use iphone_wait_for or take a screenshot later"
        )
        .into()
    };
    let mut thumbs = Vec::new();
    for i in 0..2 {
        if i > 0 {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        let Ok(t) = capture_thumb(s, c, false).await else { return String::new() };
        thumbs.push(t);
    }
    let m = imaging::thumb_motion(&thumbs[0], &thumbs[1]);
    if (m.mean >= VISUAL_STILL || m.max_tile >= LOCAL_MOTION) && imaging::mostly_blank(&thumbs[1]) {
        moving_msg()
    } else {
        String::new()
    }
}

/// The thumbnail for judging motion. Decoding is CPU work, done on a blocking thread.
///
/// Copy of `thumbnail` (`ictl-daemon/src/tools/mod.rs:635`, commit `46b36f6`), its errors as [`Failure::msg`]
async fn thumbnail(png: Arc<Vec<u8>>) -> Result<Vec<u8>, Failure> {
    // the blocking thread has no request language: take it along (a decode error goes back to the caller)
    let lang = ictl_l10n::lang();
    tokio::task::spawn_blocking(move || ictl_l10n::with_lang(lang, || imaging::thumbnail(&png)))
        .await
        .map_err(|e| Failure::msg(ictl_l10n::trf!("图像处理任务异常：{e}", "Image processing task failed: {e}")))?
        .map_err(Failure::msg)
}

/// Decode a settled picture once on a blocking thread: the decoded image (kept for a following `then=screenshot`)
/// and its motion thumbnail.
///
/// Copy of `decode_with_thumb` (`ictl-daemon/src/tools/mod.rs:646`, commit `46b36f6`), its errors as
/// [`Failure::msg`]
async fn decode_with_thumb(png: Vec<u8>) -> Result<(imaging::DecodedImage, Vec<u8>), Failure> {
    let lang = ictl_l10n::lang();
    tokio::task::spawn_blocking(move || ictl_l10n::with_lang(lang, || imaging::decode_with_thumb(&png)))
        .await
        .map_err(|e| Failure::msg(ictl_l10n::trf!("图像处理任务异常：{e}", "Image processing task failed: {e}")))?
        .map_err(Failure::msg)
}
