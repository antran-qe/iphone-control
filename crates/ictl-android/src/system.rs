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
    /// The dump says both or neither, or says nothing.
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
/// Reads `isKeyguardShowing=` and `mDreamingLockscreen=`. When both are present they must
/// agree; one alone decides; two that disagree, none, or a value that is not a boolean is
/// [`LockState::Uncertain`].
pub fn lock_state(dumpsys_window: &str) -> LockState {
    let flags = [KEYGUARD_KEY, DREAMING_LOCKSCREEN_KEY].map(|key| first_flag(dumpsys_window, key));
    let mut seen = Vec::new();
    for flag in flags.into_iter().flatten() {
        match flag {
            Ok(value) => seen.push(value),
            Err(()) => return LockState::Uncertain,
        }
    }
    match seen.as_slice() {
        [] => LockState::Uncertain,
        all if all.iter().all(|v| *v) => LockState::Locked,
        all if all.iter().all(|v| !*v) => LockState::Unlocked,
        _ => LockState::Uncertain,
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

/// The package of the first line that starts with `key` and holds `... u0 <component>` before a
/// closing `}` or a task id.
fn package_after(text: &str, key: &str) -> Option<String> {
    let line = text.lines().map(str::trim_start).find_map(|l| l.strip_prefix(key))?;
    let inner = line.split_once('{')?.1;
    let inner = inner.rsplit_once('}').map_or(inner, |(head, _)| head);
    // `Window{hash u0 <title>}` or `ActivityRecord{hash u0 <component> tNN}`: the title is
    // everything after `u0 `; for an activity record the trailing `tNN` is dropped.
    let title = inner.split_once(" u0 ")?.1;
    let title = match title.rsplit_once(" t") {
        Some((head, tail)) if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) => head,
        _ => title,
    };
    package_of(title.trim()).map(str::to_string)
}

/// The package that has the input focus, from the output of `dumpsys window`.
///
/// Reads `mCurrentFocus=`; when that is empty or a system window such as `NotificationShade`
/// (the lock screen, the shade), falls back to the app in `mFocusedApp=`. So on a locked phone
/// this is the app behind the lock screen: check [`lock_state`] first.
pub fn focused_package(dumpsys_window: &str) -> Option<String> {
    package_after(dumpsys_window, "mCurrentFocus=").or_else(|| package_after(dumpsys_window, "mFocusedApp="))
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

    #[test]
    fn lock_states_from_fixtures() {
        assert_eq!(lock_state(PIXEL_LOCKED), LockState::Locked);
        assert_eq!(lock_state(EMULATOR_UNLOCKED), LockState::Unlocked);
    }

    #[test]
    fn contradiction_is_uncertain() {
        assert_eq!(
            lock_state("isKeyguardShowing=true\nmShowingDream=false mDreamingLockscreen=false\n"),
            LockState::Uncertain
        );
        assert_eq!(
            lock_state("isKeyguardShowing=false\nmShowingDream=false mDreamingLockscreen=true\n"),
            LockState::Uncertain
        );
        assert_eq!(lock_state(""), LockState::Uncertain);
        assert_eq!(lock_state("mCurrentFocus=null\n"), LockState::Uncertain);
    }

    #[test]
    fn one_key_alone_decides() {
        assert_eq!(lock_state("    isKeyguardShowing=true\n"), LockState::Locked);
        assert_eq!(lock_state("    mShowingDream=false mDreamingLockscreen=false\n"), LockState::Unlocked);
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
    fn focus_on_a_system_window_falls_back_to_the_focused_app() {
        // Locked: NotificationShade has the focus, the app behind it is the focused app.
        assert_eq!(focused_package(PIXEL_LOCKED).as_deref(), Some("com.android.chrome"));
        let dump = "  mCurrentFocus=null\n  mFocusedApp=ActivityRecord{1 u0 com.example.app/.Main t5}\n";
        assert_eq!(focused_package(dump).as_deref(), Some("com.example.app"));
    }

    #[test]
    fn focused_package_reads_dialog_and_odd_windows() {
        let dialog = "  mCurrentFocus=Window{9 u0 com.google.android.permissioncontroller/com.android.permissioncontroller.permission.ui.GrantPermissionsActivity}\n";
        assert_eq!(focused_package(dialog).as_deref(), Some("com.google.android.permissioncontroller"));
        let anr = "  mCurrentFocus=Window{9 u0 Application Not Responding: com.example.app}\n  mFocusedApp=null\n";
        assert_eq!(focused_package(anr), None);
        assert_eq!(focused_package(""), None);
        assert_eq!(focused_package("  mCurrentFocus=null\n  mFocusedApp=null\n"), None);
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
