//! Settle decisions copied from `ictl-daemon/src/tools/{mod,observe,feed_settle}.rs`: when a screen counts as still,
//! how a before/after pair is compared, and how repeated no-op actions are counted.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use ictl_imaging as imaging;
use ictl_ui::Tree;

/// 元素少于这么多个就按画面判断是否稳定（游戏只有几个状态栏元素；普通 App 页面通常几十个）
pub const VISUAL_SETTLE_BELOW: usize = 12;
/// 两帧缩略图平均逐像素差低于这个值算静止（0～255）。游戏背景的轻微摆动约 1～2，消除动画几十
pub const VISUAL_STILL: f64 = 3.0;
/// 整体静止时，某一小块的平均差超过这个值算「还有一小块在动」（加载圈、小动画）。完全没动的两帧差是 0。
/// 只在画面大部分是空白时才提醒（[`imaging::mostly_blank`]），游戏、地图的待机动画不算
pub const LOCAL_MOTION: f64 = 4.0;
/// 等界面稳定时，前后两次元素位置差不超过这么多点就算没动（惯性滚动的尾巴）
pub const STILL_TOLERANCE: i64 = 3;

/// 有人读过的界面：元素树、画面指纹（截图时记下），从上一个操作做完以后算。
/// 下一个操作开始时它就是「操作前的界面」（`SessionCaches::before_action`）
#[derive(Debug, Clone, Default)]
pub struct Seen {
    at: Option<Instant>,
    pub tree: Option<Tree>,
    pub thumb: Option<Vec<u8>>,
}

/// 操作前看过的界面隔了这么久就不拿来比：中间画面可能自己变了（视频、轮播、来消息）
const SEEN_FRESH: Duration = Duration::from_secs(120);

impl Seen {
    pub fn saw_tree(&mut self, tree: &Tree) {
        self.at = Some(Instant::now());
        self.tree = Some(tree.clone());
    }

    pub fn saw_thumb(&mut self, thumb: Vec<u8>) {
        self.at = Some(Instant::now());
        self.thumb = Some(thumb);
    }

    /// 拿走记下的界面；太旧或什么都没有时为 None
    pub fn take_fresh(&mut self) -> Option<Seen> {
        let s = std::mem::take(self);
        s.at.is_some_and(|t| t.elapsed() < SEEN_FRESH).then_some(s)
    }
}

/// 操作前后界面比较的结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Changed,
    Same,
    /// 没有能比的：操作前没读过树也没截过图，或者前后一个是树一个是画面
    Unknown,
}

/// 先比元素树（文字、值、大小一样，位置差不超过 [`STILL_TOLERANCE`]），没有树再比画面指纹
/// （整体和每一小块都几乎没变才算一样：只有一个开关翻过来时整体平均差很小）
pub fn compare(before: &Seen, tree: Option<&Tree>, thumb: Option<&[u8]>) -> Change {
    if let (Some(a), Some(b)) = (&before.tree, tree) {
        return if a.close_to(b, STILL_TOLERANCE) { Change::Same } else { Change::Changed };
    }
    if let (Some(a), Some(b)) = (&before.thumb, thumb) {
        let m = imaging::thumb_motion(a, b);
        return if m.mean < VISUAL_STILL && m.max_tile < LOCAL_MOTION { Change::Same } else { Change::Changed };
    }
    Change::Unknown
}

pub fn change_text(c: Change) -> String {
    match c {
        Change::Changed => ictl_l10n::tr!(";和操作前相比界面有变化", "; the screen changed since before the action").into(),
        Change::Same => ictl_l10n::tr!(
            ";但界面和操作前一样:操作可能没生效(点在了空白处、被别的东西挡住,或 App 还没反应过来),先截图看清再决定,不要原样再做一遍",
            "; but the screen is the same as before the action: it may not have taken effect (it hit an empty spot, something covered the target, or the app hasn't reacted yet); take a screenshot before deciding, rather than repeating the same action"
        )
        .into(),
        Change::Unknown => String::new(),
    }
}

/// 同一个操作原样连续做了几次、界面都没变。操作开始时 [`Self::start`]，等界面稳定比较完 [`Self::settled`]
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Repeats {
    /// 正在做的操作
    acting: Option<String>,
    /// 上一个做完界面没变的操作，和它连续没变的次数
    same: Option<(String, u32)>,
}

impl Repeats {
    /// 一个操作开始：换了操作（参数不同也算）就重新数
    pub fn start(&mut self, req: &crate::protocol::Request) {
        let sig = serde_json::to_string(req).unwrap_or_default();
        if self.same.as_ref().is_some_and(|(s, _)| *s != sig) {
            self.same = None;
        }
        self.acting = Some(sig);
    }

    /// 操作做完、和操作前比过：界面没变时返回这是连续第几次（1 起），变了或没法比时为 0
    pub fn settled(&mut self, change: Change) -> u32 {
        let Some(sig) = self.acting.take() else { return 0 };
        match change {
            Change::Same => {
                let n = match &self.same {
                    Some((s, n)) if *s == sig => n + 1,
                    _ => 1,
                };
                self.same = Some((sig, n));
                n
            }
            Change::Changed => {
                self.same = None;
                0
            }
            // 没法比（操作前没看过界面）：不数这一次，也不清零
            Change::Unknown => 0,
        }
    }
}

