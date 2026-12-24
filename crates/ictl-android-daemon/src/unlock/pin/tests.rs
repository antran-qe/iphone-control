//! [`enter_pin`] against a fake keyguard that keeps an entry the way SystemUI's PIN bouncer does, with switches for
//! what goes wrong on a real phone (a digit swallowed or repeated, the bouncer closing, the agent not answering). The
//! disable record is a real [`ictl_unlock::DisableStore`] in a temporary directory.

use std::time::Duration;

use ictl_android::keyguard::{Bouncer, PinPad};
use ictl_behavior::{Failure, LockCheck};
use ictl_unlock::{DeviceFlag, DisableStore};

use super::*;

const DEVICE: &str = "0A1B2C3D4E5F";
const RIGHT: &str = "1234";
const WRONG: &str = "9999";

/// What the keyguard shows once raised
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shows {
    Nothing,
    Pin,
    Password,
    Pattern,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Call {
    UserUnlocked,
    Raise,
    Bouncer,
    Press(PinKey),
    LockState,
}

/// A keyguard holding a PIN and an entry. Raised, it shows `shows[n - 1]` at the n-th raise (the last one repeating);
/// a PIN pad shows one dot per character of `entry`. Every call is recorded in order, and at each digit pressed
/// whether the device's disable record existed then.
struct Fake {
    pin: String,
    entry: String,
    user_unlocked: Option<bool>,
    shows: Vec<Shows>,
    raised: usize,
    unlocked: bool,
    closed: bool,
    ready: bool,
    /// Delete doesn't remove anything
    stuck_dots: bool,
    /// The k-th digit (1-based) isn't added
    swallow_digit_at: Option<usize>,
    /// The k-th digit is added twice (a repeated key)
    extra_dot_at: Option<usize>,
    /// After the k-th digit the bouncer closes by itself: unlocked if the entry is the PIN
    close_after_digit: Option<usize>,
    /// After the k-th digit every bouncer read fails
    read_error_after_digit: Option<usize>,
    /// After the k-th digit the entry empties and the bouncer stays (an auto-confirmed wrong code)
    empty_after_digit: Option<usize>,
    /// The first read after the k-th digit doesn't show it yet
    late_dot_at: Option<usize>,
    /// `(k, n)`: the n reads after the k-th digit show the entry as it was before it, whatever happened since (a
    /// stale tree)
    stale_reads_at: Option<(usize, usize)>,
    /// The PIN confirms itself once the entry is as long as it: the right one unlocks, a wrong one is counted and
    /// the entry empties (Pixel, six digits or more, when turned on)
    auto_confirm: bool,
    /// A Delete closes the bouncer and the phone is unlocked (a right PIN that confirmed itself behind a stale read)
    unlock_on_delete: bool,
    /// `(k, n)`: after the k-th digit the pad checks the entry as SystemUI does a PIN that confirms itself: for the
    /// next n reads (of the bouncer or the lock state) it shows the entry's dots but takes no input, then the phone
    /// unlocks if the entry is the PIN, else the entry empties and the pad takes input again. An Enter while it
    /// checks submits the entry once more (AOSP's ENTER presses OK even with the entry disabled)
    checking_at: Option<(usize, usize)>,
    /// With `checking_at`, the check starts only after the first bouncer read following the digit, which still shows
    /// the pad taking input
    checking_late: bool,
    /// A check that starts at the next bouncer read: its number of reads
    checking_soon: usize,
    /// Reads left while the pad checks the entry
    checking: usize,
    /// The pad stops taking input once a Delete empties the entry
    not_ready_once_empty: bool,
    /// Codes the phone checked: an Enter on a ready pad, an entry that confirmed itself, an Enter while checking
    submits: usize,
    read_errors: bool,
    /// The entry the next `.1` reads show instead of the real one
    stale: Option<(usize, usize)>,
    digits: usize,
    calls: Vec<Call>,
    disabled_at_digit: Vec<bool>,
    /// Digits pressed while no ready PIN pad was shown
    blind_digits: usize,
    is_disabled: Box<dyn Fn() -> bool + Send>,
}

impl Fake {
    fn new(pin: &str, flag: &DeviceFlag) -> Self {
        let flag = flag.clone();
        Self {
            pin: pin.into(),
            entry: String::new(),
            user_unlocked: Some(true),
            shows: vec![Shows::Pin],
            raised: 0,
            unlocked: false,
            closed: false,
            ready: true,
            stuck_dots: false,
            swallow_digit_at: None,
            extra_dot_at: None,
            close_after_digit: None,
            read_error_after_digit: None,
            empty_after_digit: None,
            late_dot_at: None,
            stale_reads_at: None,
            auto_confirm: false,
            unlock_on_delete: false,
            checking_at: None,
            checking_late: false,
            checking_soon: 0,
            checking: 0,
            not_ready_once_empty: false,
            submits: 0,
            read_errors: false,
            stale: None,
            digits: 0,
            calls: Vec::new(),
            disabled_at_digit: Vec::new(),
            blind_digits: 0,
            is_disabled: Box::new(move || flag.is_disabled()),
        }
    }

    fn showing(&self) -> Bouncer {
        if self.unlocked || self.closed || self.raised == 0 {
            return Bouncer::None;
        }
        match self.shows[self.raised.min(self.shows.len()) - 1] {
            Shows::Nothing => Bouncer::None,
            Shows::Pin => Bouncer::Pin(PinPad { dots: self.entry.len(), ready: self.ready && self.checking == 0 }),
            Shows::Password => Bouncer::Password,
            Shows::Pattern => Bouncer::Pattern,
            Shows::Other => Bouncer::Other,
        }
    }

    /// One read went by while the pad checks the entry; at the last, the check ends
    fn tick(&mut self) {
        if self.checking == 0 {
            return;
        }
        self.checking -= 1;
        if self.checking == 0 {
            if self.entry == self.pin {
                self.closed = true;
                self.unlocked = true;
            } else {
                self.entry.clear();
            }
        }
    }

    fn pad_ready(&self) -> bool {
        matches!(self.showing(), Bouncer::Pin(PinPad { ready: true, .. }))
    }

    fn presses(&self) -> Vec<PinKey> {
        self.calls.iter().filter_map(|c| if let Call::Press(k) = c { Some(*k) } else { None }).collect()
    }

    fn count(&self, call: Call) -> usize {
        self.calls.iter().filter(|c| **c == call).count()
    }
}

impl Keyguard for Fake {
    async fn user_unlocked(&mut self) -> Result<Option<bool>, Failure> {
        self.calls.push(Call::UserUnlocked);
        Ok(self.user_unlocked)
    }

    async fn raise(&mut self) -> Result<(), Failure> {
        self.calls.push(Call::Raise);
        self.raised += 1;
        Ok(())
    }

    async fn bouncer(&mut self) -> Result<Bouncer, Failure> {
        self.calls.push(Call::Bouncer);
        if self.read_errors {
            return Err(Failure::msg("the agent didn't answer"));
        }
        if let Some((dots, n)) = self.stale
            && n > 0
        {
            self.stale = Some((dots, n - 1));
            return Ok(Bouncer::Pin(PinPad { dots, ready: self.ready }));
        }
        let shows = self.showing();
        self.tick();
        if self.checking_soon > 0 {
            self.checking = std::mem::take(&mut self.checking_soon);
        }
        Ok(shows)
    }

    async fn press(&mut self, key: PinKey) -> Result<(), Failure> {
        self.calls.push(Call::Press(key));
        match key {
            PinKey::Digit(d) => {
                self.digits += 1;
                let k = self.digits;
                self.disabled_at_digit.push((self.is_disabled)());
                if !self.pad_ready() {
                    self.blind_digits += 1;
                    return Ok(());
                }
                let c = char::from(b'0' + d);
                let before = self.entry.len();
                if self.swallow_digit_at != Some(k) {
                    self.entry.push(c);
                }
                if self.extra_dot_at == Some(k) {
                    self.entry.push(c);
                }
                if self.empty_after_digit == Some(k) {
                    self.entry.clear();
                }
                if self.late_dot_at == Some(k) {
                    self.stale = Some((before, 1));
                }
                if let Some((at, n)) = self.stale_reads_at
                    && at == k
                {
                    self.stale = Some((before, n));
                }
                if let Some((at, n)) = self.checking_at
                    && at == k
                {
                    self.submits += 1;
                    if self.checking_late {
                        self.checking_soon = n;
                    } else {
                        self.checking = n;
                    }
                }
                if self.auto_confirm && self.entry.len() == self.pin.len() {
                    self.submits += 1;
                    if self.entry == self.pin {
                        self.closed = true;
                        self.unlocked = true;
                    } else {
                        self.entry.clear();
                    }
                }
                if self.close_after_digit == Some(k) {
                    self.closed = true;
                    self.unlocked = self.entry == self.pin;
                }
                if self.read_error_after_digit == Some(k) {
                    self.read_errors = true;
                }
            }
            PinKey::Delete => {
                if self.unlock_on_delete {
                    self.closed = true;
                    self.unlocked = true;
                }
                if self.pad_ready() && !self.stuck_dots {
                    self.entry.pop();
                    if self.not_ready_once_empty && self.entry.is_empty() {
                        self.ready = false;
                    }
                }
            }
            PinKey::Enter => {
                if self.checking > 0 {
                    self.submits += 1;
                } else if self.pad_ready() {
                    self.submits += 1;
                    if self.entry == self.pin {
                        self.unlocked = true;
                    } else {
                        // a wrong code: counted, the entry emptied, still locked
                        self.entry.clear();
                    }
                }
            }
        }
        Ok(())
    }

    async fn lock_state(&mut self) -> Result<LockCheck, Failure> {
        self.calls.push(Call::LockState);
        let check = LockCheck { locked: !self.unlocked, uncertain: false };
        self.tick();
        Ok(check)
    }
}

/// A disable store in a temporary directory and the device's record in it
struct Rig {
    _tmp: tempfile::TempDir,
    flag: DeviceFlag,
}

fn rig() -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let store = DisableStore::new(tmp.path().join("secrets/unlock-disabled"), tmp.path().join("logs/UNLOCK-DISABLED"));
    let flag = store.device(DEVICE);
    Rig { _tmp: tmp, flag }
}

