# Android passcode unlock (phase 4b) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The Android daemon unlocks a phone locked with a numeric PIN, using a passcode the user saved for that device, with the same never-count-a-wrong-attempt safeguards as iOS.

**Architecture:** `ictl-android` learns to read SystemUI's bouncer from the agent's raw hierarchy (`Bouncer`). `ictl-android-daemon` gets a `secrets` module (passcode file, `ictl_unlock::DisableStore`) and a `pin` module: the PIN algorithm, generic over a small `PinPad` trait so it is unit-tested against a stateful fake keyguard, then wired into `unlock::ensure`. The CLI's `passcode`, `unlock-reset` and `setup` stop refusing Android; `doctor` and the docs say what the user can do.

**Tech Stack:** Rust (tokio, quick-xml via the existing `parse_hierarchy`), the existing UiAutomator2 agent, adb shell `input keyevent`.

**Spec:** `docs/superpowers/specs/2026-12-23-android-phase4b-passcode-unlock-design.md` (Vietnamese). Read it before any task.

## Global Constraints

- PIN only: 4–16 ASCII digits. A password or pattern bouncer is refused with "only a PIN can be unlocked automatically" wording; nothing typed.
- Never retry after the whole code was sent (Enter, or the bouncer closed by itself). One unlock attempt per request; none within `PASSCODE_RECHECK` (30 s) after a failure.
- No digit is sent before a PIN bouncer was read and its entry cleared to 0 dots. The disable record (`DeviceFlag::disable`) is on disk **before the 2nd digit** is sent.
- The passcode, or any digit of it, never appears in a log line, task log, `Response`, `Failure` message, test name, fixture, doc or commit. Digits are sent one shell command each (`input keyevent <7+d>`), and any error from that command is replaced by a fixed message that does not contain the command.
- Files: passcode `<root>/secrets/passcodes/<NAME>` (0600, digits only), disable records `DisableStore::new(<root>/secrets/unlock-disabled, <root>/logs/UNLOCK-DISABLED)`, where `<root>` is `ictl_android_daemon::Config::root` and `NAME` is iOS's `passcode_name` rule (ASCII alnum and `-` upper-cased, anything else `_`) applied to `DeviceId::to_string()` (`ro.serialno`, or `emulator:<AVD>`).
- `ictl-unlock`: the only change is `DeviceFlag::disable` and `DeviceFlag::clear` from `pub(crate)` to `pub`. No other iOS crate (`ictl-daemon`, `ictl-device`, `ictl-wda`, `ictl-ax`, `ictl-sign`, `ictl-webinspector`, `ictl-video`) changes.
- Env names are spelled through `ictl_protocol::env::*` constants, never as `"ICTL_…"` literals in non-test code (`crates/ictl-protocol/src/env.rs` test).
- User-facing strings go through `ictl_l10n::tr!`/`trf!` with Chinese first, English second, like the code around them.
- Public repo: no serials, UDIDs, device names, AVD names other than `ictl-ci`, LAN IPs, emails or real PINs anywhere. Placeholders: `0A1B2C3D4E5F`, `emulator:ictl-ci`, test PIN `1234` / wrong PIN `9999` in fakes only.
- Commits: the user's git identity, no AI attribution, conventional prefixes (`feat(android):`, `docs:`, `test(android):`).
- Gate (run in the worktree after every task, whole workspace, `source ~/.cargo/env` first):
  - `cargo fmt -p ictl-android -p ictl-android-daemon -p ictl-viewer -p ictl-update -p iphone-control -p ictl-unlock -- --check`
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`
  - `cargo test --workspace --all-features --locked`
  - `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features --locked --document-private-items`
  - `python3 tests/check_regression_cases.py`

## Review Focus

1. A bouncer that changes under the algorithm (closes mid-entry, screen times out, a call arrives): no further digit is sent, the record stays unless the phone is read unlocked, and the request is refused. Pinned in Task 3 (`bouncer_gone_mid_entry_keeps_record`, `read_error_mid_entry_keeps_record`).
2. Leftover dots from a person who started typing on the phone: cleared to 0 before the first digit, or refused without typing if they don't clear. Pinned in Task 3 (`leftover_dots_are_cleared_first`, `dots_that_wont_clear_type_nothing`).
3. The device the CLI saves for is not the one the daemon controls (two phones, daemon down, emulator ids with `:`): the file name must be the one the daemon reads, and an ambiguous target is refused. Pinned in Task 5 (`android_and_ios_name_the_passcode_file_alike`, `two_devices_without_device_are_refused`).
4. A wrong saved PIN: exactly one submission, record kept, every later request refused without waking the phone until `unlock-reset`. Pinned in Task 3 (`wrong_pin_submits_once_and_keeps_record`) and Task 4 (`disabled_device_is_not_unlocked`).
5. The passcode leaking through an error path (a failed `input keyevent`, a `Failure` built from the shell command). Pinned in Task 4 (`no_digit_in_any_answer_or_log`).

---

### Task 1: Read the keyguard's bouncer (`ictl-android`)

**Files:**
- Create: `crates/ictl-android/src/keyguard.rs` (+ `crates/ictl-android/src/keyguard/tests.rs` if the crate's style splits tests)
- Create: `crates/ictl-android/testdata/keyguard/` fixtures: `pin_empty.xml`, `pin_two_dots.xml`, `pin_locked_out.xml`, `password.xml`, `pattern.xml`, `alternate.xml`, `app.xml` (hand-written uiautomator XML, minimal, modelled on the spike facts in the spec; no real device data)
- Modify: `crates/ictl-android/src/tree/hierarchy.rs` (add `enabled`), `crates/ictl-android/src/lib.rs` (`pub mod keyguard`), `crates/ictl-android/src/ops.rs` (trait method), `crates/ictl-android/src/surface.rs` (real impl), `crates/ictl-android/src/fake.rs` (scripted impl)

**Interfaces:**
- Produces:
  - `AndroidNode.enabled: bool` — the XML `enabled` attribute; `true` when absent.
  - `pub enum Bouncer { None, Pin(PinPad), Password, Pattern, Other }` with `pub struct PinPad { pub dots: usize, pub ready: bool }` in `ictl_android::keyguard`.
  - `pub fn bouncer_of(windows: &[AndroidNode]) -> Bouncer`
  - `AndroidOps::bouncer(&mut self) -> impl Future<Output = Result<Bouncer, Failure>> + Send`
  - `FakeDevice::with_bouncers(self, reads: impl IntoIterator<Item = Result<Bouncer, Failure>>) -> Self` (a queue; the last read repeats; default `Bouncer::None`), and the call recorded in `ops` as `"bouncer"`.

Rules for `bouncer_of` (only nodes whose `package == "com.android.systemui"` count):
- `Pin`: a node with `resource_id` ending `:id/pinEntry`. `dots` = number of chars of its `text` (0 when `showing_hint`). `ready` = the entry is `enabled` and nodes ending `:id/key0` … `:id/key9` are all present and `enabled`.
- `Password`: `:id/passwordEntry`. `Pattern`: `:id/lockPatternView`.
- `Other`: SystemUI shows a keyguard view (`:id/keyguard_` prefix, or `alternate_bouncer`) but none of the above.
- `None`: none of these.

- [ ] **Step 1: Write the failing tests** — one per fixture:

```rust
#[test] fn pin_bouncer_empty() { assert_eq!(read("pin_empty.xml"), Bouncer::Pin(PinPad { dots: 0, ready: true })); }
#[test] fn pin_bouncer_counts_dots() { assert_eq!(read("pin_two_dots.xml"), Bouncer::Pin(PinPad { dots: 2, ready: true })); }
#[test] fn pin_bouncer_locked_out_is_not_ready() { assert!(matches!(read("pin_locked_out.xml"), Bouncer::Pin(PinPad { ready: false, .. }))); }
#[test] fn password_and_pattern() { assert_eq!(read("password.xml"), Bouncer::Password); assert_eq!(read("pattern.xml"), Bouncer::Pattern); }
#[test] fn fingerprint_only_bouncer_is_other() { assert_eq!(read("alternate.xml"), Bouncer::Other); }
#[test] fn an_app_screen_is_none() { assert_eq!(read("app.xml"), Bouncer::None); }
#[test] fn a_pin_entry_outside_systemui_is_none() { /* app.xml contains an app EditText with id ending :id/pinEntry */ assert_eq!(read("app.xml"), Bouncer::None); }
#[test] fn hierarchy_reads_enabled() { /* enabled="false" → false; attribute absent → true */ }
```

`read(name)` = `bouncer_of(&parse_hierarchy(&fixture(name)).unwrap())`.

- [ ] **Step 2: Run** `cargo test -p ictl-android keyguard` — FAIL (module missing).
- [ ] **Step 3: Implement** `enabled`, `keyguard.rs`, the trait method (real: `self.client.source(SOURCE_TIMEOUT)` → `parse_hierarchy` → `bouncer_of`, parse errors as `Failure::msg` like `tree()`), and the fake's queue.
- [ ] **Step 4: Run** `cargo test -p ictl-android` — PASS; then the gate.
- [ ] **Step 5: Commit** `feat(android): read the keyguard's bouncer from the agent's hierarchy`

---

### Task 2: Secrets and unlock-reset in the Android daemon

**Files:**
- Modify: `crates/ictl-unlock/src/disable.rs` (two `pub(crate)` → `pub`; nothing else)
- Modify: `crates/ictl-android-daemon/Cargo.toml` (add `ictl-unlock = { path = "../ictl-unlock" }`, same form as other workspace deps)
- Create: `crates/ictl-android-daemon/src/secrets.rs`
- Modify: `crates/ictl-android-daemon/src/lib.rs`, `core.rs` (field on `Inner` or `Daemon`, snapshot fields), `dispatch/check.rs` (remove `UnlockReset`, `UnlockResetDevice` from `not_on_android`), `dispatch.rs` (answer them)
- Test: `crates/ictl-android-daemon/src/secrets.rs` (unit), `crates/ictl-android-daemon/src/dispatch/tests.rs`

**Interfaces:**
- Produces (`ictl_android_daemon::secrets`, `pub` so the CLI can use it):
  - `pub fn passcode_name(id: &str) -> String` — iOS's rule, see Global Constraints.
  - `pub struct Secrets { root: PathBuf }`, `impl Secrets { pub fn new(root: &Path) -> Self; pub fn passcode_file(&self, id: &DeviceId) -> PathBuf; pub fn read_passcode(&self, id: &DeviceId) -> io::Result<Option<String>>; pub fn disabled(&self) -> ictl_unlock::DisableStore; pub fn flag(&self, id: &DeviceId) -> ictl_unlock::DeviceFlag }`
  - `read_passcode`: `Ok(None)` when the file is missing; a file whose trimmed content is not 4–16 ASCII digits is `Ok(None)` with one `tracing::warn!` that names the file but not its content.
  - The daemon holds one `Secrets` built from `cfg.root` (reachable from `&mut Inner` in `unlock::ensure`, e.g. `g.secrets`).
  - `DaemonSnapshot.auto_unlock` = a valid passcode is saved for the current device; `DaemonSnapshot.unlock_disabled` = `flag(id).is_disabled()`.
  - `UnlockReset` / `UnlockResetDevice { udid }`: target = `DeviceId::parse(udid.trim())` when given (any id, connected or not), else the current device (none → error "no device controlled; pass --device"). Busy device (`try_lock` fails) → the iOS wording ("may be entering the passcode … run unlock-reset again in a moment"), `Delivery::NotSent`, `Preflight`. Else `disabled().reset(id)` in `spawn_blocking`; `Reset::Cleared` → "auto-unlock re-enabled for <label>", `Reset::WasEnabled` → "auto-unlock was not disabled for <label>". Also clears `g.unlock.passcode_at`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn passcode_name_matches_the_ios_rule() {
    assert_eq!(passcode_name("0a1b2c3d4e5f"), "0A1B2C3D4E5F");
    assert_eq!(passcode_name("emulator:ictl-ci"), "EMULATOR_ICTL-CI");
}
#[test] fn read_passcode_missing_is_none() { /* temp root */ }
#[test] fn read_passcode_rejects_non_digits_and_bad_lengths() { /* "12a4", "123", 17 digits → None; "1234\n" → Some("1234") */ }
#[tokio::test] async fn unlock_reset_clears_the_record_of_the_current_device() { /* flag.disable("t"); request → Cleared text; flag.is_disabled() == false */ }
#[tokio::test] async fn unlock_reset_with_device_names_any_id() { /* UnlockResetDevice{udid:Some("emulator:ictl-ci")} while another device is current */ }
#[tokio::test] async fn unlock_reset_without_device_and_none_controlled_is_refused() {}
#[tokio::test] async fn snapshot_reports_passcode_and_disabled() {}
```