/// 同一个操作原样做了 `n` 次界面都没变（第二次起）：明说在原地打转，要换做法
pub fn repeat_text(n: u32) -> String {
    if n < 2 {
        return String::new();
    }
    ictl_l10n::trf!(
        ";这已经是连续第 {n} 次原样做这个操作、界面都没变:别再重复了,换个做法(截图看清目标在哪、换个位置或改用按名字点、先关掉挡住的东西),还不行就告诉用户卡在了哪一步",
        "; this exact action has now left the screen unchanged {n} times in a row: stop repeating it and try something else (look at a screenshot to find the target, tap elsewhere or by text, close whatever is in the way), or tell the user where it is stuck"
    )
}

/// Minimum capture-time separation between two HEVC frames compared for stillness.
/// Slightly wider than the PNG loop's 150 ms sleep (whose actual capture gap includes ~250–300 ms
/// of CoreDevice PNG transfer) so brief pauses between match-3 cascades aren't mistaken for still.
pub const FEED_STILL_WINDOW: Duration = Duration::from_millis(250);
/// Minimum spacing between thumbnails retained in [`FeedTracker`]'s sliding window (~8 entries max).
const TRACKER_SAMPLE_STEP: Duration = Duration::from_millis(30);

/// Outcome of inspecting one decoded thumbnail in [`FeedTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Still gathering frames or picture is still moving.
    Moving,
    /// Two frames separated by at least [`FEED_STILL_WINDOW`] are below [`VISUAL_STILL`].
    Still { local_motion: bool },
}

/// Sliding-window motion tracker over timestamped `THUMB_W × THUMB_H` grayscale thumbnails.
/// Pure and deterministic so it can be thoroughly unit-tested without `ffmpeg` or a live phone.
pub struct FeedTracker {
    window: Duration,
    step: Duration,
    history: VecDeque<(Instant, Vec<u8>)>,
}

impl FeedTracker {
    pub fn new(window: Duration) -> Self {
        Self { window, step: TRACKER_SAMPLE_STEP, history: VecDeque::with_capacity(12) }
    }

    pub fn reset(&mut self) {
        self.history.clear();
    }

