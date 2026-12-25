//! The tools a request runs on the device, with the device lock held ([`crate::dispatch`] picks one): the status and
//! the screenshot here, the element tree's tools in [`observe`], the system alert in [`alert`], taps and swipes in
//! [`gesture`], typing in [`text`], the buttons in [`keys`], the apps in [`apps`] (whose install and uninstall run
//! without the lock). The iOS daemon's `ictl-daemon/src/tools/`, their words; the loops they share with it are
//! `ictl_behavior::run`'s.

pub(crate) mod alert;
pub(crate) mod apps;
pub(crate) mod gesture;
pub(crate) mod keys;
pub(crate) mod logs;
pub(crate) mod observe;
pub(crate) mod text;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use ictl_android::oem;
use ictl_behavior::run::SHOT_VIA;
use ictl_behavior::{CachedShot, Caches, Failure, LockCheck, Surface};
use ictl_imaging::{self as imaging, fmt_g};
use ictl_protocol::{DeviceState, Response, StatusData};

use crate::core::{Inner, describe_state};
use crate::dev::Dev;
use crate::dispatch::agent_unavailable;
use crate::unlock::ensure_unlocked_for_look;

/// The profile used for a maker that has none of its own
const GENERIC: &str = "generic";
/// The Android version (`getprop`)
const RELEASE_PROP: &str = "ro.build.version.release";
/// The maker (`getprop`)
const MANUFACTURER_PROP: &str = "ro.product.manufacturer";

/// The surface of the agent, or why there is none, as the refusal of a tool that needs it
pub(crate) fn device(g: &mut Inner) -> Result<&mut Dev, Failure> {
    let why = agent_unavailable(&g.state);
    g.surface().ok_or_else(|| Failure::preflight(why))
}

/// [`device`] with what the tools remember of its screen
pub(crate) fn parts(g: &mut Inner) -> Result<(&mut Dev, &mut Caches), Failure> {
    let why = agent_unavailable(&g.state);
    g.surface_and_cache().ok_or_else(|| Failure::preflight(why))
}

/// The maker's profile of the device controlled ([`oem::detect`]); the generic one without a device
pub(crate) fn profile(g: &Inner) -> &'static oem::OemProfile {
    match &g.current {
        Some(c) => oem::detect(&c.props),
        None => oem::detect(&BTreeMap::new()),
    }
}

/// The status for people and agents, and the same as data for programs: the daemon's line first, then, with the
/// agent ready, what the phone says. Built as the iOS daemon's `status` and `wda_status_with`
/// (`ictl-daemon/src/tools/mod.rs`), with the agent for WDA and a line of the platform (spec 5.14)
pub(crate) async fn status(g: &mut Inner) -> (String, StatusData) {
    let daemon_line = ictl_l10n::trf!("守护进程: {}", "Daemon: {}", describe_state(&g.state));
    if g.state != DeviceState::Ready {
        return (daemon_line, StatusData::default());
    }
    let platform = g.current.as_ref().map(|c| platform_line(&c.props)).unwrap_or_default();
    let passcode = g.unlock.passcode_at.is_some();
    let saved = g.current.as_ref().map(|c| &c.id).is_some_and(|id| g.secrets.has_passcode(id));
    let disabled = g.current.as_ref().map(|c| &c.id).is_some_and(|id| g.secrets.flag(id).is_disabled());
    let dev = match device(g) {
        Ok(dev) => dev,
        Err(f) => return (format!("{daemon_line}\n{f}"), StatusData::default()),
    };
    // the agent runs: what is read below goes through adb, a reading that fails says so and nothing else
    let ready = StatusData { wda_ready: true, ..StatusData::default() };
    let read = async {
        let app = dev.foreground().await?.unwrap_or_default();
        let s = dev.screen().await?;
        let check = dev.lock_state().await?;
        Ok::<_, Failure>((app, s, check))
    };
    let (app, s, check) = match read.await {
        Ok(r) => r,
        Err(f) => return (format!("{daemon_line}\n{f}"), ready),
    };
    let LockCheck { locked, uncertain } = check;
    let lock = lock_text(locked, uncertain, passcode, saved, disabled);
    let data = StatusData {
        locked: Some(locked || uncertain),
        possibly_locked: uncertain,
        foreground: Some(app.clone()).filter(|a| !a.is_empty()),
        width: Some(s.width),
        height: Some(s.height),
        ..ready
    };
    let text = ictl_l10n::trf!(
        "{daemon_line}\n代理就绪: True\n锁屏: {lock}\n前台 App: {app}\n屏幕: {}x{} 点\n{platform}",
        "{daemon_line}\nAgent ready: True\nLocked: {lock}\nForeground app: {app}\nScreen: {}x{} points\n{platform}",
        fmt_g(s.width),
        fmt_g(s.height)
    );
    (text, data)
}

