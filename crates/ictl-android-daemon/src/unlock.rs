//! The lock screen before a tool looks or acts. A phone locked with a PIN saved for it (`iphone-control passcode
//! set`) is unlocked with that PIN ([`pin`], through the device: [`OnDevice`]); one with a passcode and no PIN saved,
//! or whose auto-unlock is off after a failure, is left alone and the tool refused before anything is sent; one
//! without a passcode is woken and its keyguard dismissed. A dark screen with no keyguard (no screen lock, the screen
//! timed out) is woken too: a dark display drops what is injected. The iOS daemon's `ensure_unlocked`
//! (`ictl-daemon/src/tools/mod.rs`), its cache and its note in the answer.

use std::time::{Duration, Instant};

use ictl_android::identity::DeviceId;
use ictl_android::keyguard::Bouncer;
use ictl_android::ops::{AndroidOps, ENTER, WAKEUP};
use ictl_behavior::{Failure, LockCheck, Surface};
use ictl_protocol::{Delivery, FailureStage, Response};
use ictl_unlock::DeviceFlag;

use crate::core::Inner;
use crate::dispatch::agent_unavailable;
use crate::notify::Event;
use crate::secrets::Secrets;
use crate::tools::keys::read_screen_dark;

use pin::{Keyguard, PinKey, PinOutcome, PinTiming, enter_pin};

mod pin;
#[cfg(test)]
mod tests;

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
/// The longest a shell command of the PIN's unlock may take (the spec's step 7: every step has a short timeout)
const PIN_SHELL_TIMEOUT: Duration = Duration::from_secs(3);
/// Between the wake and the swipe that brings up the bouncer (the Pixel spike)
const WAKE_TO_SWIPE: Duration = Duration::from_millis(600);
/// Whether the user was unlocked since the phone started: its state's name, the same in every language
const USER_STATE: &str = "am get-started-user-state 0";
/// `KEYCODE_0`; `KEYCODE_1` to `KEYCODE_9` follow it
const KEYCODE_0: u32 = 7;
/// `KEYCODE_DEL`
const KEYCODE_DEL: u32 = 67;

/// What is known of the lock screen, kept with the device ([`Inner::unlock`])
#[derive(Debug, Default)]
pub(crate) struct Unlock {
    /// When the phone was last seen unlocked: within [`UNLOCK_CACHE_TTL`] it isn't asked again
    pub(crate) unlocked_at: Option<Instant>,
    /// When the last unlock found a passcode (the keyguard stayed once dismissed) or failed with the saved PIN;
    /// `None` once the phone is seen unlocked. Within [`PASSCODE_RECHECK`] a locked phone isn't woken (nor its PIN
    /// tried) again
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

/// The phone unlocked before a tool looks or acts. Not locked: `None`. Locked, with a PIN saved for it: unlocked
/// with the PIN ([`enter_pin`]), `Some(took)`; any other end of it refused before anything of the tool is sent. With a
/// PIN saved but auto-unlock off after a failure: refused, not even woken. Locked with no PIN saved: woken (`WAKEUP`),
/// its keyguard dismissed, and asked again until it is surely gone: `Some(took)`; a keyguard that stays (or can't be
/// told gone) has a passcode: refused before anything of the tool is sent. After either refusal, for
/// [`PASSCODE_RECHECK`] a phone still locked is refused without being woken again (nor its PIN tried), as it is
/// within an uncertain lock's while ([`Unlock::uncertain_at`]). Not locked but dark: woken ([`wake_dark`]).
///
/// A lock state that can't be told for sure (`uncertain`) isn't taken as unlocked before input, and no PIN is typed
/// for it: the phone is woken and its keyguard dismissed once, then read again ([`dismiss`]); sure it is unlocked, it
/// goes ahead (`None`: it may not have been locked), still not sure, refused before anything of the tool is sent, as
/// a passcode is, and for [`PASSCODE_RECHECK`] ([`Unlock::uncertain_at`]) only read again, not woken. Within a
/// passcode's [`PASSCODE_RECHECK`] it is refused at once. A look goes on whatever: [`ensure_unlocked_for_look`]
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
    // read before the device is taken (it holds `g`): what is saved to unlock it, looked at only once locked
    let secrets = g.secrets.clone();
    let id = g.current.as_ref().map(|c| c.id.clone());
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
            return Err(refusal(&secrets, id.as_ref()));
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
    // within either cooldown a locked phone was woken and dismissed (or its PIN tried) a moment ago: not again (its
    // PIN screen raised at every call); refused at once
    let woken_lately = passcode_lately || uncertain_lately;
    if woken_lately {
        g.unlock.unlocked_at = None;
        return Err(refusal(&secrets, id.as_ref()));
    }
    match saved(&secrets, id.as_ref()) {
        // a failure turned auto-unlock off: the phone isn't even woken until unlock-reset
        Saved::Off => {
            g.unlock.unlocked_at = None;
            return Err(disabled_refusal());
        }
        // `wm dismiss-keyguard` only raises the fingerprint bouncer of a phone with a passcode: the PIN instead
        Saved::Pin(pin, flag) => {
            let out = enter_pin(&mut OnDevice(dev), &pin, &flag, &PinTiming::default()).await;
            drop(pin);
            return after_pin(g, out, &flag, t0);
        }
        Saved::Nothing => {}
    }
    let gone = dismiss(dev).await;
    g.unlock.unlocked_at = None;
    if !gone? {
        // a passcode is said to be known only once a dismiss ran here and the keyguard stayed
        g.unlock.passcode_at = Some(Instant::now());
        return Err(refusal(&secrets, id.as_ref()));
    }
    Ok(Some(unlocked(g, t0)))
}

