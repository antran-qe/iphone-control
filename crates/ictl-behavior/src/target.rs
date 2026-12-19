//! Tap-by-text target decisions copied from `ictl-daemon/src/tools/input/search.rs`: where the target is, whether a
//! scroll search has reached it, the search stroke, and when a tap built from an earlier tree is refused. The
//! `Daemon::tap_element` loop, `ref_of` (which needs `ictl_ax::node::ElementRef`) and the rest of `search.rs` are not
//! copied.

use std::time::{Duration, Instant};

use ictl_ui::{self as elements, ScreenSize, TapPoint, Tree};

/// 边滑边找时每次滑多久：1 秒的慢滑停下时几乎没有惯性，内容移动和手指移动差不多（iPhone 12 mini 设置首页：
/// 手指移 300 点，0.3 秒滚了 618 点，0.6 秒 420 点，1 秒 282 点；W3C 在抬起前停一下也去不掉惯性）
pub const SEARCH_SWIPE_SECONDS: f64 = 1.0;

/// 边滑边找找到之后、点之前，隔这么久再读一次，看要点的那个是不是还在原处（[`target_at_rest`]）
pub const TARGET_REST_GAP: Duration = Duration::from_millis(250);
/// 最多等这么久让它停在原处；到时照样点最后一次读到的位置
pub const TARGET_REST_MAX: Duration = Duration::from_millis(2000);

/// 要点的那个匹配（按 [`elements::find_matching`] 的第 `index` 个）在哪里：中心和大小
pub fn target_place(tree: &Tree, sel: elements::Selector<'_>, index: usize) -> Option<((i64, i64), (i64, i64))> {
    elements::find_matching(&tree.elements, sel).get(index).map(|e| (e.center, e.size))
}