/// The status's lock line, in the shape of the iOS daemon's `lock_text` (`ictl-daemon/src/tools/mod.rs`). `seen`: the
/// last unlock found a passcode ([`crate::unlock::Unlock::passcode_at`]); `saved`: a PIN is saved for the phone
/// ([`crate::secrets::Secrets::has_passcode`]); `disabled`: auto-unlock is off after a failure
pub(crate) fn lock_text(locked: bool, uncertain: bool, seen: bool, saved: bool, disabled: bool) -> String {
    if uncertain {
        ictl_l10n::tr!(
            "可能已锁屏(读不准锁屏状态;操作照常进行,不先解锁)",
            "possibly locked (the lock state can't be told for sure; actions go ahead without unlocking first)"
        )
    } else if !locked {
        ictl_l10n::tr!("未锁屏", "unlocked")
    } else if saved && disabled {
        ictl_l10n::tr!(
            "已锁屏(自动解锁之前失败过已停用,需要人工解锁,核对密码后运行 iphone-control unlock-reset)",
            "locked (auto-unlock was disabled after an earlier failure; unlock by hand, check the passcode, then run iphone-control unlock-reset)"
        )
    } else if saved {
        ictl_l10n::tr!("已锁屏(操作时会自动解锁)", "locked (actions unlock automatically)")
    } else if seen {
        ictl_l10n::tr!(
            "已锁屏(没保存锁屏密码,需要人工解锁;数字 PIN 可以用 iphone-control passcode set 保存)",
            "locked (no passcode is saved; unlock by hand, or save a PIN with iphone-control passcode set)"
        )
    } else {
        ictl_l10n::tr!(
            "已锁屏(没设锁屏密码时操作会自动解锁)",
            "locked (actions unlock automatically unless a passcode is set)"
        )
    }
    .to_owned()
}

/// `Platform: Android {version} · {maker}`, and that this maker isn't verified when its profile isn't, or it has none
/// of its own (spec 5.16)
pub(crate) fn platform_line(props: &BTreeMap<String, String>) -> String {
    let profile = oem::detect(props);
    let prop = |key: &str| props.get(key).map(|v| v.trim()).filter(|v| !v.is_empty());
    let version = prop(RELEASE_PROP).unwrap_or("?");
    let maker = prop(MANUFACTURER_PROP).unwrap_or(&profile.name);
    let unverified = if !profile.verified || profile.name == GENERIC {
        ictl_l10n::tr!("(未在这个厂商的设备上验证)", " (not verified on this maker)")
    } else {
        ""
    };
    ictl_l10n::trf!(
        "平台: Android {version} · {maker}{unverified}",
        "Platform: Android {version} · {maker}{unverified}"
    )
}

/// A screenshot, the whole screen in points or `region` zoomed. A picture of this connection no older than
/// `max_age` is used again, unless the phone was unlocked for this request; a new one is kept for the next.
/// The iOS daemon's `screenshot` (`ictl-daemon/src/tools/mod.rs`); a screen that keeps itself out of screenshots
/// (`FLAG_SECURE`) shows black, and the caption says so, unless the screen was woken for this request (it may still be
/// coming on)
pub(crate) async fn screenshot(
    g: &mut Inner,
    region: Option<(f64, f64, f64, f64)>,
    max_age: Duration,
) -> Result<Response, Failure> {
    let started = Instant::now();
    ensure_unlocked_for_look(g).await?;
    let unlock_check = started.elapsed();
    let unlocked_now = g.unlock.took.is_some();
    // a screen woken just now may still be black as it comes on: not said to be protected
    let woke = g.unlock.woke;
    let note = |thumb: &[u8]| if woke { "" } else { secure_note(thumb) };
    let (dev, cache) = parts(g)?;
    // the picture is taken in the rotation this reads ([`Surface::screenshot_png`])
    let stage = Instant::now();
    let screen = dev.screen().await?;
    let display = stage.elapsed();
    if let Some(shot) = reusable_shot(&cache.screenshot, max_age, unlocked_now) {
        let (img, thumb, via) = (Arc::clone(&shot.img), shot.thumb.clone(), shot.via);
        let stage = Instant::now();
        let (jpeg, caption, geometry) =
            on_blocking_thread(move || imaging::answer_decoded(&img, screen, region, via)).await?;
        log_timing(Timing {
            unlock_check,
            display,
            encode: stage.elapsed(),
            total: started.elapsed(),
            ..Timing::default()
        });
        let caption = caption + note(&thumb);
        cache.seen.saw_thumb(thumb);
        return Ok(Response::image(encode(&jpeg), caption, Some(geometry)));
    }
    let stage = Instant::now();
    let png = dev.screenshot_png().await?;
    let agent = stage.elapsed();
    let at = Instant::now();
    let png_len = png.len();
    // `imaging::answer`, keeping the decoded picture for the next request within its `max_age_ms`
    let (img, jpeg, caption, geometry, thumb, decode, resize) = on_blocking_thread(move || {
        let stage = Instant::now();
        let (img, thumb) = imaging::decode_with_thumb(&png)?;
        let decode = stage.elapsed();
        let stage = Instant::now();
        let (jpeg, caption, geometry) = imaging::answer_decoded(&img, screen, region, SHOT_VIA)?;
        Ok((img, jpeg, caption, geometry, thumb, decode, stage.elapsed()))
    })
    .await?;
    log_timing(Timing { unlock_check, display, agent, decode, encode: resize, total: started.elapsed() });
    let caption = caption + note(&thumb);
    // a region is the whole screen's picture too: the next action is compared with all of it
    cache.seen.saw_thumb(thumb.clone());
    cache.screenshot = Some(CachedShot { at, img: Arc::new(img), thumb, png_len, via: SHOT_VIA });
    Ok(Response::image(encode(&jpeg), caption, Some(geometry)))
}