/// The phone was surely unlocked for this request, `t0` when it began: kept as unlocked, the time it took for the
/// answer's note ([`with_unlock_note`]), and what was read of the lock screen forgotten
fn unlocked(g: &mut Inner, t0: Instant) -> Duration {
    let took = t0.elapsed();
    tracing::info!(
        "{}",
        ictl_l10n::log_trf!("已自动解锁(用时 {:.1} 秒)", "Unlocked automatically ({:.1} s)", took.as_secs_f64())
    );
    g.unlock = Unlock { unlocked_at: Some(Instant::now()), took: Some(took), ..Unlock::default() };
    // what was read was the lock screen
    g.cache.elements = None;
    g.cache.screenshot = None;
    took
}

/// What is saved to unlock the phone controlled ([`saved`])
enum Saved {
    /// No PIN (or no device): the phone is woken and its keyguard dismissed, as without a passcode
    Nothing,
    /// A PIN, and the device's record of auto-unlock being disabled, which isn't there
    Pin(String, DeviceFlag),
    /// A PIN, but auto-unlock is off for the device after a failure
    Off,
}

/// The PIN saved for `id`, read now (never kept past this unlock). A passcode file that can't be read counts as none,
/// which the log says (without its content)
fn saved(secrets: &Secrets, id: Option<&DeviceId>) -> Saved {
    let Some(id) = id else { return Saved::Nothing };
    match secrets.read_passcode(id) {
        Ok(Some(pin)) => {
            let flag = secrets.flag(id);
            if flag.is_disabled() { Saved::Off } else { Saved::Pin(pin, flag) }
        }
        Ok(None) => Saved::Nothing,
        Err(e) => {
            tracing::warn!(
                "{}",
                ictl_l10n::log_trf!(
                    "读不了锁屏密码文件，当作没保存:{e}",
                    "Couldn't read the passcode file, so it counts as not saved: {e}"
                )
            );
            Saved::Nothing
        }
    }
}

/// How the PIN's unlock ended, for the request: unlocked, it goes on as a dismiss that worked; anything else is
/// refused before anything of the tool is sent, and for [`PASSCODE_RECHECK`] the phone isn't tried nor woken again.
/// Auto-unlock turned off by it (a wrong PIN, or a doubt after the record was written) is an alert
/// ([`Event::UnlockDisabled`])
fn after_pin(g: &mut Inner, out: PinOutcome, flag: &DeviceFlag, t0: Instant) -> Result<Option<Duration>, Failure> {
    // what was read was the lock screen, which the attempt changed
    g.cache.elements = None;
    g.cache.screenshot = None;
    let why = match out {
        PinOutcome::Unlocked => return Ok(Some(unlocked(g, t0))),
        PinOutcome::NotTried(why) | PinOutcome::NotSubmitted(why) => why,
        PinOutcome::Wrong => {
            g.alerts.push(Event::UnlockDisabled);
            tracing::warn!(
                "{}",
                ictl_l10n::log_tr!(
                    "保存的锁屏密码没能解锁手机，这台设备的自动解锁已停用(unlock-reset 可恢复)",
                    "The saved passcode didn't unlock the phone; auto-unlock is off for this device until unlock-reset"
                )
            );
            ictl_l10n::tr!(
                "保存的锁屏密码没能解锁手机，这台手机的自动解锁已停用。请用 iphone-control passcode set 核对密码，再运行 iphone-control unlock-reset",
                "The saved passcode didn't unlock the phone; auto-unlock is now off for it. Check it with iphone-control \
                 passcode set, then run iphone-control unlock-reset"
            )
            .to_owned()
        }
        // the record says whether auto-unlock is off now: one written before the doubt stays
        PinOutcome::Unsure(why) if flag.is_disabled() => {
            g.alerts.push(Event::UnlockDisabled);
            ictl_l10n::trf!(
                "{why}。这台手机的自动解锁已停用：请手动解锁，用 iphone-control passcode set 核对密码，再运行 iphone-control unlock-reset",
                "{why}. Auto-unlock is now off for this phone: unlock it by hand, check the passcode with iphone-control \
                 passcode set, then run iphone-control unlock-reset"
            )
        }
        PinOutcome::Unsure(why) => {
            ictl_l10n::trf!("{why}。请手动解锁", "{why}. Unlock it by hand")
        }
    };
    g.unlock.unlocked_at = None;
    g.unlock.passcode_at = Some(Instant::now());
    Err(Failure::preflight(why))
}