/// A store whose records can't be written: its directory is a file
fn unwritable_rig() -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("secrets")).unwrap();
    std::fs::write(tmp.path().join("secrets/unlock-disabled"), "not a directory").unwrap();
    let store = DisableStore::new(tmp.path().join("secrets/unlock-disabled"), tmp.path().join("logs/UNLOCK-DISABLED"));
    let flag = store.device(DEVICE);
    Rig { _tmp: tmp, flag }
}

fn keys(code: &str) -> Vec<PinKey> {
    code.bytes().map(|b| PinKey::Digit(b - b'0')).collect()
}

fn with(mut v: Vec<PinKey>, more: &[PinKey]) -> Vec<PinKey> {
    v.extend_from_slice(more);
    v
}

async fn run(f: &mut Fake, code: &str, flag: &DeviceFlag) -> PinOutcome {
    enter_pin(f, code, flag, &PinTiming::default()).await
}

use PinKey::{Delete, Enter};

#[tokio::test(start_paused = true)]
async fn right_pin_unlocks_and_clears_record() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    assert_eq!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unlocked);
    assert_eq!(f.presses(), with(keys(RIGHT), &[Enter]));
    assert!(!r.flag.is_disabled());
    assert_eq!(f.blind_digits, 0);
}

#[tokio::test(start_paused = true)]
async fn record_exists_before_second_digit() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    assert_eq!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unlocked);
    assert_eq!(f.disabled_at_digit, vec![false, true, true, true]);
}

