//! The lock screen before a tool looks or acts: a phone without a passcode is woken and its keyguard dismissed, one
//! with a passcode is left alone and the tool refused before anything is sent (unlocking with the passcode is phase
//! 4). A dark screen with no keyguard (no screen lock, the screen timed out) is woken too: a dark display drops what
//! is injected. The iOS daemon's `ensure_unlocked` (`ictl-daemon/src/tools/mod.rs`), its cache and its note in the
//! answer.

use std::time::{Duration, Instant};

use ictl_android::ops::{AndroidOps, WAKEUP};
use ictl_behavior::{Failure, Surface};
use ictl_protocol::Response;

use crate::core::Inner;
use crate::dispatch::agent_unavailable;
use crate::tools::keys::read_screen_dark;

mod pin;

/// How long the phone seen unlocked counts as unlocked without asking again (the iOS daemon's `UNLOCK_CACHE_TTL`)
pub(crate) const UNLOCK_CACHE_TTL: Duration = Duration::from_millis(1500);
/// How long a passcode found stays known: a phone still locked within it is refused at once, not woken and dismissed
/// again at every call (a look at the lock state, which sends nothing, still lets a phone unlocked by hand through)
pub(crate) const PASSCODE_RECHECK: Duration = Duration::from_secs(30);
/// How long the keyguard may take to go once dismissed: asked again until then
const UNLOCK_WAIT: Duration = Duration::from_secs(1);
/// Between two looks at the keyguard going
const UNLOCK_POLL: Duration = Duration::from_millis(100);
/// `wm dismiss-keyguard` returns at once; this only stops a frozen device from holding the request
const DISMISS_TIMEOUT: Duration = Duration::from_secs(10);
const DISMISS_KEYGUARD: &str = "wm dismiss-keyguard";

/// What is known of the lock screen, kept with the device ([`Inner::unlock`])
#[derive(Debug, Default)]
pub(crate) struct Unlock {
    /// When the phone was last seen unlocked: within [`UNLOCK_CACHE_TTL`] it isn't asked again
    pub(crate) unlocked_at: Option<Instant>,
    /// When the last unlock found a passcode (the keyguard stayed once dismissed); `None` once the phone is seen
    /// unlocked. Within [`PASSCODE_RECHECK`] a locked phone isn't woken again
    pub(crate) passcode_at: Option<Instant>,
    /// The phone was unlocked for the request being answered, which took this long (the answer says so,
    /// [`with_unlock_note`])
    pub(crate) took: Option<Duration>,
    /// When the phone was last woken and dismissed for a lock state that can't be told for sure (`uncertain`) and
    /// stayed so; `None` once it is seen unlocked. Within [`PASSCODE_RECHECK`] such a phone is only looked at, not
    /// woken and dismissed again (its PIN screen raised at every call). Not a passcode: the status doesn't say one
    pub(crate) uncertain_at: Option<Instant>,
    /// The last [`ensure_unlocked`] woke a dark screen with no keyguard: a picture taken now may still be black as it
    /// comes on
    pub(crate) woke: bool,
}

/// The phone unlocked before a tool looks or acts. Not locked: `None`. Locked: woken (`WAKEUP`), its keyguard
/// dismissed, and asked again until it is surely gone: `Some(took)`. A keyguard that stays (or can't be told gone)
/// has a passcode: refused before anything of the tool is sent, and for [`PASSCODE_RECHECK`] a phone still locked is
/// refused without being woken again, as it is within an uncertain lock's while ([`Unlock::uncertain_at`]). Not
/// locked but dark: woken ([`wake_dark`]).
///
/// A lock state that can't be told for sure (`uncertain`) isn't taken as unlocked before input: the phone is woken
/// and its keyguard dismissed once, then read again ([`dismiss`]); sure it is unlocked, it goes ahead (`None`: it
/// may not have been locked), still not sure, refused before anything of the tool is sent, as a passcode is, and for
/// [`PASSCODE_RECHECK`] ([`Unlock::uncertain_at`]) only read again, not woken. Within a passcode's
/// [`PASSCODE_RECHECK`] it is refused at once. A look goes on whatever: [`ensure_unlocked_for_look`]
pub(crate) async fn ensure_unlocked(g: &mut Inner) -> Result<Option<Duration>, Failure> {
    ensure(g, Use::Input).await
}

