//! Reading the lock, the focused app and the keyboard from `dumpsys` and `settings` output.
//!
//! Pure parsers: the caller runs the commands. A value that cannot be read is `None` or
//! [`LockState::Uncertain`], never a guess.

const KEYGUARD_KEY: &str = "isKeyguardShowing=";
const DREAMING_LOCKSCREEN_KEY: &str = "mDreamingLockscreen=";

/// Whether the lock screen is in the way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockState {
    Locked,
    Unlocked,
    /// The dump has no `isKeyguardShowing`, or contradicts itself.
    Uncertain,
}

/// The first boolean written as `<key>true` or `<key>false`, in the order of the dump.
///
/// A multi-display dump repeats the keys per display, the default display first, so the first
/// one is the one that counts.
fn first_flag(text: &str, key: &str) -> Option<Result<bool, ()>> {
    let rest = &text[text.find(key)? + key.len()..];
    let token = rest.split(|c: char| c.is_whitespace() || c == ',').next().unwrap_or("");
    Some(match token {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(()),
    })
}

/// The lock state from the output of `dumpsys window`.
///
/// `isKeyguardShowing=` decides, and only it can say `Unlocked`:
/// - `true` is `Locked`, whatever `mDreamingLockscreen=` says (an occluded keyguard, over the
///   camera or a call, is still locked, and a locked phone with the screen on probably reports
///   `mDreamingLockscreen=false`);
/// - `false` with `mDreamingLockscreen=true` is `Uncertain`, a real contradiction;
/// - `false` with `mDreamingLockscreen` false or absent is `Unlocked`;
/// - missing, or not a boolean, is `Uncertain`, whatever else the dump says.
///
/// The screen-on locked capture in the Pixel device batch will confirm the `true` case.
/// This does not yet use `OemProfile::keyguard_packages`; a later task may add that.
pub fn lock_state(dumpsys_window: &str) -> LockState {
    let Some(Ok(keyguard)) = first_flag(dumpsys_window, KEYGUARD_KEY) else {
        return LockState::Uncertain;
    };
    if keyguard {
        return LockState::Locked;
    }
    match first_flag(dumpsys_window, DREAMING_LOCKSCREEN_KEY) {
        None | Some(Ok(false)) => LockState::Unlocked,
        Some(Ok(true)) | Some(Err(())) => LockState::Uncertain,
    }
}

/// `pkg` of a `pkg/Activity` or bare `pkg` token, if `pkg` looks like an Android package id
/// (dotted, no spaces). `NotificationShade`, `StatusBar` and `Application Not Responding: ...`
/// are window titles, not packages.
fn package_of(token: &str) -> Option<&str> {
    let pkg = token.split('/').next()?;
    let segments_ok = pkg.split('.').all(|s| {
        s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    });
    (pkg.contains('.') && segments_ok).then_some(pkg)
}

/// The title of the window or activity on the first line that starts with `key`.
///
/// `None` when there is no such line, or it says `null`. `Some(None)` when there is a window
/// whose title cannot be read. The line looks like `Window{hash u<user> <title>}` or
/// `ActivityRecord{hash u<user> <component> t<task>}`; `<user>` is any user id, not only 0.
fn title_after<'a>(text: &'a str, key: &str) -> Option<Option<&'a str>> {
    let value = text.lines().map(str::trim_start).find_map(|l| l.strip_prefix(key))?.trim();
    if value == "null" {
        return None;
    }
    let inner = value.split_once('{').map(|(_, rest)| rest.rsplit_once('}').map_or(rest, |(head, _)| head));
    Some(inner.and_then(|inner| {
        let mut parts = inner.splitn(3, ' ');
        let (_hash, user, title) = (parts.next()?, parts.next()?, parts.next()?);
        let digits = user.strip_prefix('u')?;
        (!digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())).then_some(title.trim())
    }))
}

/// The package that has the input focus, from the output of `dumpsys window`.
///
/// Reads `mCurrentFocus=`. If it names a window that is not an app (`NotificationShade` over
/// the lock screen, a status bar, an ANR dialog), the answer is `None`: there is no app to name,
/// and the app behind it is not the one that gets input. Only when `mCurrentFocus` is `null` or
/// missing does it fall back to the app in `mFocusedApp=`.
pub fn focused_package(dumpsys_window: &str) -> Option<String> {
    let title = match title_after(dumpsys_window, "mCurrentFocus=") {
        Some(title) => title,
        None => title_after(dumpsys_window, "mFocusedApp=")?,
    };
    package_of(title?).map(str::to_string)
}

