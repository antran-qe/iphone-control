//! Reading the lock, the focused app and the keyboard from `dumpsys` and `settings` output.
//!
//! Pure parsers: the caller runs the commands. A value that cannot be read is `None` or
//! [`LockState::Uncertain`], never a guess.

const KEYGUARD_KEY: &str = "isKeyguardShowing=";
const DREAMING_LOCKSCREEN_KEY: &str = "mDreamingLockscreen=";
const SYSTEM_UI: &str = "com.android.systemui";
/// Titles of SystemUI's own windows, as the start of the title (`NavigationBar0` is display 0's,
/// `ScreenDecorOverlayBottom` the bottom one).
const SYSTEM_UI_WINDOWS: [&str; 7] = [
    "NotificationShade",
    "StatusBar",
    "Keyguard",
    "NavigationBar",
    "ScreenDecorOverlay",
    "VolumeDialog",
    "ShadeWindow",
];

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
///   camera or a call, is still locked);
/// - `false` with `mDreamingLockscreen=true` is `Uncertain`, a real contradiction;
/// - `false` with `mDreamingLockscreen` false or absent is `Unlocked`;
/// - missing, or not a boolean, is `Uncertain`, whatever else the dump says.
///
/// A Pixel 8a on Android 16, locked with the screen on, reports `isKeyguardShowing=true`,
/// `mDreamingLockscreen=true` and `mShowingDream=false`, with `NotificationShade` focused:
/// `mDreamingLockscreen` is true on the lock screen even with no dream showing.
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

/// Who has the input focus, from the output of `dumpsys window`: the package that owns the
/// focused window; never `None` while a window has the focus.
///
/// Unlike [`focused_package`], a focused window that is not an app's activity still names its
/// owner. The owner is the `package=` of the window's own block (`Window #<n> Window{…}:`) in the
/// dump: an app's popup or overflow menu (`PopupWindow:<hash>`, `Pop-Up Window`) is the app's,
/// SystemUI's shade and bars are `com.android.systemui`, an ANR dialog is `android`. Without that
/// block (a dump cut short), a `pkg/Activity` title gives its package, SystemUI's own titles give
/// `com.android.systemui`, and any other title is the title itself; a focused window whose title
/// cannot be read is the whole value of the line. Only when `mCurrentFocus` is `null` or missing
/// does it fall back to the app in `mFocusedApp=`; `None` when that is unknown too.
pub fn focus_owner(dumpsys_window: &str) -> Option<String> {
    let Some(title) = title_after(dumpsys_window, "mCurrentFocus=") else {
        return title_after(dumpsys_window, "mFocusedApp=")?.and_then(package_of).map(str::to_string);
    };
    let window = value_after(dumpsys_window, "mCurrentFocus=")?;
    if let Some(pkg) = window_package(dumpsys_window, window) {
        return Some(pkg.to_string());
    }
    let Some(title) = title else { return Some(window.to_string()) };
    if let Some(pkg) = package_of(title) {
        return Some(pkg.to_string());
    }
    let system_ui = SYSTEM_UI_WINDOWS.iter().any(|prefix| title.starts_with(prefix));
    Some(if system_ui { SYSTEM_UI } else { title }.to_string())
}

/// The value of the first line that starts with `key`, trimmed.
fn value_after<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().map(str::trim_start).find_map(|l| l.strip_prefix(key)).map(str::trim)
}

