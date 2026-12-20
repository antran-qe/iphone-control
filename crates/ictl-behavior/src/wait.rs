//! Wait decisions copied from `ictl-daemon/src/tools/observe.rs`: when a `wait_for` is done and what its timeout says.

use std::time::Duration;

use ictl_ui::{self as elements, Tree};

/// `Daemon::wait_for` stopped before it was done: the task was paused or taken over, or the caller went away
pub fn wait_interrupted(text: &str, waited: Duration) -> String {
    let waited = waited.as_secs_f64();
    ictl_l10n::trf!(
        "等「{text}」时被打断（任务暂停、被接管或调用方已离开），已等 {waited:.1} 秒",
        "Waiting for \"{text}\" was interrupted (the task was paused or taken over, or the caller went away) after {waited:.1} s"
    )
}

pub fn wait_match(
    tree: &Tree,
    sel: elements::Selector<'_>,
    desc: &str,
    disappeared: bool,
    elapsed: Duration,
) -> Option<String> {
    let matches = elements::find_shown_matching(&tree.elements, sel);
    let elapsed = elapsed.as_secs_f64();
    if disappeared {
        if matches.is_empty() && !tree.incomplete && !tree.elements.is_empty() {
            return Some(ictl_l10n::trf!(
                "已消失「{desc}」({elapsed:.1} 秒)",
                "Disappeared: \"{desc}\" ({elapsed:.1} s)"
            ));
        }
        return None;
    }
    matches
        .first()
        .map(|e| ictl_l10n::trf!("已出现 {}({elapsed:.1} 秒)", "Appeared: {} ({elapsed:.1} s)", e.describe()))
}

/// Why `Daemon::wait_for` isn't done after the last read, for its timeout to say
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waited {
    /// Waiting for text to appear: it hasn't
    NotAppeared,
    /// Waiting for it to disappear: it was read, still there
    Present,
    /// Not seen, but the read can't tell it is gone: nothing read, or cut short ([`wait_match`])
    Unread,
    /// Not seen, but something is over the screen (notification center, control center, a lock screen not known
    /// by its marks), or whether the phone is locked couldn't be found out
    Covered,
}

impl Waited {
    /// A read where the text didn't count as appeared, or as gone ([`wait_match`] gave nothing)
    pub fn after(tree: &Tree, sel: elements::Selector<'_>, disappeared: bool) -> Self {
        if !disappeared {
            Self::NotAppeared
        } else if elements::find_shown_matching(&tree.elements, sel).is_empty() {
            Self::Unread
        } else {
            Self::Present
        }
    }
}

pub fn wait_timeout(text: &str, composite: bool, timeout: Duration, why: Waited) -> String {
    let seconds = timeout.as_secs_f64();
    let target_en = if composite { text.to_owned() } else { format!("\"{text}\"") };
    match why {
        Waited::NotAppeared => {}
        Waited::Present => {
            return ictl_l10n::trf!(
                "{seconds:.1} 秒内「{text}」没消失,截图看看屏幕",
                "{target_en} did not disappear within {seconds:.1} s; take a screenshot"
            );
        }
        Waited::Unread => {
            return ictl_l10n::trf!(
                "{seconds:.1} 秒内无法确认「{text}」已消失:界面没读到或没读全(元素太多、读得太慢),截图看看屏幕",
                "Couldn't confirm within {seconds:.1} s that {target_en} disappeared: the screen wasn't read, or not in full (too many elements, a slow read); take a screenshot"
            );
        }
        Waited::Covered => {
            return ictl_l10n::trf!(
                "{seconds:.1} 秒内无法确认「{text}」已消失:屏幕被通知中心、控制中心或锁屏挡着,或查不到是否锁屏,截图看看屏幕",
                "Couldn't confirm within {seconds:.1} s that {target_en} disappeared: notification center, control center or the lock screen is over the screen, or the lock state couldn't be found out; take a screenshot"
            );
        }
    }
    if composite {
        ictl_l10n::trf!(
            "{seconds:.0} 秒内没出现匹配 {text} 的元素,截图看看屏幕",
            "No element matching {text} appeared within {seconds:.0} s; take a screenshot to look at the screen"
        )
    } else {
        ictl_l10n::trf!(
            "{seconds:.0} 秒内没出现包含 \"{text}\" 的元素,截图看看屏幕",
            "No element containing \"{text}\" appeared within {seconds:.0} s; take a screenshot to look at the screen"
        )
    }
}