#[tokio::test(start_paused = true)]
async fn wrong_pin_submits_once_and_keeps_record() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    assert_eq!(run(&mut f, WRONG, &r.flag).await, PinOutcome::Wrong);
    assert_eq!(f.presses(), with(keys(WRONG), &[Enter]));
    assert_eq!(f.count(Call::Press(Enter)), 1);
    // nothing sent once the code went: only the lock state read after Enter
    let after_enter = f.calls.iter().skip_while(|c| **c != Call::Press(Enter)).skip(1);
    assert!(after_enter.clone().all(|c| *c == Call::LockState), "{:?}", f.calls);
    assert!(r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn bfu_types_nothing() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.user_unlocked = Some(false);
    assert!(matches!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::NotTried(_)));
    assert!(f.presses().is_empty());
    assert_eq!(f.count(Call::Raise), 0);
    assert!(!r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn bfu_unknown_lets_the_bouncer_decide() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.user_unlocked = None;
    assert_eq!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unlocked);
}

#[tokio::test(start_paused = true)]
async fn password_or_pattern_types_nothing() {
    for shows in [Shows::Password, Shows::Pattern] {
        let r = rig();
        let mut f = Fake::new(RIGHT, &r.flag);
        f.shows = vec![shows];
        let out = run(&mut f, RIGHT, &r.flag).await;
        assert!(matches!(&out, PinOutcome::NotTried(why) if why.contains("PIN")), "{shows:?}: {out:?}");
        assert!(f.presses().is_empty(), "{shows:?}");
        assert_eq!(f.count(Call::Raise), 2, "{shows:?}");
        assert!(!r.flag.is_disabled());
    }
}