/// The `package=` of the block of `window` (`Window{hash u<user> <title>}`) in the windows
/// section of `dumpsys window`: the block starts at `Window #<n> <window>:` and ends at the next
/// `Window #`. `None` when the dump has no such block, or the block names no package.
fn window_package<'a>(dumpsys_window: &'a str, window: &str) -> Option<&'a str> {
    let header = format!("{window}:");
    let is_header = |line: &str| {
        line.strip_prefix("Window #").and_then(|rest| rest.split_once(' ')).is_some_and(|(n, rest)| {
            !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) && rest.trim_end() == header
        })
    };
    let mut lines = dumpsys_window.lines().map(str::trim_start);
    lines.find(|l| is_header(l))?;
    lines
        .take_while(|l| !l.starts_with("Window #"))
        .flat_map(str::split_whitespace)
        .find_map(|token| token.strip_prefix("package="))
        .filter(|pkg| !pkg.is_empty())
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
    /// Settings' overflow menu open on the emulator: the focus lines and three window blocks.
    const EMULATOR_POPUP: &str = include_str!("../tests/fixtures/system/emulator-popup-dumpsys-window.txt");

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
        // A locked phone with the screen on, as a Pixel 8a on Android 16 reports it: the keyguard
        // shows and the lock screen "dreams", though no dream shows.
        assert_eq!(
            lock_state("isKeyguardShowing=true\nmShowingDream=false mDreamingLockscreen=true\n"),
            LockState::Locked
        );
        // The keyguard decides whatever the dreaming flag says.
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
    fn focus_owner_from_fixtures() {
        // Locked: the shade has the focus, and SystemUI owns it; the app behind it does not count.
        assert_eq!(focus_owner(PIXEL_LOCKED).as_deref(), Some("com.android.systemui"));
        assert_eq!(focus_owner(PIXEL_UNLOCKED).as_deref(), Some("com.android.settings"));
        assert_eq!(focus_owner(EMULATOR_UNLOCKED).as_deref(), Some("com.android.settings"));
    }

    #[test]
    fn focus_on_a_system_window_has_an_owner() {
        let app = "  mFocusedApp=ActivityRecord{1 u0 com.example.app/.Main t5}\n";
        let focus = |title: &str| focus_owner(&format!("  mCurrentFocus=Window{{9 u0 {title}}}\n{app}"));
        for systemui in ["NotificationShade", "StatusBar", "Keyguard", "NavigationBar0", "ScreenDecorOverlay"] {
            assert_eq!(focus(systemui).as_deref(), Some("com.android.systemui"), "{systemui}");
        }
        // Any other title that is not a package is named as it is, never the app behind it.
        assert_eq!(
            focus("Application Not Responding: com.example.app").as_deref(),
            Some("Application Not Responding: com.example.app")
        );
        // A title alone, with no window block in the dump to name its owner, is the last resort.
        assert_eq!(focus("PopupWindow:6b7a2f").as_deref(), Some("PopupWindow:6b7a2f"));
        assert_eq!(focus("com.example.other/.Dialog").as_deref(), Some("com.example.other"));
        // A focused window whose title cannot be read is still not unknown.
        let odd = format!("  mCurrentFocus=Window{{9 uX com.example.app/.Main}}\n{app}");
        assert_eq!(focus_owner(&odd).as_deref(), Some("Window{9 uX com.example.app/.Main}"));
    }

    /// An app's own popup (an overflow menu) has the focus: its window block names the app, which
    /// is what a tree read under it names too. Trimmed from the emulator's `dumpsys window` with
    /// the overflow menu of Settings' app list open.
    #[test]
    fn a_popup_is_owned_by_its_app() {
        assert_eq!(focused_package(EMULATOR_POPUP), None, "the title is no package");
        assert_eq!(focus_owner(EMULATOR_POPUP).as_deref(), Some("com.android.settings"));
        // The same dump with the shade focused: its block names SystemUI.
        let shade = EMULATOR_POPUP.replace(
            "mCurrentFocus=Window{338e17a u0 Pop-Up Window}",
            "mCurrentFocus=Window{983bd46 u0 NotificationShade}",
        );
        assert_eq!(focus_owner(&shade).as_deref(), Some("com.android.systemui"));
        // A focused window whose block is not in the dump falls back to its title.
        let unlisted = EMULATOR_POPUP
            .replace("mCurrentFocus=Window{338e17a u0 Pop-Up Window}", "mCurrentFocus=Window{1 u0 Pop-Up Window}");
        assert_eq!(focus_owner(&unlisted).as_deref(), Some("Pop-Up Window"));
    }

    #[test]
    fn a_window_block_names_the_owner_of_any_title() {
        let dump = |title: &str, package: &str| {
            format!(
                "  mCurrentFocus=Window{{9 u0 {title}}}\n  mFocusedApp=ActivityRecord{{1 u0 com.example.app/.Main t5}}\n\
                 WINDOW MANAGER WINDOWS (dumpsys window windows)\n\
                 \x20 Window #0 Window{{8 u0 Other}}:\n\
                 \x20   mOwnerUid=10101 showForAllUsers=false package=com.example.other appop=NONE\n\
                 \x20 Window #1 Window{{9 u0 {title}}}:\n\
                 \x20   mDisplayId=0 taskId=5 mSession=Session{{1 2:u0a100}}\n\
                 \x20   mOwnerUid=10100 showForAllUsers=false package={package} appop=NONE\n\
                 \x20 Window #2 Window{{7 u0 Next}}:\n\
                 \x20   mOwnerUid=10102 showForAllUsers=false package=com.example.next appop=NONE\n"
            )
        };
        assert_eq!(focus_owner(&dump("PopupWindow:6b7a2f", "com.example.app")).as_deref(), Some("com.example.app"));
        assert_eq!(
            focus_owner(&dump("NotificationShade", "com.android.systemui")).as_deref(),
            Some("com.android.systemui")
        );
        // An ANR dialog is the system's: its block names `android`, not the app it is about.
        let anr = dump("Application Not Responding: com.example.app", "android");
        assert_eq!(focus_owner(&anr).as_deref(), Some("android"));
        // A block without a package says nothing: the title decides.
        let bare = dump("StatusBar", "").replace("package= ", "");
        assert_eq!(focus_owner(&bare).as_deref(), Some("com.android.systemui"));
    }

    #[test]
    fn focus_owner_falls_back_to_the_focused_app_only_without_a_focused_window() {
        let dump = "  mCurrentFocus=null\n  mFocusedApp=ActivityRecord{1 u10 com.example.work/.Main t5}\n";
        assert_eq!(focus_owner(dump).as_deref(), Some("com.example.work"));
        let dump = "  mFocusedApp=ActivityRecord{1 u0 com.example.app/.Main t5}\n";
        assert_eq!(focus_owner(dump).as_deref(), Some("com.example.app"));
        assert_eq!(focus_owner("  mCurrentFocus=null\n  mFocusedApp=null\n"), None);
        assert_eq!(focus_owner("  mCurrentFocus=null\n  mFocusedApp=ActivityRecord{1 uX x/.Main t5}\n"), None);
        assert_eq!(focus_owner(""), None);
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