/// The package of the current keyboard, from the output of
/// `settings get secure default_input_method` (`package/Service`).
///
/// `None` for the literal `null` that `settings` prints when the value is unset, and for an
/// empty output.
pub fn default_ime(settings_output: &str) -> Option<String> {
    let value = settings_output.trim();
    let pkg = value.split('/').next()?.trim();
    (!pkg.is_empty() && pkg != "null").then(|| pkg.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIXEL_LOCKED: &str = include_str!("../tests/fixtures/system/pixel-locked-dumpsys-window.txt");
    const EMULATOR_UNLOCKED: &str = include_str!("../tests/fixtures/system/emulator-unlocked-dumpsys-window.txt");
    const PIXEL_UNLOCKED: &str = include_str!("../tests/fixtures/system/pixel-unlocked-dumpsys-window.txt");

    #[test]
    fn lock_states_from_fixtures() {
        assert_eq!(lock_state(PIXEL_LOCKED), LockState::Locked);
        assert_eq!(lock_state(EMULATOR_UNLOCKED), LockState::Unlocked);
    }

    #[test]
    fn pixel_unlocked_with_settings_in_front() {
        assert_eq!(lock_state(PIXEL_UNLOCKED), LockState::Unlocked);
        assert_eq!(focused_package(PIXEL_UNLOCKED).as_deref(), Some("com.android.settings"));
    }

    #[test]
    fn contradiction_is_uncertain() {
        assert_eq!(
            lock_state("isKeyguardShowing=false\nmShowingDream=false mDreamingLockscreen=true\n"),
            LockState::Uncertain
        );
        assert_eq!(lock_state(""), LockState::Uncertain);
        assert_eq!(lock_state("mCurrentFocus=null\n"), LockState::Uncertain);
    }

    #[test]
    fn only_a_hidden_keyguard_means_unlocked() {
        // A locked phone with the screen on: the keyguard shows, nothing dreams.
        assert_eq!(
            lock_state("isKeyguardShowing=true\nmShowingDream=false mDreamingLockscreen=false\n"),
            LockState::Locked
        );
        assert_eq!(lock_state("    isKeyguardShowing=true\n"), LockState::Locked);
        assert_eq!(lock_state("    isKeyguardShowing=false\n"), LockState::Unlocked);
        assert_eq!(
            lock_state("isKeyguardShowing=false\nmShowingDream=false mDreamingLockscreen=false\n"),
            LockState::Unlocked
        );
        // A dreaming-lockscreen flag alone never unlocks, and never locks.
        assert_eq!(lock_state("mShowingDream=false mDreamingLockscreen=false\n"), LockState::Uncertain);
        assert_eq!(lock_state("mShowingDream=false mDreamingLockscreen=true\n"), LockState::Uncertain);
        assert_eq!(lock_state("isKeyguardShowing=maybe\n"), LockState::Uncertain);
    }

    #[test]
    fn the_first_display_decides() {
        let two =
            "isKeyguardShowing=false\nmDreamingLockscreen=false\nisKeyguardShowing=true\nmDreamingLockscreen=true\n";
        assert_eq!(lock_state(two), LockState::Unlocked);
    }

    #[test]
    fn focused_package_from_fixture() {
        assert_eq!(focused_package(EMULATOR_UNLOCKED).as_deref(), Some("com.android.settings"));
    }

    #[test]
    fn focus_on_a_system_window_is_not_an_app() {
        // Locked: NotificationShade has the focus. The app behind it (Chrome, the focused app)
        // is not the one that gets input, so there is no package.
        assert_eq!(focused_package(PIXEL_LOCKED), None);
        let anr = "  mCurrentFocus=Window{9 u0 Application Not Responding: com.example.app}\n  mFocusedApp=ActivityRecord{1 u0 com.example.app/.Main t5}\n";
        assert_eq!(focused_package(anr), None);
        let keyguard =
            "  mCurrentFocus=Window{9 u0 Keyguard}\n  mFocusedApp=ActivityRecord{1 u0 com.example.app/.Main t5}\n";
        assert_eq!(focused_package(keyguard), None);
    }

    #[test]
    fn a_missing_or_null_focus_falls_back_to_the_focused_app() {
        let dump = "  mCurrentFocus=null\n  mFocusedApp=ActivityRecord{1 u0 com.example.app/.Main t5}\n";
        assert_eq!(focused_package(dump).as_deref(), Some("com.example.app"));
        let dump = "  mFocusedApp=ActivityRecord{1 u0 com.example.app/.Main t5}\n";
        assert_eq!(focused_package(dump).as_deref(), Some("com.example.app"));
    }

    #[test]
    fn focused_package_reads_dialog_and_other_users() {
        let dialog = "  mCurrentFocus=Window{9 u0 com.google.android.permissioncontroller/com.android.permissioncontroller.permission.ui.GrantPermissionsActivity}\n";
        assert_eq!(focused_package(dialog).as_deref(), Some("com.google.android.permissioncontroller"));
        // A work profile or secondary user: u10, not u0.
        let work = "  mCurrentFocus=Window{9 u10 com.example.work/com.example.work.Main}\n";
        assert_eq!(focused_package(work).as_deref(), Some("com.example.work"));
        let work_app = "  mCurrentFocus=null\n  mFocusedApp=ActivityRecord{1 u10 com.example.work/.Main t5}\n";
        assert_eq!(focused_package(work_app).as_deref(), Some("com.example.work"));
        assert_eq!(focused_package(""), None);
        assert_eq!(focused_package("  mCurrentFocus=null\n  mFocusedApp=null\n"), None);
        assert_eq!(focused_package("  mCurrentFocus=Window{9 uX com.example.app/.Main}\n"), None);
    }

    #[test]
    fn default_ime_takes_the_package() {
        let out = "com.google.android.inputmethod.latin/com.android.inputmethod.latin.LatinIME\n";
        assert_eq!(default_ime(out).as_deref(), Some("com.google.android.inputmethod.latin"));
        assert_eq!(default_ime("com.example.ime\n").as_deref(), Some("com.example.ime"));
        assert_eq!(default_ime("null\n"), None);
        assert_eq!(default_ime("  \n"), None);
        assert_eq!(default_ime("/com.Foo\n"), None);
    }
}
