//! Screen notes copied from `ictl-daemon/src/tools/observe.rs`: what to tell the agent about an empty list, an
//! incomplete read or a system alert.

use ictl_ui::{self as elements, Tree};

use crate::protocol::ElementData;

/// 屏幕中间（上下各去掉一段，留给导航栏、标签栏）几乎没有元素：加载中、空白页
pub fn middle_is_empty(tree: &Tree, screen_h: f64) -> bool {
    let (top, bottom) = ((screen_h * 0.25) as i64, (screen_h * 0.85) as i64);
    tree.elements.iter().filter(|e| e.center.1 > top && e.center.1 < bottom).count() <= 1
}

/// 列元素一个都没列出来时的说明。带 filter 没匹配上时要说清楚，不然 agent 会以为屏幕上什么都没有
pub fn no_elements_text(filter: &str, total: usize) -> String {
    if filter.is_empty() || total == 0 {
        // 与 toolkit 的返回文字一致
        ictl_l10n::tr!("没有找到带文字的元素", "No elements with text found").into()
    } else {
        ictl_l10n::trf!(
            "没有找到包含 \"{filter}\" 的元素(屏幕上另有 {total} 个带文字的元素,不带 filter 可全部列出)",
            "No element containing \"{filter}\" ({total} other elements with text on screen; leave out filter to list them all)"
        )
    }
}

/// An element as data: the text it shows (its label, else its name, else its value) and its box
pub fn element_data(e: &elements::Element) -> ElementData {
    let text = [&e.label, &e.name, &e.value].into_iter().find(|s| !s.is_empty()).cloned().unwrap_or_default();
    let (w, h) = (e.size.0 as f64, e.size.1 as f64);
    ElementData {
        kind: e.kind.clone(),
        label: text.chars().take(200).collect(),
        x: e.center.0 as f64 - w / 2.0,
        y: e.center.1 as f64 - h / 2.0,
        width: w,
        height: h,
    }
}

pub fn alert_msg(text: &str) -> String {
    ictl_l10n::trf!(
        "\n注意:{},点击、滑动都会落在弹窗上;{TAP_ALERT}",
        "\nNote: {}, taps and swipes land on the alert; {TAP_ALERT_EN}",
        blocking(text)
    )
}

pub const TAP_ALERT: &str = "先用 iphone_tap_element 点弹窗上的按钮";

pub const TAP_ALERT_EN: &str = "first tap a button on the alert with iphone_tap_element";

/// 「屏幕上有系统弹窗「…」挡着」（客户端据 [`crate::protocol::Outcome::alert_reported`] 判断）
pub fn blocking(text: &str) -> String {
    ictl_l10n::trf!("屏幕上有系统弹窗「{text}」挡着", "a system alert is on screen: “{text}”")
}

/// Human-readable note when a native accessibility walk (or truncated tree) stopped before the end.
pub fn incomplete_note(tree: &Tree) -> Option<String> {
    if !tree.incomplete && tree.incomplete_reason.is_none() {
        return None;
    }
    Some(
        match tree.incomplete_reason {
            Some(elements::IncompleteReason::ElementLimit) => ictl_l10n::tr!(
                "注意：本次读界面触及元素数上限，后面的元素未读全；没找到目标时请截图确认",
                "Note: this screen read hit the element limit, so later elements may be missing; take a screenshot if the target is absent"
            ),
            Some(elements::IncompleteReason::Timeout) => ictl_l10n::tr!(
                "注意：本次读界面超时，只读出了一部分元素；没找到目标时请截图确认",
                "Note: this screen read timed out, so only part of the tree was read; take a screenshot if the target is absent"
            ),
            Some(elements::IncompleteReason::DepthLimit) => ictl_l10n::tr!(
                "注意：界面层级过深，深层元素未读全；没找到目标时请截图确认",
                "Note: the view hierarchy exceeded the depth limit, so nested elements may be missing; take a screenshot if the target is absent"
            ),
            Some(elements::IncompleteReason::Unreadable) => ictl_l10n::tr!(
                "注意：部分界面元素未能读出，元素树可能不完整；没找到目标时请截图确认",
                "Note: some elements could not be read, so the tree may be incomplete; take a screenshot if the target is absent"
            ),
            Some(elements::IncompleteReason::OverlaysIncomplete) => ictl_l10n::tr!(
                "注意：系统浮层（弹窗/横幅）未读全；如界面被弹窗挡住，请截图确认",
                "Note: system overlays (alerts/banners) could not be read in full; take a screenshot if a dialog may be covering the screen"
            ),
            None => ictl_l10n::tr!(
                "注意：本次界面未读全，部分元素可能遗漏；没找到目标时请截图确认",
                "Note: this screen read was incomplete, so some elements may be missing; take a screenshot if the target is absent"
            ),
        }
        .to_owned(),
    )
}

/// 树里有弹窗就返回提醒
pub fn alert_note(tree: &Tree) -> String {
    match tree.alert() {
        Some(a) => {
            let title = [&a.label, &a.name].into_iter().find(|s| !s.is_empty()).cloned().unwrap_or_default();
            ictl_l10n::trf!(
                "\n注意:屏幕上有弹窗「{title}」,先点弹窗上的按钮(见元素列表或截图)",
                "\nNote: an alert “{title}” is on screen; tap a button on it first (see the element list or the screenshot)"
            )
        }
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_note_reports_each_native_ax_cutoff_reason() {
        let mut tree = Tree::default();
        assert_eq!(incomplete_note(&tree), None);
        tree.incomplete = true;
        let generic = incomplete_note(&tree).unwrap();
        let mut seen = std::collections::HashSet::from([generic]);
        for reason in [
            elements::IncompleteReason::ElementLimit,
            elements::IncompleteReason::Timeout,
            elements::IncompleteReason::DepthLimit,
            elements::IncompleteReason::Unreadable,
            elements::IncompleteReason::OverlaysIncomplete,
        ] {
            tree.incomplete_reason = Some(reason);
            let note = incomplete_note(&tree).unwrap();
            assert!(!note.is_empty());
            seen.insert(note);
        }
        assert_eq!(seen.len(), 6, "each cutoff reason produces a distinct note");
    }

    #[test]
    fn no_match_with_filter_names_the_filter() {
        ictl_l10n::with_lang(ictl_l10n::Lang::Zh, || {
            assert_eq!(no_elements_text("", 0), "没有找到带文字的元素");
            assert_eq!(no_elements_text("通用", 0), "没有找到带文字的元素");
            let t = no_elements_text("通用", 12);
            assert!(t.contains("\"通用\"") && t.contains("12 个"), "{t}");
        });
    }
}