/// 边滑边找停下时用的是 [`STILL_TOLERANCE`](crate::settle::STILL_TOLERANCE)（两次读之间动了不超过 3 点就算停了），列表减速的尾巴还在挪的时候也算；
/// 这时点下去只让列表停住，点不到要点的那个，却照样报「已点击」（真机 iOS 27.2.1，设置里带 scroll 点「隐私与安全」：
/// 6 次只进去 1 次；先停 2 秒再点 4 次进去 3 次）。所以点之前再读（`read`，隔 `gap`，用的是 [`TARGET_REST_GAP`]），
/// 直到它连着两次在同一个地方，最多 `max`（[`TARGET_REST_MAX`]）；返回最后读到的树。读失败了、它不见了就不再等，
/// 用手上最新的那棵
pub async fn target_at_rest(
    mut tree: Tree,
    (sel, index): (elements::Selector<'_>, usize),
    (gap, max): (Duration, Duration),
    mut read: impl AsyncFnMut() -> Option<Tree>,
) -> Tree {
    let t0 = Instant::now();
    while t0.elapsed() < max {
        let Some(was) = target_place(&tree, sel, index) else { break };
        tokio::time::sleep(gap).await;
        let Some(next) = read().await else { break };
        let still = target_place(&next, sel, index) == Some(was);
        tree = next;
        if still {
            break;
        }
    }
    tree
}

/// 边滑边找时算找到了：有匹配，而且要点的那个没有被整个盖住（停在底部工具栏、悬浮栏下面的还要再滑一下）。
/// index 超出匹配个数也算找到：滑下去不会让序号变得更有意义，交给后面照常报
fn reachable_in(tree: &Tree, matches: &[&elements::Element], index: usize) -> bool {
    match matches.get(index) {
        Some(e) => !matches!(tree.tap_point(e), TapPoint::Covered { .. }),
        None => !matches.is_empty(),
    }
}

/// 有能点到的匹配，按 [`elements::find_matching`]：没有文字完全相同的就算包含它的
pub fn reachable(tree: &Tree, sel: elements::Selector<'_>, index: usize) -> bool {
    reachable_in(tree, &elements::find_matching(&tree.elements, sel), index)
}

/// 有能点到的、文字（标签或名字）完全相同的匹配。边滑边找只在这时停下：当前屏只有包含它的（找「App」时的
/// 「Apple账户」）不算，要找的多半在后面；当 `mode == Contains` 或 `text` 为空时任意匹配即停
pub fn reachable_exact(tree: &Tree, sel: elements::Selector<'_>, index: usize) -> bool {
    let exact_sel = match sel.mode {
        elements::MatchMode::Contains => sel,
        elements::MatchMode::Auto | elements::MatchMode::Exact => {
            elements::Selector { mode: elements::MatchMode::Exact, ..sel }
        }
    };
    reachable_in(tree, &elements::find_matching(&tree.elements, exact_sel), index)
}

/// 边滑边找的一次滑动：屏幕正中，竖着滑 35% 屏高（前后两屏有重叠，不会漏过一行）。`down` 看下面的内容，手指往上
pub fn search_stroke(width: f64, height: f64, down: bool) -> ((f64, f64), (f64, f64)) {
    let x = (width / 2.0).round();
    let (low, high) = ((height * 0.68).round(), (height * 0.33).round());
    if down { ((x, low), (x, high)) } else { ((x, high), (x, low)) }
}

/// Why a tap derived from an earlier tree was refused right before sending input
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetDrift {
    OutOfBounds,
    OrientationChanged,
    ForegroundChanged,
}

impl TargetDrift {
    pub fn message(self) -> String {
        match self {
            Self::OutOfBounds => ictl_l10n::tr!(
                "目标坐标超出了当前屏幕范围,没有点;请重新读界面或截图确认",
                "Target coordinates are outside the screen, not tapped; read the screen or take a screenshot again"
            ),
            Self::OrientationChanged => ictl_l10n::tr!(
                "点击前屏幕方向刚发生变化,没有点;请重新读界面或截图后再点",
                "The screen orientation changed before tapping, not tapped; read the screen or take a screenshot and try again"
            ),
            Self::ForegroundChanged => ictl_l10n::tr!(
                "点击前前台 App 刚发生变化,没有点;请先截图或读界面确认当前页面",
                "The foreground app changed before tapping, not tapped; take a screenshot or list elements to inspect the new screen"
            ),
        }
        .to_owned()
    }
}

pub fn target_context_drift(
    tree_screen: Option<ScreenSize>,
    point: (f64, f64),
    current_landscape: Option<bool>,
    tree_pid: Option<i64>,
    current_pid: Option<i64>,
    tree_bundle: Option<&str>,
    current_bundle: Option<&str>,
) -> Option<TargetDrift> {
    if let (Some(expected), Some(actual)) = (tree_pid, current_pid)
        && expected != actual
    {
        return Some(TargetDrift::ForegroundChanged);
    }
    if let (Some(expected), Some(actual)) = (tree_bundle, current_bundle)
        && !expected.is_empty()
        && !actual.is_empty()
        && expected != actual
    {
        return Some(TargetDrift::ForegroundChanged);
    }
    if let Some(screen) = tree_screen {
        if let Some(land) = current_landscape
            && (screen.width - screen.height).abs() > 1.0
            && (screen.width > screen.height) != land
        {
            return Some(TargetDrift::OrientationChanged);
        }
        if !(point.0.is_finite()
            && point.1.is_finite()
            && point.0 >= 0.0
            && point.1 >= 0.0
            && point.0 <= screen.width
            && point.1 <= screen.height)
        {
            return Some(TargetDrift::OutOfBounds);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings' list with 「隐私与安全」 at `y` (its center), between two other rows
    fn settings_at(y: f64) -> Tree {
        let row = |label: &str, y: f64| {
            format!(
                r#"<XCUIElementTypeButton type="XCUIElementTypeButton" name="{label}" label="{label}" x="20" y="{}" width="400" height="51"/>"#,
                y - 25.5
            )
        };
        let rows = [row("SOS紧急联络", y - 52.0), row("隐私与安全", y), row("钱包与Apple Pay", y + 86.0)].concat();
        let xml = format!(
            r#"<XCUIElementTypeApplication type="XCUIElementTypeApplication" name="设置" label="设置" x="0" y="0" width="440" height="956"><XCUIElementTypeTable type="XCUIElementTypeTable" x="0" y="0" width="440" height="956">{rows}</XCUIElementTypeTable></XCUIElementTypeApplication>"#
        );
        elements::parse_tree(&xml, ScreenSize { width: 440.0, height: 956.0 })
    }

    /// What [`target_at_rest`] read (how many times) and where it left the target, the reads coming from `ys` (None:
    /// a failed read)
    async fn rest_from(first: f64, ys: &[Option<f64>]) -> (usize, Option<i64>) {
        let mut reads = ys.iter().copied();
        let mut n = 0;
        let pace = (Duration::from_millis(1), Duration::from_millis(200));
        let tree =
            target_at_rest(settings_at(first), (elements::Selector::text("隐私与安全"), 0), pace, async || {
                n += 1;
                reads.next().flatten().map(settings_at)
            })
            .await;
        (n, target_place(&tree, elements::Selector::text("隐私与安全"), 0).map(|(c, _)| c.1))
    }

    /// Found by scrolling, the row is tapped only once it is where it was a read before: a list still creeping by a
    /// point or two counts as stopped for the scroll search, and a tap on it only stops it (Settings, iOS 27.2.1)
    #[tokio::test]
    async fn a_target_found_by_scrolling_is_tapped_at_rest() {
        // creeping 846 → 831, then still: tapped where it stopped
        let creeping = [846.0, 840.0, 836.0, 833.0, 831.0, 831.0].map(Some);
        assert_eq!(rest_from(850.0, &creeping).await, (6, Some(831)));
        // already at rest: one more read
        assert_eq!(rest_from(831.0, &[Some(831.0)]).await, (1, Some(831)));
        // a failed read: tapped where last seen
        assert_eq!(rest_from(840.0, &[Some(836.0), None]).await, (2, Some(836)));
        // gone from the screen (the list went on past it): no more waiting
        assert_eq!(rest_from(840.0, &[Some(-200.0), Some(-200.0)]).await, (1, None));
    }

    /// A list that never settles is waited for no longer than the limit
    #[tokio::test]
    async fn a_target_that_never_settles_is_waited_for_a_while_only() {
        let moving: Vec<_> = (0..10_000).map(|i| Some(800.0 - i as f64)).collect();
        let t0 = Instant::now();
        let (n, _) = rest_from(801.0, &moving).await;
        assert!((2..10_000).contains(&n), "{n}");
        assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
    }

    #[test]
    fn target_context_drift_detects_foreground_orientation_and_bounds() {
        let portrait = Some(ScreenSize { width: 430.0, height: 932.0 });
        assert_eq!(target_context_drift(portrait, (215.0, 466.0), Some(false), Some(100), Some(100), None, None), None);
        // unknown live probes don't block taps
        assert_eq!(target_context_drift(portrait, (215.0, 466.0), None, Some(100), None, None, None), None);
        // foreground app switched between tree read and tap (native PID)
        assert_eq!(
            target_context_drift(portrait, (215.0, 466.0), Some(false), Some(100), Some(200), None, None),
            Some(TargetDrift::ForegroundChanged)
        );
        // foreground app switched between cached WDA tree read and tap (bundle ID)
        assert_eq!(
            target_context_drift(
                portrait,
                (215.0, 466.0),
                Some(false),
                None,
                None,
                Some("com.apple.Preferences"),
                Some("com.apple.Preferences"),
            ),
            None
        );
        assert_eq!(
            target_context_drift(
                portrait,
                (215.0, 466.0),
                Some(false),
                None,
                None,
                Some("com.apple.Preferences"),
                Some("com.apple.mobilesafari"),
            ),
            Some(TargetDrift::ForegroundChanged)
        );
        // phone rotated from portrait to landscape before tap
        assert_eq!(
            target_context_drift(portrait, (215.0, 466.0), Some(true), Some(100), Some(100), None, None),
            Some(TargetDrift::OrientationChanged)
        );
        // point outside screen bounds
        assert_eq!(
            target_context_drift(portrait, (500.0, 100.0), Some(false), Some(100), Some(100), None, None),
            Some(TargetDrift::OutOfBounds)
        );
        assert_eq!(
            target_context_drift(portrait, (f64::NAN, 100.0), Some(false), Some(100), Some(100), None, None),
            Some(TargetDrift::OutOfBounds)
        );
    }

    /// 边滑边找只在文字完全相同时停下：找「App」时屏幕上只有「Apple账户」，包含它但不算找到，要接着滑
    #[test]
    fn a_scroll_search_stops_only_on_an_exact_match() {
        let row = |label: &str, y: u32| {
            format!(
                r#"<XCUIElementTypeButton type="XCUIElementTypeButton" label="{label}" name="{label}" x="20" y="{y}" width="390" height="52"/>"#
            )
        };
        let xml = |rows: &str| {
            format!(
                r#"<XCUIElementTypeApplication type="XCUIElementTypeApplication" x="0" y="0" width="430" height="932"><XCUIElementTypeWindow type="XCUIElementTypeWindow" x="0" y="0" width="430" height="932">{rows}</XCUIElementTypeWindow></XCUIElementTypeApplication>"#
            )
        };
        let screen = ScreenSize { width: 430.0, height: 932.0 };
        let top = elements::parse_tree(&xml(&row("Apple账户、iCloud+等", 200)), screen);
        assert!(reachable(&top, elements::Selector::text("App"), 0), "a row that contains it");
        assert!(!reachable_exact(&top, elements::Selector::text("App"), 0), "but not the one asked for");
        let bottom = elements::parse_tree(&xml(&(row("钱包与 Apple Pay", 300) + &row("App", 600))), screen);
        assert!(reachable_exact(&bottom, elements::Selector::text("App"), 0));
    }

    /// 边滑边找的一次滑动在屏幕正中竖着滑，往下找时手指往上；滑的距离不到半屏，前后两屏有重叠
    #[test]
    fn a_search_scroll_is_a_short_vertical_stroke_in_the_middle() {
        let (from, to) = search_stroke(375.0, 812.0, true);
        assert_eq!(from, (188.0, 552.0));
        assert_eq!(to, (188.0, 268.0));
        assert!(from.1 - to.1 < 812.0 / 2.0);
        assert_eq!(search_stroke(375.0, 812.0, false), (to, from));
    }
}
