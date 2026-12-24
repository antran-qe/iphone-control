//! Entering the saved PIN on the keyguard's PIN bouncer, one digit at a time, the entry read after each: the spec's
//! "Quy trình mở khóa", steps 1 to 6 (`docs/superpowers/specs/2026-12-23-android-phase4b-passcode-unlock-design.md`).
//! Generic over [`Keyguard`], so it is tested against a fake keyguard; `ensure` gives it the device.
//!
//! What it guards against is a wrong attempt counted on the phone without anyone knowing (Android locks the phone
//! for a while after five, some phones wipe themselves after more):
//! - nothing is typed before a ready PIN bouncer was read and its entry emptied;
//! - no key goes to a PIN pad that isn't taking input: a pad that stops taking input after a digit may be checking
//!   the code (a PIN that confirms itself), and an Enter then could submit it again or land in the app behind;
//! - the device's disable record ([`DeviceFlag::disable`]) is on disk before the second digit, as on iOS: from it on
//!   any digit may complete a code the phone checks (the last one, a repeated key, a PIN that confirms itself);
//! - once the whole code may have been submitted nothing is sent again, and the record is removed only when the
//!   phone is read surely unlocked, or when the code was surely not submitted.
//!
//! Neither the PIN nor any digit of it is put in a reason or a log line; the reasons hold no digit at all.

use std::future::Future;
use std::time::Duration;

use ictl_android::keyguard::{Bouncer, PinPad};
use ictl_behavior::{Failure, LockCheck};
use ictl_unlock::DeviceFlag;
use tokio::time::{Instant, sleep};

/// The shortest and longest PIN Android takes
const PIN_LEN: std::ops::RangeInclusive<usize> = 4..=16;
/// How many more times an entry showing fewer digits than were pressed is read before it counts: a read right after
/// the key may come before the entry shows it, and a digit taken as swallowed removes the record
const SETTLE_READS: usize = 3;

/// A key sent to the bouncer. Its `Debug` shows a digit of the PIN: never log it
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PinKey {
    /// `0` to `9`
    Digit(u8),
    /// Removes the entry's last digit
    Delete,
    /// Submits the entry
    Enter,
}

/// The lock screen as [`enter_pin`] needs it. The futures are `Send`, as [`ictl_android::ops::AndroidOps`]'s are:
/// a request's future must be
pub(crate) trait Keyguard: Send {
    /// Whether the user was unlocked since the phone started: `Some(false)` before the first unlock after a boot
    /// (BFU), `None` when it can't be told
    fn user_unlocked(&mut self) -> impl Future<Output = Result<Option<bool>, Failure>> + Send;

    /// Wakes the phone and swipes up from mid-screen to bring up the bouncer. Any wait between the wake and the swipe
    /// is the implementation's; the wait for the bouncer to come in afterwards is [`PinTiming::after_raise`]
    fn raise(&mut self) -> impl Future<Output = Result<(), Failure>> + Send;

    /// What the keyguard shows now ([`ictl_android::keyguard::bouncer_of`])
    fn bouncer(&mut self) -> impl Future<Output = Result<Bouncer, Failure>> + Send;

    /// Sends one key. An error must not quote the key or the command that sent it
    fn press(&mut self, key: PinKey) -> impl Future<Output = Result<(), Failure>> + Send;

    /// Whether the phone is locked
    fn lock_state(&mut self) -> impl Future<Output = Result<LockCheck, Failure>> + Send;
}