pub fn wait_locked() -> String {
    ictl_l10n::tr!(
        "等待时手机锁屏了,无法确认文字已消失;解锁后再等",
        "The phone locked while waiting, so disappearance can't be confirmed; wait again once it is unlocked"
    )
    .into()
}

#[cfg(test)]
mod wait_tests {
    use super::*;
    use ictl_ui::ScreenSize;

    #[test]
    fn disappearance_requires_a_readable_complete_screen_without_the_target() {
        let screen = ScreenSize { width: 390.0, height: 844.0 };
        let mut tree = elements::parse_tree(r#"<Button label="Clock" x="0" y="0" width="80" height="40"/>"#, screen);
        assert!(wait_match(&tree, elements::Selector::text("Clock"), "Clock", false, Duration::ZERO).is_some());
        assert!(wait_match(&tree, elements::Selector::text("Clock"), "Clock", true, Duration::ZERO).is_none());
        assert!(wait_match(&tree, elements::Selector::text("Timer"), "Timer", true, Duration::ZERO).is_some());
        tree.incomplete = true;
        assert!(wait_match(&tree, elements::Selector::text("Timer"), "Timer", true, Duration::ZERO).is_none());
        assert!(
            wait_match(&Tree::default(), elements::Selector::text("Timer"), "Timer", true, Duration::ZERO).is_none()
        );
    }

    /// The timeout says why: still there, not read in full, or not appeared
    #[test]
    fn a_timeout_tells_present_from_unread() {
        let screen = ScreenSize { width: 390.0, height: 844.0 };
        let mut tree = elements::parse_tree(r#"<Button label="Clock" x="0" y="0" width="80" height="40"/>"#, screen);
        assert_eq!(Waited::after(&tree, elements::Selector::text("Clock"), true), Waited::Present);
        assert_eq!(Waited::after(&tree, elements::Selector::text("Clock"), false), Waited::NotAppeared);
        tree.incomplete = true;
        assert_eq!(Waited::after(&tree, elements::Selector::text("Timer"), true), Waited::Unread);
        // read even though cut short: it is still there
        assert_eq!(Waited::after(&tree, elements::Selector::text("Clock"), true), Waited::Present);
        assert_eq!(Waited::after(&Tree::default(), elements::Selector::text("Timer"), true), Waited::Unread);
        let msg = |w| wait_timeout("Clock", false, Duration::from_secs(2), w).to_string();
        let all = [Waited::NotAppeared, Waited::Present, Waited::Unread, Waited::Covered].map(msg);
        assert!(all.iter().collect::<std::collections::HashSet<_>>().len() == 4, "{all:?}");
        let composite_msg = wait_timeout("kind=Button", true, Duration::from_secs(2), Waited::NotAppeared).to_string();
        assert!(
            !composite_msg.contains("\"kind=Button\""),
            "composite selector should not be double-quoted: {composite_msg}"
        );
        assert!(composite_msg.contains("kind=Button"), "{composite_msg}");
    }
}

#[cfg(test)]
mod wait_texts_tests {
    use super::*;

    #[test]
    fn wait_texts_match_the_ios_daemon() {
        ictl_l10n::with_lang(ictl_l10n::Lang::En, || {
            let t = Duration::from_secs(5);
            assert_eq!(
                wait_timeout("OK", false, t, Waited::NotAppeared),
                "No element containing \"OK\" appeared within 5 s; take a screenshot to look at the screen"
            );
            assert_eq!(
                wait_timeout("OK", false, t, Waited::Present),
                "\"OK\" did not disappear within 5.0 s; take a screenshot"
            );
            assert_eq!(
                wait_locked(),
                "The phone locked while waiting, so disappearance can't be confirmed; wait again once it is unlocked"
            );
        });
    }
}