/// [`ensure_unlocked`] before a tool that only looks (a screenshot, the element tree, a wait): a lock state still
/// uncertain once woken and dismissed (or within the cooldowns) doesn't refuse it; it goes on as before phase 3b, a
/// dark screen woken, and nothing is kept as unlocked
pub(crate) async fn ensure_unlocked_for_look(g: &mut Inner) -> Result<Option<Duration>, Failure> {
    ensure(g, Use::Look).await
}

/// What the phone is unlocked for ([`ensure`])
#[derive(Debug, Clone, Copy, PartialEq)]
enum Use {
    /// A tool that only looks
    Look,
    /// A tool that sends input (taps, keys, text, launches)
    Input,
}

async fn ensure(g: &mut Inner, to: Use) -> Result<Option<Duration>, Failure> {
    g.unlock.woke = false;
    if g.unlock.unlocked_at.is_some_and(|t| t.elapsed() < UNLOCK_CACHE_TTL) {
        return Ok(None);
    }
    let t0 = Instant::now();
    let passcode_lately = g.unlock.passcode_at.is_some_and(|t| t.elapsed() < PASSCODE_RECHECK);
    let uncertain_lately = g.unlock.uncertain_at.is_some_and(|t| t.elapsed() < PASSCODE_RECHECK);
    let why = agent_unavailable(&g.state);
    let Some(dev) = g.surface() else { return Err(Failure::preflight(why)) };
    let check = dev.lock_state().await.map_err(not_sent)?;
    if check.uncertain {
        // minor 3 of the 3a final review: a keyguard the dump can't confirm gone may still take the tap. Woken and
        // dismissed once, then only read for a while: never the PIN screen raised at every call
        let round = !passcode_lately && !uncertain_lately;
        let sure = round && dismiss(dev).await?;
        // a look goes on, as before; a dark screen is woken (no dismiss: no PIN screen raised)
        let woke = !round && to == Use::Look && wake_dark(dev).await?;
        if sure {
            g.unlock.unlocked_at = Some(Instant::now());
            g.unlock.passcode_at = None;
            g.unlock.uncertain_at = None;
        } else if round {
            g.unlock.uncertain_at = Some(Instant::now());
        }
        if !sure && to == Use::Input {
            return Err(passcode_refusal());
        }
        // woken (a look after the round, too): a picture taken now may still be black as the screen comes on, and
        // what was read may be the lock screen
        if round || woke {
            g.unlock.woke = true;
            g.cache.elements = None;
            g.cache.screenshot = None;
        }
        return Ok(None);
    }
    if !check.locked {
        let woke = wake_dark(dev).await?;
        g.unlock.unlocked_at = Some(Instant::now());
        g.unlock.passcode_at = None;
        g.unlock.uncertain_at = None;
        if woke {
            g.unlock.woke = true;
            // what was read was a dark screen
            g.cache.elements = None;
            g.cache.screenshot = None;
        }
        return Ok(None);
    }
    // within either cooldown a locked phone was woken and dismissed a moment ago: not again (its PIN screen raised
    // at every call); refused at once
    let woken_lately = passcode_lately || uncertain_lately;
    let gone = if woken_lately { Ok(false) } else { dismiss(dev).await };
    g.unlock.unlocked_at = None;
    if !gone? {
        // a passcode is said to be known only once a dismiss ran here and the keyguard stayed
        if !woken_lately {
            g.unlock.passcode_at = Some(Instant::now());
        }
        return Err(passcode_refusal());
    }
    let took = t0.elapsed();
    tracing::info!(
        "{}",
        ictl_l10n::log_trf!("已自动解锁(用时 {:.1} 秒)", "Unlocked automatically ({:.1} s)", took.as_secs_f64())
    );
    g.unlock = Unlock { unlocked_at: Some(Instant::now()), took: Some(took), ..Unlock::default() };
    // what was read was the lock screen
    g.cache.elements = None;
    g.cache.screenshot = None;
    Ok(Some(took))
}