/// How [`enter_pin`] ended. A reason is for the user (in the request's language) and holds no digit
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PinOutcome {
    /// The phone is surely unlocked; the record, if one was written, removed
    Unlocked,
    /// Nothing was typed: a phone not unlocked since it started, no PIN bouncer (a password or pattern, only the
    /// fingerprint screen), a PIN pad not taking input (locked out), an entry that wouldn't empty into a pad taking
    /// input, a saved code that is no PIN. No record was written
    NotTried(String),
    /// Digits were typed but surely not submitted (one was swallowed, or the record couldn't be written before the
    /// second): the entry emptied as far as it would, no record left. Not a wrong attempt
    NotSubmitted(String),
    /// The whole code was submitted and the phone stayed locked: the record kept, nothing sent again
    Wrong,
    /// It can't be told whether a code was submitted (the bouncer changed or couldn't be read while typing, the pad
    /// stopped taking input after a digit, the entry showed more digits than pressed, the result after the code
    /// couldn't be read): the record kept when one was written, nothing sent again, the phone still locked or
    /// unreadable
    Unsure(String),
}

/// The waits of [`enter_pin`]
#[derive(Debug, Clone, Copy)]
pub(crate) struct PinTiming {
    /// After [`Keyguard::raise`], for the bouncer to come in
    pub(crate) after_raise: Duration,
    /// After a key, before the entry is read
    pub(crate) after_key: Duration,
    /// How long the phone is asked whether it unlocked, once the code went or may have gone
    pub(crate) confirm: Duration,
    /// Between two reads of the lock state, or of an entry that doesn't show the digit yet
    pub(crate) poll: Duration,
}

impl Default for PinTiming {
    /// The Pixel spike: the bouncer is in about 0.8 s after the swipe (the 0.6 s after the wake is
    /// [`Keyguard::raise`]'s). A four-digit PIN waits about 1.4 s in all here, which with the device's own reads and
    /// keys keeps the whole run under about 5 s
    fn default() -> Self {
        Self {
            after_raise: Duration::from_millis(800),
            after_key: Duration::from_millis(100),
            confirm: Duration::from_secs(2),
            poll: Duration::from_millis(100),
        }
    }
}