#[tokio::test(start_paused = true)]
async fn fingerprint_only_bouncer_raises_once_more() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.shows = vec![Shows::Other, Shows::Pin];
    assert_eq!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unlocked);
    assert_eq!(f.count(Call::Raise), 2);
    assert_eq!(f.presses(), with(keys(RIGHT), &[Enter]));

    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.shows = vec![Shows::Other];
    assert!(matches!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::NotTried(_)));
    assert_eq!(f.count(Call::Raise), 2);
    assert!(f.presses().is_empty());
    assert!(!r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn no_bouncer_and_unlocked_types_nothing() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.shows = vec![Shows::Nothing];
    f.unlocked = true;
    assert_eq!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unlocked);
    assert!(f.presses().is_empty());

    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.shows = vec![Shows::Nothing];
    assert!(matches!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::NotTried(_)));
    assert!(f.presses().is_empty());
    assert!(!r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn not_ready_pad_types_nothing() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.ready = false;
    assert!(matches!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::NotTried(_)));
    assert!(f.presses().is_empty());
    assert!(!r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn leftover_dots_are_cleared_first() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.entry = WRONG[..2].into();
    assert_eq!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unlocked);
    assert_eq!(f.presses(), with(vec![Delete, Delete], &with(keys(RIGHT), &[Enter])));
}

#[tokio::test(start_paused = true)]
async fn dots_that_wont_clear_type_nothing() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.entry = WRONG[..2].into();
    f.stuck_dots = true;
    assert!(matches!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::NotTried(_)));
    // at most dots + 2 Deletes, and no digit
    assert_eq!(f.presses(), vec![Delete; 4]);
    assert!(!r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn swallowed_digit_is_not_an_attempt() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.swallow_digit_at = Some(3);
    assert!(matches!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::NotSubmitted(_)));
    assert_eq!(f.entry, "");
    assert_eq!(f.presses(), with(keys(&RIGHT[..3]), &[Delete, Delete]));
    assert_eq!(f.count(Call::Press(Enter)), 0);
    assert_eq!(f.disabled_at_digit, vec![false, true, true]);
    assert!(!r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn first_digit_swallowed_is_not_an_attempt() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.swallow_digit_at = Some(1);
    assert!(matches!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::NotSubmitted(_)));
    assert_eq!(f.presses(), keys(&RIGHT[..1]));
    assert!(!r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn late_dot_is_not_a_swallow() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.late_dot_at = Some(2);
    assert_eq!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unlocked);
    assert_eq!(f.presses(), with(keys(RIGHT), &[Enter]));
    assert!(!r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn extra_dot_is_unsure() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.extra_dot_at = Some(2);
    assert!(matches!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unsure(_)));
    assert!(r.flag.is_disabled());
    assert_eq!(f.presses(), with(keys(&RIGHT[..2]), &[Delete, Delete, Delete]));
    assert_eq!(f.entry, "");
    assert_eq!(f.count(Call::Press(Enter)), 0);
}

#[tokio::test(start_paused = true)]
async fn entry_emptied_mid_entry_is_unsure() {
    // an auto-confirmed wrong code empties the entry and leaves the bouncer: that may have been an attempt
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.empty_after_digit = Some(3);
    assert!(matches!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unsure(_)));
    assert!(r.flag.is_disabled());
    assert_eq!(f.presses(), keys(&RIGHT[..3]));
}

