//! The buttons: Home (waiting for the home screen), Back, Recents, the volume, and locking the screen. The iOS
//! daemon's `tools/keys.rs`, its words; on Android each is a key event (spec 5.11), sent once.

use std::time::Duration;

use ictl_android::ops::{self, AndroidOps};
use ictl_behavior::notes::{TAP_ALERT, TAP_ALERT_EN, blocking};
use ictl_behavior::{Failure, Surface};
use tokio::time::Instant;

use super::{alert, device, profile};
use crate::core::Inner;
use crate::dispatch::{bad_button, button_keycode};
use crate::unlock::ensure_unlocked;

/// How long Home may take to bring the launcher to the front (the iOS daemon's `HOME_SETTLE`)
pub(crate) const HOME_SETTLE: Duration = Duration::from_secs(2);
/// Between two looks for the launcher after Home (the iOS daemon's)
const HOME_POLL: Duration = Duration::from_millis(150);
/// How long the phone may take to lock once the power key is pressed (the iOS daemon's `LOCK_WAIT`)
pub(crate) const LOCK_WAIT: Duration = Duration::from_secs(3);
/// Between two looks at the lock screen after the power key (the iOS daemon's `HID_LOCK_POLL`)
const LOCK_POLL: Duration = Duration::from_millis(200);

/// Presses `button` (`home`, `back`, `recents`, `volume_up`, `volume_down`, `lock`), the phone unlocked first but for
/// `lock`. Returns the text and whether it reports a system alert in the way. `watched`: someone watches the screen,
/// and taps the alert there. The iOS daemon's `press_button`, its words
pub(crate) async fn press_button(g: &mut Inner, button: &str, watched: bool) -> Result<(String, bool), Failure> {
    let Some(keycode) = button_keycode(button) else { return Err(Failure::preflight(bad_button())) };
    if keycode == ops::POWER {
        return lock_screen(g).await.map(|t| (t, false));
    }
    ensure_unlocked(g).await?;
    if keycode == ops::HOME {
        return press_home(g, watched).await;
    }
    device(g)?.key(keycode).await?;
    Ok((ictl_l10n::trf!("已按 {button}", "Pressed {button}"), false))
}

/// Home, then the launcher in front ([`oem::OemProfile::launcher_packages`](ictl_android::oem::OemProfile)) within
/// [`HOME_SETTLE`]: "pressed" means the next look sees the home screen. Not there: a system dialog in the way
/// (which Home doesn't close) is reported as the iOS daemon reports an alert after a Home that had no effect; else
/// the app still in front. Pressed once, never again
async fn press_home(g: &mut Inner, watched: bool) -> Result<(String, bool), Failure> {
    let launchers = profile(g).launcher_packages.clone();
    let dev = device(g)?;
    dev.key(ops::HOME).await?;
    let deadline = Instant::now() + HOME_SETTLE;
    let app = loop {
        let app = dev.foreground().await.ok().flatten().unwrap_or_default();
        if launchers.contains(&app) {
            return Ok((ictl_l10n::tr!("已按 home", "Pressed home").into(), false));
        }
        if Instant::now() >= deadline {
            break app;
        }
        tokio::time::sleep(HOME_POLL).await;
    };
    if let Ok((_, Some(text))) = alert::alert_check(g).await {
        let text = blocking(&text);
        let said = if watched {
            // the person at the control page sees the alert, and taps it there
            ictl_l10n::trf!(
                "{text},按 Home 没有生效,先点弹窗上的按钮",
                "{text}, pressing Home had no effect; first tap a button on the alert"
            )
        } else {
            ictl_l10n::trf!(
                "{text},按 Home 没有生效,没有再按;{TAP_ALERT}",
                "{text}, pressing Home had no effect, not pressed again; {TAP_ALERT_EN}"
            )
        };
        return Ok((said, true));
    }
    Ok((
        ictl_l10n::trf!(
            "已按 home,但前台还是 {app},先截图看看",
            "Pressed home, but the foreground is still {app}; take a screenshot"
        ),
        false,
    ))
}

/// Locks the screen with the power key, unless it is locked already: pressed on a dark screen, the key turns it on.
/// A lock state that can't be told is no answer either, and nothing is pressed. Once pressed, the lock screen is
/// waited for up to [`LOCK_WAIT`]; the key is never pressed a second time. The iOS daemon's `lock_screen` and
/// `run_hid_lock`, their words
async fn lock_screen(g: &mut Inner) -> Result<String, Failure> {
    let dev = device(g)?;
    let check = dev.lock_state().await.map_err(|f| Failure::preflight(f.message))?;
    if check.uncertain {
        return Err(Failure::preflight(ictl_l10n::tr!(
            "看不出手机锁没锁,没有按电源键(屏幕熄着时按会把它点亮);先截图看看",
            "Can't tell whether the phone is locked, so the power key wasn't pressed (on a dark screen it would turn it on); take a screenshot first"
        )));
    }
    if !check.locked {
        dev.key(ops::POWER).await?;
        let deadline = Instant::now() + LOCK_WAIT;
        while !dev.lock_state().await.is_ok_and(|c| c.locked) {
            if Instant::now() >= deadline {
                let secs = LOCK_WAIT.as_secs();
                return Err(Failure::readback(ictl_l10n::trf!(
                    "按了电源键,{secs} 秒内没看到锁屏(没设锁屏方式时安卓只是关掉屏幕);先截图看看屏幕现在的样子",
                    "Pressed the power key, but the phone wasn't seen locked within {secs} s (with no screen lock set, Android only turns the screen off); take a screenshot to see the screen as it is now"
                )));
            }
            tokio::time::sleep(LOCK_POLL).await;
        }
    }
    g.unlock.unlocked_at = None;
    Ok(ictl_l10n::tr!("已锁屏", "Locked").into())
}