/// Unlocks the phone with `pin`: the spec's steps 1 to 6.
/// 1. Not unlocked since it started (BFU): [`PinOutcome::NotTried`]. Can't be told: on, the bouncer decides.
/// 2. Raised, the bouncer read; no PIN bouncer: raised once more and read again. Still none, or a PIN pad that isn't
///    ready: [`PinOutcome::NotTried`] ([`PinOutcome::Unlocked`] if there is no bouncer because the phone is unlocked).
/// 3. Digits left in the entry: deleted, at most their number + 2 times; it doesn't empty one digit at a time into a
///    ready pad: [`PinOutcome::NotTried`]. The first digit goes only after a read of an empty, ready entry.
/// 4. Each digit pressed, then the entry read: it must show one digit more and still take input. The record is
///    written before the second. A pad that no longer takes input may be checking the code: nothing more is sent, the
///    phone is asked whether it unlocked, and if not, [`PinOutcome::Unsure`].
///    One digit short before the last, and the entry then empties one Delete at a time: swallowed, surely not
///    submitted ([`PinOutcome::NotSubmitted`], the record removed). One short at the last digit, an entry that won't
///    empty that way, more digits than pressed, fewer than one short (an entry emptied, as a wrong code that confirms
///    itself leaves it), the bouncer gone or unreadable: the phone is asked whether it unlocked, and if not,
///    [`PinOutcome::Unsure`].
/// 5. All digits in and the bouncer read once more, still showing them all and taking input: Enter, once. Read any
///    other way, it may have confirmed the code itself: no Enter, the phone asked as in 4.
/// 6. The phone asked for [`PinTiming::confirm`]: unlocked, [`PinOutcome::Unlocked`]; still locked,
///    [`PinOutcome::Wrong`].
pub(crate) async fn enter_pin<K: Keyguard>(k: &mut K, pin: &str, flag: &DeviceFlag, t: &PinTiming) -> PinOutcome {
    let digits: Vec<u8> = pin.bytes().map(|b| b.wrapping_sub(b'0')).collect();
    if !PIN_LEN.contains(&digits.len()) || digits.iter().any(|d| *d > 9) {
        return PinOutcome::NotTried(no_pin().into());
    }
    // 1. Before the first unlock after a boot
    if let Ok(Some(false)) = k.user_unlocked().await {
        return PinOutcome::NotTried(bfu().into());
    }
    // 2. The PIN pad
    let dots = match open_pad(k, t).await {
        Ok(dots) => dots,
        Err(out) => return out,
    };
    // 3. What someone left in the entry
    if !empty_entry(k, dots, t).await {
        return PinOutcome::NotTried(wont_empty().into());
    }
    // 4. Digit by digit
    let mut recorded = false;
    for (i, &d) in digits.iter().enumerate() {
        let want = i + 1;
        if want == 2 {
            if let Err(e) = flag.disable(record_why()) {
                tracing::warn!(
                    "{}",
                    ictl_l10n::log_trf!(
                        "写不了自动解锁的停用记录，PIN 没有接着输:{e}",
                        "Couldn't write the auto-unlock disable record, so the PIN wasn't entered further: {e}"
                    )
                );
                empty_entry(k, 1, t).await;
                return PinOutcome::NotSubmitted(no_record().into());
            }
            recorded = true;
        }
        if k.press(PinKey::Digit(d)).await.is_err() {
            return doubt(k, flag, recorded, t, changed()).await;
        }
        sleep(t.after_key).await;
        match read_entry(k, want, t).await {
            // not taking input: SystemUI may be checking a PIN that confirms itself (as long as the code typed, or a
            // saved code longer than the phone's). Another key could submit it again or land in the app behind
            Ok(Bouncer::Pin(PinPad { ready: false, .. })) => return doubt(k, flag, recorded, t, checking()).await,
            Ok(Bouncer::Pin(PinPad { dots, .. })) if dots == want => {}
            // one short at the last digit: a PIN that confirms itself may have taken it and emptied the entry behind
            // a stale read. Not sure, so the record stays (a digit truly swallowed costs only a false disable)
            Ok(Bouncer::Pin(PinPad { dots, .. })) if dots + 1 == want && want == digits.len() => {
                return doubt(k, flag, recorded, t, changed()).await;
            }
            // one short before the last and the bouncer still there: the digit didn't register, the code can't have
            // gone. Surely so only once the entry empties one Delete at a time; else the read may have been stale
            Ok(Bouncer::Pin(PinPad { dots, .. })) if dots + 1 == want => {
                if !empty_entry(k, dots, t).await {
                    return doubt(k, flag, recorded, t, changed()).await;
                }
                return not_submitted(flag, recorded, swallowed());
            }
            // a key taken twice: nothing more is typed (another may complete the code), the entry emptied
            Ok(Bouncer::Pin(PinPad { dots, .. })) if dots > want => {
                empty_entry(k, dots, t).await;
                return unsure(flag, recorded, extra());
            }
            // fewer than one short: the entry emptied, as a wrong code that confirms itself leaves it
            Ok(Bouncer::Pin(_)) => return doubt(k, flag, recorded, t, emptied()).await,
            // the bouncer gone (it may have confirmed the code itself) or unreadable
            _ => return doubt(k, flag, recorded, t, changed()).await,
        }
    }
    // 5. Submit, once, only to a pad read again with the whole code in and taking input. 6. Did it open
    match k.bouncer().await {
        Ok(Bouncer::Pin(PinPad { dots, ready: true })) if dots == digits.len() => {}
        Ok(Bouncer::Pin(PinPad { ready: false, .. })) => return doubt(k, flag, recorded, t, checking()).await,
        _ => return doubt(k, flag, recorded, t, changed()).await,
    }
    tracing::info!("{}", ictl_l10n::log_tr!("PIN 已输完，提交", "PIN entered, submitting"));
    if k.press(PinKey::Enter).await.is_err() {
        return doubt(k, flag, recorded, t, after_code()).await;
    }
    match confirm(k, t).await {
        Opened::Yes => unlocked(flag, recorded),
        Opened::No => {
            // the record's reason says what happened; it stays whether or not this write goes through
            let _ = flag.disable(wrong_why());
            PinOutcome::Wrong
        }
        Opened::Unknown => unsure(flag, recorded, after_code()),
    }
}