- [ ] **Step 2: Run** `cargo test -p ictl-android-daemon secrets unlock_reset snapshot_reports` — FAIL.
- [ ] **Step 3: Implement.** `DisableStore::migrate()` is called once at daemon start (as iOS does) before any flag is read; an error there is logged and auto-unlock treated as disabled (`is_disabled` already fails closed).
- [ ] **Step 4: Run** the tests — PASS; `cargo test -p ictl-unlock -p ictl-wda` — PASS; the gate.
- [ ] **Step 5: Commit** `feat(android): passcode files, disable records and unlock-reset in the Android daemon` (the `ictl-unlock` visibility change in the same commit, its message body saying why).

---

### Task 3: The PIN algorithm (`pin.rs`)

**Files:**
- Create: `crates/ictl-android-daemon/src/unlock/pin.rs` (move `unlock.rs` to `unlock/mod.rs` if needed) and its tests module with a stateful fake.

**Interfaces:**
- Consumes: `Bouncer`, `PinPad` (Task 1); `ictl_unlock::DeviceFlag::{disable, clear, is_disabled}` (Task 2).
- Produces:
  - `pub(crate) enum PinKey { Digit(u8), Delete, Enter }`
  - `pub(crate) trait Keyguard` (Send futures, like `AndroidOps`): `user_unlocked() -> Result<Option<bool>, Failure>` (BFU check; `None` = can't tell), `raise() -> Result<(), Failure>` (wake + swipe up from mid-screen), `bouncer() -> Result<Bouncer, Failure>`, `press(PinKey) -> Result<(), Failure>`, `lock_state() -> Result<LockCheck, Failure>`.
  - `pub(crate) async fn enter_pin<K: Keyguard>(k: &mut K, pin: &str, flag: &DeviceFlag, t: &PinTiming) -> PinOutcome`
  - `pub(crate) enum PinOutcome { Unlocked, NotTried(String), NotSubmitted(String), Wrong, Unsure(String) }` — `NotTried`: nothing typed (BFU, no PIN bouncer, password/pattern, not ready, dots won't clear); `NotSubmitted`: digits typed but surely not submitted, entry cleared, record removed; `Wrong`: whole code submitted, still locked, record kept; `Unsure`: record kept, phone still locked or unreadable. The `String` is the user-facing reason (l10n), never containing a digit of the PIN.
  - `pub(crate) struct PinTiming { after_raise, after_key, confirm, poll }` with `Default` chosen so the Pixel run stays under ~5 s (spike: 0.6 s after wake, 0.8 s after swipe).

Algorithm (spec "Quy trình mở khóa" steps 1–6; follow it exactly):
1. `user_unlocked()` is `Some(false)` → `NotTried(BFU wording)`. `None` → go on (the bouncer read decides).
2. `raise()`, read `bouncer()`; not `Pin` → `raise()` once more and read again. Still `Password`/`Pattern` → `NotTried("only a PIN…")`; `None` → read `lock_state()`: unlocked → `Unlocked` (nothing typed), else `NotTried`. `Other` → `NotTried`. `Pin{ready:false}` → `NotTried(locked out / not ready)`.
3. `dots > 0` → `Delete` up to `dots + 2` times, read again; not 0 → `NotTried`.
4. For digit k (1-based): if k == 2, `flag.disable(reason)` first (error → stop: entry cleared, `NotSubmitted`/`NotTried` as fits, no 2nd digit). `press(Digit)`, read `bouncer()`:
   - `Pin{dots == k}` → next digit.
   - `Pin{dots < k}` (swallowed) → clear to 0, `flag.clear()` if written, `NotSubmitted`.
   - `Pin{dots > k}` → spec's writer decision: clear to 0, keep the record, `Unsure`.
   - anything else or a read error → `lock_state()`: surely unlocked → `flag.clear()`, `Unlocked`; else `Unsure` (record kept).
5. All digits in and still `Pin` → `press(Enter)`. Bouncer already gone → skip Enter.
6. Poll `lock_state()` until `confirm`: surely unlocked → `flag.clear()`, `Unlocked`. Still locked → `Wrong`. Never another digit or Enter.

The fake keyguard (tests only): holds a PIN, an entry buffer, `bfu`, kind (`pin|password|pattern|other`), `raised`, and switches: `swallow_digit_at: Option<usize>`, `close_after_digit: Option<usize>`, `read_error_after_digit`, `extra_dot_at`, `ready`, `stuck_dots`. It records every call in order, and records whether the disable record existed at each `press(Digit)` (via a closure checking `flag.is_disabled()`), so tests can assert ordering.

- [ ] **Step 1: Write the failing tests** (all with a temp `DisableStore`, test PIN `1234`, wrong `9999`):

```rust
right_pin_unlocks_and_clears_record          // Unlocked; presses = 1,2,3,4,Enter; !flag.is_disabled()
record_exists_before_second_digit            // at press #1 not disabled, at presses #2..#4 disabled
wrong_pin_submits_once_and_keeps_record      // Wrong; exactly one Enter; flag.is_disabled()
bfu_types_nothing                            // NotTried; no press; no record
password_or_pattern_types_nothing            // NotTried for both
fingerprint_only_bouncer_raises_once_more    // Other then Pin → proceeds; Other twice → NotTried
not_ready_pad_types_nothing                  // ready:false → NotTried, no press
leftover_dots_are_cleared_first              // dots 2 → Delete×2 then digits
dots_that_wont_clear_type_nothing            // stuck_dots → NotTried, no Digit press
swallowed_digit_is_not_an_attempt            // swallow at 3 → NotSubmitted; entry 0; no Enter; record cleared
extra_dot_is_unsure                          // extra_dot_at 2 → Unsure; record kept; no Enter
bouncer_gone_mid_entry_keeps_record          // close after 3, still locked → Unsure; record kept; no more presses
bouncer_gone_mid_entry_but_unlocked_clears   // close after 4 (auto-confirm), unlocked → Unlocked; no Enter
read_error_mid_entry_keeps_record            // read error after 2 → Unsure; no more presses
disable_write_failure_stops_before_second_digit // DisableStore dir unwritable → only digit 1 pressed, then cleared
reasons_never_contain_the_pin                // PIN "5728": no outcome's reason string contains any of the chars '5','7','2','8'
```

- [ ] **Step 2: Run** `cargo test -p ictl-android-daemon pin::` — FAIL.
- [ ] **Step 3: Implement `enter_pin`.**
- [ ] **Step 4: Run** — PASS; the gate.
- [ ] **Step 5: Commit** `feat(android): enter a PIN digit by digit, checking the entry after each`

---

### Task 4: Wire the PIN into `ensure`

**Files:**
- Modify: `crates/ictl-android-daemon/src/unlock/mod.rs` (was `unlock.rs`)
- Test: `crates/ictl-android-daemon/src/tools/tests/gesture.rs` (or a new `tools/tests/unlock.rs`), via the existing `Rig`

**Interfaces:**
- Consumes: `enter_pin`, `Keyguard`, `PinKey`, `PinOutcome` (Task 3); `Secrets` (Task 2); `AndroidOps::bouncer` (Task 1).
- Produces: `impl<D: AndroidOps> Keyguard for` an adapter over the device:
  - `user_unlocked`: `am get-started-user-state 0` (timeout 3 s); output containing `RUNNING_UNLOCKED` → `Some(true)`, `RUNNING_LOCKED` → `Some(false)`, else `None`. (Builder may pick another language-independent source; say why in the report.)
  - `raise`: `key(WAKEUP)`, sleep `after_raise/2`, `swipe((w/2, h*0.62), (w/2, h*0.12), 0.1)` in dp from `screen()`, sleep.
  - `press`: `shell("input keyevent <code>", 3 s)` with `KEYCODE_0 = 7` … `KEYCODE_9 = 16`, `DEL = 67`, `ENTER = 66`; **any** error mapped to a fixed l10n message ("a key couldn't be sent to the lock screen") with `Delivery::Unknown`.
  - `bouncer`: `AndroidOps::bouncer`. `lock_state`: `Surface::lock_state`.

Where it runs: in `ensure`, in the "locked, not uncertain, not within either cooldown" branch, **before** `dismiss`, when `g.current` is set, `secrets.read_passcode(id)` is `Some`, and `secrets.flag(id).is_disabled()` is false. Then `enter_pin` replaces `dismiss` for that call (the spike showed `wm dismiss-keyguard` only raises the fingerprint bouncer). Outcomes:
- `Unlocked` → as today's success path: `Unlock { unlocked_at, took }`, caches cleared, the answer's unlock note ("unlocked first, took X s").
- `NotTried(r)` / `NotSubmitted(r)` → `passcode_at = now`, refused (`Failure::preflight`) with `r`.
- `Wrong` → `passcode_at = now`, refused: "the saved passcode didn't unlock the phone; auto-unlock is now off for it. Check it with `iphone-control passcode set`, then run `iphone-control unlock-reset`"; `tracing::warn!` without the code.
- `Unsure(r)` → `passcode_at = now`, refused with `r` + the same unlock-reset hint.
Disabled device with a saved passcode → today's refusal plus "auto-unlock is off after an earlier failure; run `iphone-control unlock-reset`". No saved passcode → today's refusal, its wording changed from "isn't available on Android yet" to suggest `iphone-control passcode set`. Update the module doc comment (no longer "phase 4").

- [ ] **Step 1: Write the failing tests** through `Rig` with `FakeDevice` scripted (lock states, `with_bouncers`, shell outputs for `am get-started-user-state` and `input keyevent`):

```rust
saved_pin_unlocks_then_taps          // tap answered, note "unlocked first"; shells contain input keyevent ×(4 digits + Enter); no "wm dismiss-keyguard"
no_saved_pin_is_refused_as_before    // no keyevent; message mentions `passcode set`
disabled_device_is_not_unlocked      // flag disabled first → refused, no shell "input keyevent", no WAKEUP
wrong_pin_refuses_then_cools_down    // still locked after Enter → refused; a 2nd tap within 30 s sends no key at all
no_digit_in_any_answer_or_log        // PIN "5728": a keyevent shell scripted to fail on digit 2; the Response text and captured tracing output (tracing-subscriber test writer, or the crate's existing log capture) contain neither "5728" nor "input keyevent"
look_tools_unlock_too                // a screenshot request on a locked phone with a saved PIN unlocks first
```

- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — PASS; existing unlock tests (`gesture.rs`, `observe.rs`, `text.rs`, `keys.rs`) still PASS; the gate.
- [ ] **Step 5: Commit** `feat(android): unlock with the saved PIN before a tool acts`

---

### Task 5: CLI `passcode` and `unlock-reset` on Android

**Files:**
- Modify: `apps/iphone-control/src/account.rs` (`passcode` dispatches by platform; new `passcode_for_android`), `apps/iphone-control/src/main.rs` (`ios_only_name`: drop `Passcode`, `UnlockReset`; keep the `UnlockReset` call path, which already sends `UnlockResetDevice`), `apps/iphone-control/src/client.rs` or a new `apps/iphone-control/src/android_target.rs`
- Test: same files' test modules

**Interfaces:**
- Consumes: `ictl_android_daemon::secrets::{passcode_name, Secrets}` (Task 2); `ictl_android_daemon::Config::from_env`; `ictl_android_daemon::devices::{discover, device_info, device_label, PropsCache}`.
- Produces:
  - `pub(crate) async fn android_target(socket: &Path, cfg: &ictl_android_daemon::Config, query: Option<&str>) -> anyhow::Result<(DeviceId, String /*label*/)>`, built on a pure `fn pick_android_target(snapshot_current: Option<&DeviceInfo>, found: &[DeviceInfo], query: Option<&str>, for_set: bool) -> anyhow::Result<...>`:
    - daemon reachable and controlling a device, no `query` → that device;
    - else devices from `discover(&cfg.adb, ..)`; one → it; several without `query` → error listing their ids; none → error;
    - `query` → must equal a found id (case-insensitive on the whole id) for `set`; for `clear`, any id parses (`DeviceId::parse`).
  - `passcode_for_android(data_dir, socket, action)`: writes and clears through `ictl_daemon::Config` with its `root` replaced by the Android config's `root` (`let mut ios = ictl_daemon::Config::from_env(data_dir); ios.root = android.root.clone();`) so the iOS crate's atomic write, lock and 0600 are reused unchanged. `Set`: prints the device (label + id), the iOS risk line, Android safeguards wording ("every digit is checked; if the phone is still locked after the whole PIN, auto-unlock is turned off for it, so wrong attempts don't pile up; PIN only, 4–16 digits"), reads hidden twice and requires a match, accepts 4–16 digits only; no iOS "Auto-Lock" reminder. `Clear { all: true }` says it removes the passcodes of every device, iPhone and Android.
  - `refuse_on_android` stays for the other iOS-only commands; its test in `guide.rs` that asserts `passcode` is refused on Android changes to assert it is accepted.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn android_and_ios_name_the_passcode_file_alike() {
    // temp root; for "0A1B2C3D4E5F", "0a1b2c3d4e5f", "emulator:ictl-ci":
    // ictl_daemon::Config{root}.passcode_file_for(id) == Secrets::new(root).passcode_file(&DeviceId::parse(id).unwrap())
}
#[test] fn written_passcode_is_read_by_the_daemon() { /* ios-config write_passcode on android root → Secrets::read_passcode == Some("1234"), mode 0600 */ }
#[test] fn daemon_current_device_wins() {}
#[test] fn one_found_device_is_taken() {}
#[test] fn two_devices_without_device_are_refused() { /* error lists both ids */ }
#[test] fn no_device_is_refused() {}
#[test] fn set_needs_a_connected_id_clear_does_not() {}
#[test] fn passcode_and_unlock_reset_are_not_ios_only() { assert_eq!(ios_only_name(Some(&Command::Passcode{..})), None); ... }
```

- [ ] **Step 2: Run** `cargo test -p iphone-control` — FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — PASS; the gate.
- [ ] **Step 5: Commit** `feat(android): passcode and unlock-reset for Android phones`

---

### Task 6: `setup` step and `doctor` lines

**Files:**
- Modify: `apps/iphone-control/src/guide.rs` (`full_steps`, `reconfigure_items`, the `passcode` step function: platform-aware existence check and set/clear through Task 5's functions), `crates/ictl-android-daemon/src/doctor.rs` + `doctor/tests.rs`

**Interfaces:**
- Consumes: Task 5's `passcode_for_android`, `android_target`; Task 2's `Secrets`.
- Produces: `DeviceFacts { passcode_saved: bool, unlock_disabled: bool, .. }` filled from `Secrets` for the controlled device.

Doctor ("Device settings" group), replacing the 4a "planned for later" line:
- saved and not disabled → `✅ Auto-unlock: a passcode is saved for this phone`
- saved and disabled → `❌ Auto-unlock is off after a failed unlock → iphone-control unlock-reset` (after checking the saved passcode)
- not saved and `passcode_seen` → `ℹ️ The phone has a lock-screen passcode; save it with iphone-control passcode set to unlock automatically`
- not saved and not seen → no line.

Setup: Android's `full_steps` gets `Step::Passcode` after `Step::Phone`; `reconfigure_items(Android)` gets the passcode item; the doc comments that say Android has no passcode are corrected. The step stays optional and defaults to "no".

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn android_steps_include_passcode() { assert!(full_steps(Platform::Android).contains(&Step::Passcode)); }
#[test] fn android_reconfigure_offers_passcode() {}
#[test] fn doctor_saved_passcode_is_ok() {}
#[test] fn doctor_disabled_says_unlock_reset() {}
#[test] fn doctor_seen_without_saved_says_passcode_set() {}   // replaces passcode_seen_mentions_auto_unlock_later
#[test] fn doctor_nothing_seen_nothing_saved_says_nothing() {}
```

- [ ] **Step 2: Run** — FAIL. **Step 3: Implement.** **Step 4: Run** — PASS; the gate; `cargo build --locked -p iphone-control && node tests/viewer/smoke.mjs --binary target/debug/iphone-control`.
- [ ] **Step 5: Commit** `feat(android): setup asks for the passcode, doctor reports auto-unlock`

---

### Task 7: Docs, security notes, changelog, regression list

**Files:**
- Modify: `website/guide/auto-unlock.md`, `website/en/guide/auto-unlock.md` (an Android section: PIN only, how to save, what happens on failure, BFU, lockout, no fingerprint), `website/guide/cli.md` + `website/en/guide/cli.md` (passcode/unlock-reset no longer iOS-only), `SECURITY.md` (the passcode row and auto-unlock bullet cover Android device ids; the plain-text warning applies to Android too), `CHANGELOG.md` (Unreleased: Android auto-unlock with a PIN), `docs/dev/regression-cases.md` (cases for Tasks 3–6 tests by name).

- [ ] **Step 1:** Edit the docs (Chinese page first-class, English mirrors it; match the pages' tone).
- [ ] **Step 2: Run** `python3 tests/check_regression_cases.py` — PASS; `cd website && pnpm build` if the 4a flow built it (else skip and say so).
- [ ] **Step 3: Commit** `docs: Android auto-unlock with a PIN`

---

### Task 8: Device verification (controller, not a subagent)

- [ ] **Emulator** (`emulator:ictl-ci` in CI, the local one only for non-lock flows): the full gate, `.venv/bin/python -m unittest discover -s tests/device -p 'test_*.py'`, `node --test tests/viewer/`, `python3 packaging/test_installer.py`, `python3 packaging/test_android_agent.py`. Never touch the local emulator's lock screen, never reboot it.
- [ ] **iOS paths**: `git diff --stat main -- crates/ictl-daemon crates/ictl-device crates/ictl-wda crates/ictl-ax crates/ictl-sign crates/ictl-webinspector crates/ictl-video` is empty; `git diff main -- crates/ictl-unlock` shows only the two `pub`.
- [ ] **Pixel, only with the user's go-ahead in chat:**
  1. The user runs `iphone-control passcode set` (branch build, Android instance) themselves; the controller never sees or types the PIN.
  2. Read-only bouncer capture to check Task 1's rules against the real tree: lock, wake, swipe, read the agent's tree through the branch daemon, then `KEYCODE_SLEEP`. Report the `Bouncer` read; save no XML in the repo unless scrubbed of everything but SystemUI keyguard nodes.
  3. Locked phone → one tap through the branch daemon → unlocked; record the time (target < ~5 s).
  4. Already unlocked → no keyguard work. Woken to the fingerprint bouncer → still unlocks.
  5. No wrong PIN, no BFU test on the device.
  6. Restore: agents stopped, `stay_on_while_plugged_in` unchanged, no forwards, branch daemons stopped by PID, the brew service untouched; suggest the user change the PIN afterwards.