/// Where a screenshot's time went, by stage. A stage a request did not run (the agent and the decoding, when a kept
/// picture is used again) is zero
#[derive(Default)]
struct Timing {
    /// `ensure_unlocked_for_look`
    unlock_check: Duration,
    /// `Surface::screen`
    display: Duration,
    /// `Surface::screenshot_png`: the agent's HTTP call and the base64
    agent: Duration,
    /// `imaging::decode_with_thumb`
    decode: Duration,
    /// `imaging::answer_decoded`: the resize and the JPEG
    encode: Duration,
    total: Duration,
}

/// One line for each screenshot, in milliseconds to a tenth; shown with `ICTL_LOG=ictl_android_daemon::timing=debug`
/// (`docs/dev/android-screenshot-timing.md`)
fn log_timing(t: Timing) {
    let ms = |d: Duration| (d.as_secs_f64() * 10_000.0).round() / 10.0;
    tracing::debug!(
        target: "ictl_android_daemon::timing",
        unlock_check = ms(t.unlock_check),
        display = ms(t.display),
        agent = ms(t.agent),
        decode = ms(t.decode),
        encode = ms(t.encode),
        total = ms(t.total),
        "screenshot"
    );
}

/// The picture kept, when the caller takes one up to `max_age` old (0: never) and the phone wasn't unlocked for this
/// request. The iOS daemon's `reusable_shot` (`ictl-daemon/src/tools/mod.rs`)
fn reusable_shot(cache: &Option<CachedShot>, max_age: Duration, unlocked_now: bool) -> Option<&CachedShot> {
    if max_age.is_zero() || unlocked_now {
        return None;
    }
    cache.as_ref().filter(|shot| shot.at.elapsed() <= max_age)
}

/// The share of a black picture's thumbnail that is black: what isn't may be the status bar's icons, which a
/// protected app doesn't hide
const BLACK_SHARE: f64 = 0.97;
/// A pixel of the thumbnail (grey, 0 to 255) this dark or darker is black
const BLACK_LEVEL: u8 = 8;

/// The note after the caption when the picture is black: the app on screen keeps itself out of screenshots
/// (`FLAG_SECURE`), and the system shows black in its place
fn secure_note(thumb: &[u8]) -> &'static str {
    let black = thumb.iter().filter(|&&p| p <= BLACK_LEVEL).count();
    if !thumb.is_empty() && black as f64 >= thumb.len() as f64 * BLACK_SHARE {
        ictl_l10n::tr!("(屏幕受保护,截图显示为黑色)", " (the screen is protected and shows black)")
    } else {
        ""
    }
}

/// Image work (decoding, scaling, encoding: CPU work) on a blocking thread, in this request's language
async fn on_blocking_thread<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, Failure> {
    let lang = ictl_l10n::lang();
    tokio::task::spawn_blocking(move || ictl_l10n::with_lang(lang, work))
        .await
        .map_err(|e| Failure::msg(ictl_l10n::trf!("图像处理任务异常：{e}", "Image processing task failed: {e}")))?
        .map_err(Failure::msg)
}

fn encode(jpeg: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(jpeg)
}

#[cfg(test)]
pub(crate) mod tests {
    mod apps;
    mod gesture;
    mod keys;
    mod logs;
    mod observe;
    mod text;
    pub(crate) mod unlock;
}