/// Step 2: raised, and raised again if no PIN bouncer came; the number of digits in the entry of a ready PIN pad
async fn open_pad<K: Keyguard>(k: &mut K, t: &PinTiming) -> Result<usize, PinOutcome> {
    let mut read = raise_and_read(k, t).await;
    if !matches!(read, Ok(Bouncer::Pin(_))) {
        read = raise_and_read(k, t).await;
    }
    match read {
        Ok(Bouncer::Pin(PinPad { dots, ready: true })) => Ok(dots),
        Ok(Bouncer::Pin(_)) => Err(PinOutcome::NotTried(not_ready().into())),
        Ok(Bouncer::Password | Bouncer::Pattern) => Err(PinOutcome::NotTried(only_pin().into())),
        Ok(Bouncer::None) => match k.lock_state().await {
            Ok(c) if surely_unlocked(c) => Err(PinOutcome::Unlocked),
            _ => Err(PinOutcome::NotTried(no_pad().into())),
        },
        Ok(Bouncer::Other) => Err(PinOutcome::NotTried(no_pad().into())),
        Err(_) => Err(PinOutcome::NotTried(unreadable().into())),
    }
}

async fn raise_and_read<K: Keyguard>(k: &mut K, t: &PinTiming) -> Result<Bouncer, Failure> {
    k.raise().await?;
    sleep(t.after_raise).await;
    k.bouncer().await
}

/// The entry after the `want`-th digit. One showing fewer, and taking input, is read again, up to [`SETTLE_READS`]
/// times [`PinTiming::poll`] apart, before it counts; one not taking input counts at once
async fn read_entry<K: Keyguard>(k: &mut K, want: usize, t: &PinTiming) -> Result<Bouncer, Failure> {
    let mut read = k.bouncer().await;
    for _ in 0..SETTLE_READS {
        if !matches!(&read, Ok(Bouncer::Pin(p)) if p.ready && p.dots < want) {
            break;
        }
        sleep(t.poll).await;
        read = k.bouncer().await;
    }
    read
}

/// Deletes the `dots` digits of the entry, reading it after each Delete, at most `dots + 2` times; whether it emptied
/// one digit at a time, each read a pad taking input (so `true` ends on a read of an empty, ready entry, or on none
/// when `dots` is 0). A Delete never submits anything, but an entry that loses more than one digit at a Delete, a pad
/// that stops taking input (it may be checking a code), or a bouncer gone or unreadable, says the entry wasn't what
/// was read before: `false`, and no Delete more
async fn empty_entry<K: Keyguard>(k: &mut K, dots: usize, t: &PinTiming) -> bool {
    let mut left = dots;
    for _ in 0..dots + 2 {
        if left == 0 {
            break;
        }
        if k.press(PinKey::Delete).await.is_err() {
            return false;
        }
        sleep(t.after_key).await;
        match k.bouncer().await {
            Ok(Bouncer::Pin(p)) if p.ready && p.dots + 1 >= left => left = p.dots,
            _ => return false,
        }
    }
    left == 0
}

/// Whether the phone opened, asked every [`PinTiming::poll`] for [`PinTiming::confirm`]
enum Opened {
    /// Surely unlocked
    Yes,
    /// Surely still locked at the end
    No,
    /// Not sure at the end (a read failed or was uncertain)
    Unknown,
}

async fn confirm<K: Keyguard>(k: &mut K, t: &PinTiming) -> Opened {
    let start = Instant::now();
    loop {
        sleep(t.poll).await;
        let read = k.lock_state().await;
        if matches!(read, Ok(c) if surely_unlocked(c)) {
            return Opened::Yes;
        }
        if start.elapsed() >= t.confirm {
            return match read {
                Ok(LockCheck { locked: true, uncertain: false }) => Opened::No,
                _ => Opened::Unknown,
            };
        }
    }
}