#[tokio::test(start_paused = true)]
async fn short_entry_at_last_digit_keeps_record() {
    // a wrong PIN that confirms itself at the last digit empties the entry; a stale tree still shows one digit short
    // through every settle read. That may have been an attempt: no Delete, no Enter, the record kept
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.auto_confirm = true;
    f.stale_reads_at = Some((4, 1 + SETTLE_READS));
    assert!(matches!(run(&mut f, WRONG, &r.flag).await, PinOutcome::Unsure(_)));
    assert_eq!(f.presses(), keys(WRONG));
    assert!(r.flag.is_disabled());

    // the right PIN behind the same stale tree: the phone is read unlocked
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.auto_confirm = true;
    f.stale_reads_at = Some((4, 1 + SETTLE_READS));
    assert_eq!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unlocked);
    assert_eq!(f.presses(), keys(RIGHT));
    assert!(!r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn checking_after_last_digit_sends_no_enter_right_pin() {
    // a PIN that confirms itself: the pad checks it after the last digit, showing every dot but taking no input
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.checking_at = Some((4, 3));
    assert_eq!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unlocked);
    assert_eq!(f.presses(), keys(RIGHT));
    assert_eq!(f.count(Call::Press(Enter)), 0);
    assert_eq!(f.submits, 1);
    assert!(!r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn checking_after_last_digit_sends_no_enter_wrong_pin() {
    // the wrong code is checked and the entry empties: no Enter (it would submit the code again), the record kept
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.checking_at = Some((4, 3));
    assert!(matches!(run(&mut f, WRONG, &r.flag).await, PinOutcome::Unsure(_)));
    assert_eq!(f.presses(), keys(WRONG));
    assert_eq!(f.count(Call::Press(Enter)), 0);
    assert_eq!(f.submits, 1);
    assert!(r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn pad_read_again_before_enter() {
    // the read after the last digit still shows the pad taking input; the check starts right after. The read just
    // before Enter sees it: no Enter
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.checking_at = Some((4, 3));
    f.checking_late = true;
    assert_eq!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unlocked);
    assert_eq!(f.presses(), keys(RIGHT));
    assert!(!r.flag.is_disabled());

    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.checking_at = Some((4, 3));
    f.checking_late = true;
    assert!(matches!(run(&mut f, WRONG, &r.flag).await, PinOutcome::Unsure(_)));
    assert_eq!(f.presses(), keys(WRONG));
    assert_eq!(f.submits, 1);
    assert!(r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn checking_mid_entry_sends_no_more_digits() {
    // a saved code longer than the device's: the pad starts checking before the saved code is all in. A wrong
    // prefix is checked and refused: no digit more (it would go into a pad that is checking), the record kept
    let longer = format!("{RIGHT}{}", &WRONG[..2]);
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.checking_at = Some((2, 3));
    assert!(matches!(run(&mut f, &longer, &r.flag).await, PinOutcome::Unsure(_)));
    assert_eq!(f.presses(), keys(&longer[..2]));
    assert_eq!(f.blind_digits, 0);
    assert_eq!(f.submits, 1);
    assert!(r.flag.is_disabled());

    // the device's PIN is the saved code's start: it opens, and no digit goes into the app behind it
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.checking_at = Some((4, 3));
    assert_eq!(run(&mut f, &longer, &r.flag).await, PinOutcome::Unlocked);
    assert_eq!(f.presses(), keys(RIGHT));
    assert_eq!(f.blind_digits, 0);
    assert!(!r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn not_ready_after_clearing_types_nothing() {
    // the leftover digits deleted, the empty pad isn't taking input: no digit
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.entry = WRONG[..2].into();
    f.not_ready_once_empty = true;
    assert!(matches!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::NotTried(_)));
    assert_eq!(f.presses(), vec![Delete, Delete]);
    assert_eq!(f.blind_digits, 0);
    assert!(!r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn failed_clear_after_swallow_is_a_doubt() {
    // the entry won't empty after a swallowed digit: not surely unsubmitted, the record kept
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.swallow_digit_at = Some(3);
    f.stuck_dots = true;
    assert!(matches!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unsure(_)));
    assert_eq!(f.presses(), with(keys(&RIGHT[..3]), &[Delete; 4]));
    assert_eq!(f.count(Call::Press(Enter)), 0);
    assert!(r.flag.is_disabled());

    // the bouncer goes at the Delete and the phone is unlocked: Unlocked, the record removed
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.swallow_digit_at = Some(3);
    f.unlock_on_delete = true;
    assert_eq!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unlocked);
    assert_eq!(f.presses(), with(keys(&RIGHT[..3]), &[Delete]));
    assert!(!r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn bouncer_gone_mid_entry_keeps_record() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.close_after_digit = Some(3);
    assert!(matches!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unsure(_)));
    assert!(r.flag.is_disabled());
    assert_eq!(f.presses(), keys(&RIGHT[..3]));
    assert_eq!(f.blind_digits, 0);
}

#[tokio::test(start_paused = true)]
async fn bouncer_gone_mid_entry_but_unlocked_clears() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.close_after_digit = Some(4);
    assert_eq!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unlocked);
    assert_eq!(f.presses(), keys(RIGHT));
    assert!(!r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn read_error_mid_entry_keeps_record() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    f.read_error_after_digit = Some(2);
    assert!(matches!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unsure(_)));
    assert_eq!(f.presses(), keys(&RIGHT[..2]));
    assert!(r.flag.is_disabled());
}

#[tokio::test(start_paused = true)]
async fn disable_write_failure_stops_before_second_digit() {
    let r = unwritable_rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    assert!(matches!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::NotSubmitted(_)));
    assert_eq!(f.presses(), with(keys(&RIGHT[..1]), &[Delete]));
    assert_eq!(f.entry, "");
}

#[tokio::test(start_paused = true)]
async fn a_code_that_is_no_pin_types_nothing() {
    for code in ["", &WRONG[..3], "99a9", "99999999999999999"] {
        let r = rig();
        let mut f = Fake::new(RIGHT, &r.flag);
        assert!(matches!(run(&mut f, code, &r.flag).await, PinOutcome::NotTried(_)), "{code:?}");
        assert!(f.calls.is_empty(), "{code:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn right_pin_run_stays_quick() {
    let r = rig();
    let mut f = Fake::new(RIGHT, &r.flag);
    let t0 = tokio::time::Instant::now();
    assert_eq!(run(&mut f, RIGHT, &r.flag).await, PinOutcome::Unlocked);
    // waits only: the device's own reads and keys come on top, and the whole run stays under about 5 s
    assert!(t0.elapsed() < Duration::from_millis(2500), "{:?}", t0.elapsed());
}

#[test]
fn reasons_never_contain_the_pin() {
    const PIN: &str = "5728";
    type Setup = fn(&mut Fake);
    let scenarios: &[(&str, Setup, bool)] = &[
        ("bfu", |f| f.user_unlocked = Some(false), false),
        ("password", |f| f.shows = vec![Shows::Password], false),
        ("pattern", |f| f.shows = vec![Shows::Pattern], false),
        ("other", |f| f.shows = vec![Shows::Other], false),
        ("nothing", |f| f.shows = vec![Shows::Nothing], false),
        ("not ready", |f| f.ready = false, false),
        (
            "stuck",
            |f| {
                f.entry = "99".into();
                f.stuck_dots = true
            },
            false,
        ),
        ("swallow", |f| f.swallow_digit_at = Some(3), false),
        ("extra", |f| f.extra_dot_at = Some(2), false),
        ("emptied", |f| f.empty_after_digit = Some(3), false),
        ("closed", |f| f.close_after_digit = Some(3), false),
        ("read error", |f| f.read_error_after_digit = Some(2), false),
        ("checking", |f| f.checking_at = Some((2, 3)), false),
        (
            "not ready once empty",
            |f| {
                f.entry = "99".into();
                f.not_ready_once_empty = true
            },
            false,
        ),
        ("no record", |_| {}, true),
    ];
    for lang in [ictl_l10n::Lang::Zh, ictl_l10n::Lang::En] {
        for (name, setup, unwritable) in scenarios {
            let r = if *unwritable { unwritable_rig() } else { rig() };
            let mut f = Fake::new(PIN, &r.flag);
            setup(&mut f);
            let rt = tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build().unwrap();
            let out = ictl_l10n::with_lang(lang, || rt.block_on(run(&mut f, PIN, &r.flag)));
            let why = match &out {
                PinOutcome::NotTried(w) | PinOutcome::NotSubmitted(w) | PinOutcome::Unsure(w) => w,
                other => panic!("{name}: no reason in {other:?}"),
            };
            assert!(!why.is_empty(), "{name}");
            assert!(!why.chars().any(|c| PIN.contains(c)), "{name} ({lang:?}): {why}");
        }
    }
}