    /// Consumes a decoded thumbnail captured at `at` and returns whether the screen has settled.
    pub fn push(&mut self, at: Instant, thumb: &[u8]) -> Verdict {
        // Find the newest frame in history that is at least `self.window` older than `at`.
        let mut match_idx = None;
        for (i, (prev_at, _)) in self.history.iter().enumerate() {
            if at.saturating_duration_since(*prev_at) >= self.window {
                match_idx = Some(i);
            } else {
                break;
            }
        }
        if let Some(idx) = match_idx {
            // Drop any frames strictly older than `idx` — future frames are even newer.
            if idx > 0 {
                self.history.drain(..idx);
            }
            if let Some((_, prev_thumb)) = self.history.front() {
                let m = imaging::thumb_motion(prev_thumb, thumb);
                if m.mean < VISUAL_STILL {
                    let local_motion = m.max_tile >= LOCAL_MOTION && imaging::mostly_blank(thumb);
                    return Verdict::Still { local_motion };
                }
            }
        }
        let should_keep =
            self.history.back().is_none_or(|(last_at, _)| at.saturating_duration_since(*last_at) >= self.step);
        if should_keep {
            self.history.push_back((at, thumb.to_vec()));
        }
        Verdict::Moving
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ictl_ui::{self as elements, ScreenSize};

    const THUMB_BYTES: usize = (imaging::THUMB_W * imaging::THUMB_H) as usize;

    /// 操作前后的界面：树比树，没有树比画面，什么都没有不说
    #[test]
    fn screen_change_is_judged_by_tree_then_picture() {
        use super::{Change, Seen, compare};
        let tree = |label: &str, y: i64| {
            let xml = format!(
                r#"<XCUIElementTypeApplication type="XCUIElementTypeApplication" label="A" x="0" y="0" width="430" height="932"><XCUIElementTypeButton type="XCUIElementTypeButton" label="{label}" x="20" y="{y}" width="100" height="44"/></XCUIElementTypeApplication>"#
            );
            elements::parse_tree(
                &xml,
                elements::View { screen: ScreenSize { width: 430.0, height: 932.0 }, rotation: None },
            )
        };
        let mut before = Seen::default();
        before.saw_tree(&tree("确定", 100));
        assert_eq!(compare(&before, Some(&tree("确定", 102)), None), Change::Same, "moved within the tolerance");
        assert_eq!(compare(&before, Some(&tree("确定", 300)), None), Change::Changed);
        assert_eq!(compare(&before, Some(&tree("取消", 100)), None), Change::Changed);
        // no tree after (a game, a map): the picture, if one was taken before
        assert_eq!(compare(&before, None, Some(&[0u8; 10])), Change::Unknown);
        let n = (imaging::THUMB_W * imaging::THUMB_H) as usize;
        let mut pic = Seen::default();
        pic.saw_thumb(vec![200; n]);
        assert_eq!(compare(&pic, None, Some(&vec![200; n])), Change::Same);
        // one small area changed (a switch flipped): the mean hardly moves, the tile does
        let mut flipped = vec![200u8; n];
        for y in 0..8 {
            for x in 0..8 {
                flipped[y * imaging::THUMB_W as usize + x] = 40;
            }
        }
        assert_eq!(compare(&pic, None, Some(&flipped)), Change::Changed);
        assert_eq!(compare(&Seen::default(), Some(&tree("确定", 100)), None), Change::Unknown);
        assert!(super::change_text(Change::Unknown).is_empty());
    }

    /// 同一个操作原样重做、界面还是没变，从第二次起说是第几次；换了操作、参数不同、界面变了都重新数，
    /// 没法比（操作前没看过界面）的那次不数也不清零
    #[test]
    fn the_same_action_leaving_the_screen_unchanged_is_counted() {
        use super::{Change, Repeats, repeat_text};
        use crate::protocol::Request;
        let tap = |x| Request::Tap { x, y: 640.0, count: 1 };
        let mut r = Repeats::default();
        let mut run = |req: &Request, c| {
            r.start(req);
            r.settled(c)
        };
        assert_eq!(run(&tap(232.0), Change::Same), 1);
        assert_eq!(run(&tap(232.0), Change::Same), 2);
        assert_eq!(run(&tap(232.0), Change::Unknown), 0);
        assert_eq!(run(&tap(232.0), Change::Same), 3);
        // another point is another action
        assert_eq!(run(&tap(100.0), Change::Same), 1);
        assert_eq!(run(&tap(100.0), Change::Changed), 0);
        assert_eq!(run(&tap(100.0), Change::Same), 1);
        // something else in between starts the count again
        assert_eq!(run(&Request::PressButton { button: "home".into() }, Change::Unknown), 0);
        assert_eq!(run(&tap(100.0), Change::Same), 1);
        // a settle without an action counts nothing
        assert_eq!(r.settled(Change::Same), 0);
        assert!(repeat_text(0).is_empty() && repeat_text(1).is_empty());
        assert!(repeat_text(3).contains('3'));
    }

    /// 太久以前看过的界面不拿来比；拿走以后就没了
    #[test]
    fn seen_screens_are_taken_once() {
        use super::Seen;
        let mut s = Seen::default();
        assert!(s.take_fresh().is_none());
        s.saw_thumb(vec![1]);
        assert!(s.take_fresh().is_some());
        assert!(s.take_fresh().is_none());
    }

    #[test]
    fn tracker_waits_for_full_window_and_detects_stillness_without_quantization_lag() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut tracker = FeedTracker::new(ms(250));
        let frame_a = vec![40u8; THUMB_BYTES];
        let frame_b = vec![180u8; THUMB_BYTES];

        // Moving animation for the first 300 ms
        assert_eq!(tracker.push(t0, &frame_a), Verdict::Moving);
        assert_eq!(tracker.push(t0 + ms(100), &frame_b), Verdict::Moving);
        assert_eq!(tracker.push(t0 + ms(250), &frame_b), Verdict::Moving, "diff vs frame_a at t0 is large");

        // Screen stays at frame_b from t=100ms onward; at t=350ms, newest anchor >= 250ms old is t=100ms (frame_b)
        assert_eq!(tracker.push(t0 + ms(300), &frame_b), Verdict::Moving, "200 ms since frame_b isn't enough");
        assert_eq!(
            tracker.push(t0 + ms(350), &frame_b),
            Verdict::Still { local_motion: false },
            "250 ms after frame_b settled, immediately still"
        );
    }

    #[test]
    fn tracker_flags_localized_spinner_on_blank_screen() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut tracker = FeedTracker::new(ms(250));
        let blank = vec![240u8; THUMB_BYTES];
        let mut with_spinner = blank.clone();
        for (x, y) in [(24, 50), (25, 50), (24, 51), (25, 51), (24, 52), (25, 52)] {
            with_spinner[y * imaging::THUMB_W as usize + x] = 40;
        }
        assert_eq!(tracker.push(t0, &blank), Verdict::Moving);
        assert_eq!(tracker.push(t0 + ms(250), &with_spinner), Verdict::Still { local_motion: true });

        // Resetting clears the pre-fade frame so a settled fade doesn't re-trigger `local_motion`,
        // while a persistent spinner still does if it changes again on the second window.
        tracker.reset();
        assert_eq!(tracker.push(t0 + ms(250), &with_spinner), Verdict::Moving);
        assert_eq!(tracker.push(t0 + ms(500), &with_spinner), Verdict::Still { local_motion: false });
    }

    #[test]
    fn change_text_matches_the_ios_daemon() {
        ictl_l10n::with_lang(ictl_l10n::Lang::En, || {
            assert_eq!(change_text(Change::Changed), "; the screen changed since before the action");
            assert_eq!(change_text(Change::Unknown), "");
            assert!(repeat_text(1).is_empty());
            assert!(
                repeat_text(3).starts_with("; this exact action has now left the screen unchanged 3 times in a row")
            );
        });
    }
}