/// A code may have gone: nothing more is sent, not even a Delete; only the lock state is read. The phone asked whether
/// it opened: [`PinOutcome::Unlocked`], else [`PinOutcome::Unsure`] with `why`, the record kept
async fn doubt<K: Keyguard>(
    k: &mut K,
    flag: &DeviceFlag,
    recorded: bool,
    t: &PinTiming,
    why: &'static str,
) -> PinOutcome {
    match confirm(k, t).await {
        Opened::Yes => unlocked(flag, recorded),
        Opened::No | Opened::Unknown => unsure(flag, recorded, why),
    }
}

fn surely_unlocked(c: LockCheck) -> bool {
    !c.locked && !c.uncertain
}

/// The phone is unlocked: the record removed. One that can't be removed leaves the device disabled, which the log
/// says; the phone is unlocked all the same
fn unlocked(flag: &DeviceFlag, recorded: bool) -> PinOutcome {
    if recorded && let Err(e) = flag.clear() {
        tracing::warn!(
            "{}",
            ictl_l10n::log_trf!(
                "PIN 已解锁，但撤不掉自动解锁的停用记录(这台设备的自动解锁停用着，unlock-reset 可恢复):{e}",
                "Unlocked with the PIN, but the auto-unlock disable record couldn't be removed (auto-unlock stays off \
                 for this device until unlock-reset): {e}"
            )
        );
    }
    PinOutcome::Unlocked
}

/// Surely not submitted: the record removed. One that can't be removed is kept, which makes it [`PinOutcome::Unsure`]
fn not_submitted(flag: &DeviceFlag, recorded: bool, why: &'static str) -> PinOutcome {
    if recorded && let Err(e) = flag.clear() {
        tracing::warn!(
            "{}",
            ictl_l10n::log_trf!(
                "PIN 没有提交，但撤不掉自动解锁的停用记录:{e}",
                "The PIN wasn't submitted, but the auto-unlock disable record couldn't be removed: {e}"
            )
        );
        return PinOutcome::Unsure(record_stuck().into());
    }
    PinOutcome::NotSubmitted(why.into())
}

/// Can't be told: the record kept, its reason now `why`
fn unsure(flag: &DeviceFlag, recorded: bool, why: &'static str) -> PinOutcome {
    if recorded {
        // the record is there already; this only gives it the reason
        let _ = flag.disable(why);
    }
    tracing::warn!(
        "{}",
        ictl_l10n::log_tr!(
            "无法确定 PIN 是否已提交，没有再输(已写的停用记录保留)",
            "Can't tell whether the PIN was submitted; nothing more was sent (a disable record written stays)"
        )
    );
    PinOutcome::Unsure(why.into())
}

// The reasons. None holds a digit: they can't show one of the PIN

/// The record's reason while the PIN is being entered (iOS's words)
fn record_why() -> &'static str {
    ictl_l10n::tr!(
        "正在输入密码，未确认结果（若长期存在：上次输入中途出错或进程退出）",
        "entering the passcode, result not confirmed (if this persists: the last attempt failed midway or the process exited)"
    )
}

/// The record's reason once the whole PIN left the phone locked (iOS's words)
fn wrong_why() -> &'static str {
    ictl_l10n::tr!("整串密码输完仍是锁屏状态", "still locked after entering the whole passcode")
}

fn no_pin() -> &'static str {
    ictl_l10n::tr!(
        "保存的锁屏密码不是四到十六位数字的 PIN,什么都没输",
        "The saved passcode isn't a PIN of four to sixteen digits; nothing was typed"
    )
}

fn bfu() -> &'static str {
    ictl_l10n::tr!(
        "手机重启后还没解锁过，需要先手动解锁一次；什么都没输",
        "The phone restarted and hasn't been unlocked since; unlock it by hand once. Nothing was typed"
    )
}

