//! The arguments of a request, checked without the device: what Android has no counterpart for, which requests check
//! the endpoint, the buttons' keycodes and the limits (the iOS daemon's `check_request`, its words)

use ictl_android::ops;
use ictl_protocol::{MAX_SCROLL_ROWS, MAX_SEARCH_SCROLLS, MAX_SEQUENCE_POINTS, MAX_TAP_COUNT, Request};

use crate::core::{MAX_GESTURE_SECONDS, MAX_WAIT_MS};

/// The operation's name (`op`) when Android has no counterpart for `req`: re-signing and setting up WDA, Wi-Fi
/// pairing, the passcode's unlock records, Web Inspector, the device's own screen stream and live touch (the control
/// page's picture is the agent's MJPEG, served by the connection before this: [`crate::mjpeg`], spec 5.13), `doctor`
/// (phase 4)
pub(super) fn not_on_android(req: &Request) -> Option<String> {
    let ios_only = matches!(
        req,
        Request::Resign { .. }
            | Request::SetupStep { .. }
            | Request::PinCurrent { .. }
            | Request::WdaForward { .. }
            | Request::ScreenStream
            | Request::WebTargets
            | Request::WebEval { .. }
            | Request::Wifi { .. }
            | Request::WifiList
            | Request::UnlockReset
            | Request::UnlockResetDevice { .. }
            | Request::Touch { .. }
            | Request::Doctor
    );
    ios_only.then(|| {
        serde_json::to_value(req).ok().and_then(|v| v.get("op")?.as_str().map(str::to_owned)).unwrap_or_default()
    })
}

/// Whether `req` may come `on_endpoint` (`ictl_protocol::RequestEnvelope::endpoint`): the requests the iOS daemon
/// checks the endpoint of (`ictl-daemon/src/core/dispatch.rs` `checks_endpoint`, its `Lane::Device` but the streams and
/// the unlock resets). Android has one connection per device at a time: the endpoint names it, and a request on
/// another is refused ([`crate::core::Daemon::check_endpoint`])
pub(crate) fn checks_endpoint(req: &Request) -> bool {
    matches!(
        req,
        Request::Status
            | Request::Screenshot { .. }
            | Request::ListElements { .. }
            | Request::Tap { .. }
            | Request::TapSequence { .. }
            | Request::ScrollCollect(_)
            | Request::TapElement { .. }
            | Request::LongPress { .. }
            | Request::Swipe { .. }
            | Request::TypeText { .. }
            | Request::ReplaceText { .. }
            | Request::PressButton { .. }
            | Request::Touch { .. }
            | Request::ListApps { .. }
            | Request::LaunchApp { .. }
            | Request::TerminateApp { .. }
            | Request::OpenUrl { .. }
            | Request::Settle { .. }
            | Request::AlertCheck
            | Request::WaitFor { .. }
            | Request::WaitForDisappearance { .. }
            | Request::ListDevices { .. }
            | Request::WifiList
            | Request::Wifi { .. }
            | Request::AppLogs { .. }
    )
}

/// The Android keycode of a button `PressButton` names: `home`, `back`, `recents`, `lock`, `volume_up`,
/// `volume_down` (also `volume-up`, `volume-down`, as iOS takes them)
pub(crate) fn button_keycode(name: &str) -> Option<u32> {
    Some(match name {
        "home" => ops::HOME,
        "back" => ops::BACK,
        "recents" => ops::APP_SWITCH,
        "lock" => ops::POWER,
        "volume_up" | "volume-up" => ops::VOLUME_UP,
        "volume_down" | "volume-down" => ops::VOLUME_DOWN,
        _ => return None,
    })
}

/// A button [`button_keycode`] doesn't know
pub(crate) fn bad_button() -> &'static str {
    ictl_l10n::tr!(
        "button 只能是 home / back / recents / volume_up / volume_down / lock",
        "button must be home / back / recents / volume_up / volume_down / lock"
    )
}