/// A phone that stays locked and wasn't unlocked here, refused before anything of the tool is sent, in the words of
/// what is saved for it: no PIN, a PIN whose auto-unlock is off, or a PIN not tried this time (tried a moment ago,
/// or the lock state can't be told)
fn refusal(secrets: &Secrets, id: Option<&DeviceId>) -> Failure {
    match id {
        Some(id) if secrets.has_passcode(id) && secrets.flag(id).is_disabled() => disabled_refusal(),
        Some(id) if secrets.has_passcode(id) => Failure::preflight(ictl_l10n::tr!(
            "手机已锁定，这次没有用保存的 PIN 自动解锁(刚试过，或读不准锁屏状态);请手动解锁",
            "The phone is locked and wasn't unlocked with the saved PIN this time (it was tried a moment ago, or the \
             lock state can't be told for sure); unlock it by hand"
        )),
        _ => Failure::preflight(ictl_l10n::tr!(
            "手机已锁定且设有锁屏密码，没有保存它的 PIN;请手动解锁，或者如果是数字 PIN,用 iphone-control passcode set 保存后即可自动解锁",
            "The phone is locked with a passcode and no PIN is saved for it; unlock it by hand, or, if it is a PIN, \
             save it with iphone-control passcode set to unlock automatically"
        )),
    }
}

/// A phone with a PIN saved whose auto-unlock is off after an earlier failure: not woken, refused
fn disabled_refusal() -> Failure {
    Failure::preflight(ictl_l10n::tr!(
        "手机已锁定且设有锁屏密码；自动解锁之前失败过已停用，请手动解锁、核对密码后运行 iphone-control unlock-reset",
        "The phone is locked with a passcode; auto-unlock is off after an earlier failure. Unlock it by hand, check the \
         passcode, then run iphone-control unlock-reset"
    ))
}

/// The device as [`enter_pin`] needs it. The keys go one shell command each (`input keyevent`), never the code in
/// one line; nothing here logs a key or quotes its command
struct OnDevice<'a, D>(&'a mut D);

impl<D: AndroidOps> Keyguard for OnDevice<'_, D> {
    /// `am get-started-user-state 0`: `RUNNING_UNLOCKED` once the user was unlocked since the start, `RUNNING_LOCKED`
    /// before (BFU), names the same in every language
    async fn user_unlocked(&mut self) -> Result<Option<bool>, Failure> {
        let out = self.0.shell(USER_STATE, PIN_SHELL_TIMEOUT).await?;
        let said = String::from_utf8_lossy(&out.stdout);
        Ok(if said.contains("RUNNING_UNLOCKED") {
            Some(true)
        } else if said.contains("RUNNING_LOCKED") {
            Some(false)
        } else {
            None
        })
    }

    /// `WAKEUP`, a moment for the screen to come on, then a swipe up from mid-screen. The wait for the bouncer after
    /// it is [`enter_pin`]'s
    async fn raise(&mut self) -> Result<(), Failure> {
        self.0.key(WAKEUP).await?;
        tokio::time::sleep(WAKE_TO_SWIPE).await;
        let s = self.0.screen().await?;
        let x = s.width / 2.0;
        self.0.swipe((x, s.height * 0.62), (x, s.height * 0.12), 0.1).await
    }

    async fn bouncer(&mut self) -> Result<Bouncer, Failure> {
        self.0.bouncer().await
    }

    /// Any failure (an error, a command that didn't exit 0) is one fixed message: the command, the device's words
    /// about it, would show the key
    async fn press(&mut self, key: PinKey) -> Result<(), Failure> {
        let code = match key {
            PinKey::Digit(d) => KEYCODE_0 + u32::from(d),
            PinKey::Delete => KEYCODE_DEL,
            PinKey::Enter => ENTER,
        };
        match self.0.shell(&format!("input keyevent {code}"), PIN_SHELL_TIMEOUT).await {
            Ok(out) if out.code == 0 => Ok(()),
            _ => Err(Failure::action(
                Delivery::Unknown,
                FailureStage::Send,
                ictl_l10n::tr!("有一个键没能发到锁屏", "A key couldn't be sent to the lock screen"),
            )),
        }
    }

    async fn lock_state(&mut self) -> Result<LockCheck, Failure> {
        self.0.lock_state().await
    }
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