/// A phone that stays locked once woken and dismissed: it has a passcode (or its lock can't be told gone), refused
/// before anything of the tool is sent
fn passcode_refusal() -> Failure {
    Failure::preflight(ictl_l10n::tr!(
        "手机已锁定且设有锁屏密码，安卓版暂不支持自动解锁；请手动解锁",
        "The phone is locked with a passcode; automatic unlock isn't available on Android yet, unlock it by hand"
    ))
}

/// Wakes the phone and dismisses its keyguard; whether it went within [`UNLOCK_WAIT`]. Only a read that is sure the
/// phone is unlocked counts: one that can't tell (`uncertain`) is asked again, and at the end counts as still locked
async fn dismiss<D: Surface + AndroidOps>(dev: &mut D) -> Result<bool, Failure> {
    dev.key(WAKEUP).await.map_err(not_sent)?;
    dev.shell(DISMISS_KEYGUARD, DISMISS_TIMEOUT).await.map_err(not_sent)?;
    let t1 = tokio::time::Instant::now();
    loop {
        let check = dev.lock_state().await.map_err(not_sent)?;
        if !check.locked && !check.uncertain {
            return Ok(true);
        }
        if t1.elapsed() >= UNLOCK_WAIT {
            return Ok(false);
        }
        tokio::time::sleep(UNLOCK_POLL).await;
    }
}

/// A screen that is dark ([`read_screen_dark`]: asleep, or the always-on display) with no keyguard woken with
/// `WAKEUP`, sent once, then looked at until it is lit, for [`UNLOCK_WAIT`] at most. Whether it was woken. A screen
/// whose state can't be read is left as it is (as before this look existed); one that stays dark is a refusal before
/// anything of the tool is sent. `WAKEUP` is no input of the tool, and does nothing on a lit screen
async fn wake_dark<D: AndroidOps>(dev: &mut D) -> Result<bool, Failure> {
    if read_screen_dark(dev).await != Some(true) {
        return Ok(false);
    }
    dev.key(WAKEUP).await.map_err(not_sent)?;
    let t1 = tokio::time::Instant::now();
    loop {
        match read_screen_dark(dev).await {
            Some(true) if t1.elapsed() >= UNLOCK_WAIT => {
                return Err(Failure::preflight(ictl_l10n::tr!(
                    "屏幕是黑的,按了唤醒键也没亮,别的什么都没发;请看一下手机",
                    "The screen is dark and didn't turn on after the wake key; nothing else was sent. Check the phone"
                )));
            }
            Some(true) => tokio::time::sleep(UNLOCK_POLL).await,
            // lit, or no longer readable: on as before
            _ => return Ok(true),
        }
    }
}

/// A failure on the way to the tool: nothing of the tool was sent
fn not_sent(f: Failure) -> Failure {
    Failure::preflight(f.message)
}

/// Says in a request's answer that the phone was unlocked for it first, and how long that took: on the first line,
/// like the other notes about what was done. Copy of the iOS daemon's `with_unlock_note`
/// (`ictl-daemon/src/core/dispatch.rs`), its words
pub(crate) fn with_unlock_note(r: Response, unlocked: Option<Duration>) -> Response {
    let Some(took) = unlocked else { return r };
    let note = ictl_l10n::trf!(
        "(手机锁着,先自动解锁了,用时 {:.1} 秒)",
        " (the phone was locked and was unlocked first, which took {:.1} s)",
        took.as_secs_f64()
    );
    let add = |s: String| match s.split_once('\n') {
        Some((first, rest)) => format!("{first}{note}\n{rest}"),
        None => s + &note,
    };
    match r {
        Response::Text { text, outcome, data, device } => Response::Text { text: add(text), outcome, data, device },
        Response::Image { jpeg_base64, caption, geometry, device } => {
            Response::Image { jpeg_base64, caption: add(caption), geometry, device }
        }
        Response::Error { message, retry_as_gesture, failure } => {
            Response::Error { message: add(message), retry_as_gesture, failure }
        }
    }
}