/// The arguments, checked without the device: the iOS daemon's limits and words (`ictl-daemon/src/core/dispatch.rs`
/// `check_request`); Android's own buttons
pub(crate) fn check_request(req: &Request) -> Result<(), String> {
    req.check_required_text()?;
    match req {
        Request::ScrollCollect(scan)
            if !(1..=MAX_SEARCH_SCROLLS).contains(&scan.max_scrolls)
                || !(1..=MAX_SCROLL_ROWS).contains(&scan.limit) =>
        {
            return Err(ictl_l10n::tr!("超出滚动或行数上限", "scroll or row limit is out of range").into());
        }
        Request::TapElement { scroll: Some(s), .. } if !(1..=MAX_SEARCH_SCROLLS).contains(&s.max) => {
            return Err(ictl_l10n::trf!(
                "scroll 最多滑 1 到 {} 次",
                "scroll can swipe 1 to {} times",
                MAX_SEARCH_SCROLLS
            ));
        }
        Request::ScrollCollect(scan) if scan.x.is_some_and(|x| !x.is_finite() || x < 0.0) => {
            return Err(ictl_l10n::tr!("x 不能是负数", "x can't be negative").into());
        }
        Request::Settle { max_ms } if *max_ms > MAX_WAIT_MS => {
            return Err(ictl_l10n::trf!("max_ms 不能超过 {MAX_WAIT_MS}", "max_ms can't exceed {MAX_WAIT_MS}"));
        }
        Request::WaitFor { timeout_ms, .. } | Request::WaitForDisappearance { timeout_ms, .. }
            if *timeout_ms > MAX_WAIT_MS =>
        {
            return Err(ictl_l10n::trf!(
                "timeout 不能超过 {} 秒",
                "timeout can't exceed {} seconds",
                MAX_WAIT_MS / 1000
            ));
        }
        Request::Tap { x, y, .. } | Request::LongPress { x, y, .. } if !x.is_finite() || !y.is_finite() => {
            return Err(ictl_l10n::tr!("x、y 要是有效的数", "x and y must be valid numbers").into());
        }
        Request::Swipe { from, to, .. } if ![from.0, from.1, to.0, to.1].iter().all(|v| v.is_finite()) => {
            return Err(
                ictl_l10n::tr!("起点、终点要是有效的数", "the start and end points must be valid numbers").into()
            );
        }
        // checked before the device lock is taken and the element cache dropped: a request that can't run doesn't
        // cost the next one its cached tree
        Request::Tap { count, .. } if !(1..=MAX_TAP_COUNT).contains(count) => {
            return Err(ictl_l10n::trf!(
                "count 要是 1 到 {} 的整数",
                "count must be a whole number from 1 to {}",
                MAX_TAP_COUNT
            ));
        }
        Request::TapSequence { points }
            if points.is_empty()
                || points.len() > MAX_SEQUENCE_POINTS
                || !points.iter().all(|(x, y)| x.is_finite() && y.is_finite()) =>
        {
            return Err(ictl_l10n::trf!(
                "一个手势要点 1 到 {} 个点，坐标要是有效的数",
                "a gesture takes 1 to {} points, with valid numbers",
                MAX_SEQUENCE_POINTS
            ));
        }
        Request::PressButton { button } if button_keycode(button).is_none() => return Err(bad_button().into()),
        Request::AppLogs { since_secs, limit, .. } if *since_secs > 3600 || *limit == 0 || *limit > 1000 => {
            return Err(ictl_l10n::tr!(
                "since 最多 3600 秒,limit 要在 1 到 1000 之间",
                "since can be at most 3600 seconds, and limit must be between 1 and 1000"
            )
            .into());
        }
        _ => {}
    }
    let seconds = match req {
        Request::LongPress { seconds, .. } => *seconds,
        Request::Swipe { seconds, hold, .. } => {
            if !hold.is_finite() || *hold < 0.0 {
                return Err(ictl_l10n::trf!("hold 要是不小于 0 的秒数", "hold must be a number of seconds, 0 or more"));
            }
            // how long the hold and the move take together; seconds is checked below on its own, a negative one
            // can't be made up for by hold
            if seconds.is_finite() && *seconds >= 0.0 && seconds + hold > MAX_GESTURE_SECONDS {
                return Err(ictl_l10n::trf!(
                    "seconds 加 hold 不能超过 {MAX_GESTURE_SECONDS} 秒",
                    "seconds plus hold must be at most {MAX_GESTURE_SECONDS} s"
                ));
            }
            *seconds
        }
        _ => return Ok(()),
    };
    if !seconds.is_finite() || !(0.0..=MAX_GESTURE_SECONDS).contains(&seconds) {
        return Err(ictl_l10n::trf!(
            "seconds 要在 0 到 {MAX_GESTURE_SECONDS} 之间",
            "seconds must be between 0 and {MAX_GESTURE_SECONDS}"
        ));
    }
    Ok(())
}