fn not_ready() -> &'static str {
    ictl_l10n::tr!(
        "锁屏的 PIN 键盘现在不接受输入(可能输错太多次被暂时锁定);什么都没输",
        "The lock screen's PIN pad isn't taking input now (perhaps locked out after wrong attempts); nothing was typed"
    )
}

fn only_pin() -> &'static str {
    ictl_l10n::tr!(
        "锁屏要的是密码或图案，只能自动解锁数字 PIN;什么都没输",
        "The lock screen asks for a password or a pattern; only a PIN can be unlocked automatically. Nothing was typed"
    )
}

fn no_pad() -> &'static str {
    ictl_l10n::tr!(
        "没调出锁屏的 PIN 键盘(可能只显示了指纹解锁);什么都没输",
        "The lock screen's PIN pad didn't come up (it may show fingerprint unlock only); nothing was typed"
    )
}

fn unreadable() -> &'static str {
    ictl_l10n::tr!(
        "唤醒手机或读取锁屏界面失败；什么都没输",
        "Couldn't wake the phone or read its lock screen; nothing was typed"
    )
}

fn wont_empty() -> &'static str {
    ictl_l10n::tr!(
        "PIN 输入框里已经有内容，删不掉；什么都没输",
        "The PIN entry already holds digits that couldn't be deleted; nothing was typed"
    )
}

fn no_record() -> &'static str {
    ictl_l10n::tr!(
        "记不下自动解锁的保护记录，后面的位都没输，输入框已清空",
        "Couldn't record the auto-unlock safeguard, so nothing more was typed; the entry was cleared"
    )
}

fn swallowed() -> &'static str {
    ictl_l10n::tr!(
        "有一位没输进去，PIN 没有提交，输入框已清空；这次不算输错",
        "A digit didn't register, so the PIN wasn't submitted and the entry was cleared; this isn't a wrong attempt"
    )
}

fn extra() -> &'static str {
    ictl_l10n::tr!(
        "输入框里的位数比按下的多(按键可能重复了),没有再输，输入框已清空；手机仍锁着",
        "The entry showed more digits than were pressed (a key may have repeated); nothing more was typed and the \
         entry was cleared. The phone is still locked"
    )
}

fn emptied() -> &'static str {
    ictl_l10n::tr!(
        "输入途中输入框被清空了(可能已自行提交),没有再输；手机仍锁着，无法确定是否算输错",
        "The entry emptied while the PIN was being entered (it may have submitted itself); nothing more was typed. \
         The phone is still locked and it can't be told whether that was a wrong attempt"
    )
}

fn changed() -> &'static str {
    ictl_l10n::tr!(
        "输入途中锁屏界面变了或读不出，没有再输；手机仍锁着，无法确定 PIN 是否已提交",
        "The lock screen changed or couldn't be read while the PIN was being entered; nothing more was typed. The \
         phone is still locked and it can't be told whether the PIN was submitted"
    )
}

fn checking() -> &'static str {
    ictl_l10n::tr!(
        "输入途中 PIN 键盘不再接受输入(可能正在核对密码),没有再按任何键；手机仍锁着，无法确定 PIN 是否已提交",
        "The PIN pad stopped taking input while the PIN was being entered (it may be checking the code); no key more \
         was sent. The phone is still locked and it can't be told whether the PIN was submitted"
    )
}

fn after_code() -> &'static str {
    ictl_l10n::tr!(
        "输完整个 PIN 后无法确认手机是否已解锁",
        "After the whole PIN was entered it couldn't be confirmed whether the phone unlocked"
    )
}

fn record_stuck() -> &'static str {
    ictl_l10n::tr!(
        "PIN 没有提交，但撤不掉自动解锁的保护记录",
        "The PIN wasn't submitted, but the auto-unlock safeguard couldn't be removed"
    )
}

#[cfg(test)]
mod tests;
