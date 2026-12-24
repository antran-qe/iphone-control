//! What the keyguard shows, read from the agent's hierarchy: the bouncer, the screen that asks for
//! the PIN, password or pattern before the phone opens.
//!
//! SystemUI draws it, so only its windows count: an app's own `pinEntry` is not a bouncer. A PIN
//! bouncer has an entry (`pinEntry`, an `EditText` that shows one `•` per digit typed, or its hint
//! when empty) and the keys `key0` to `key9`. After too many wrong codes SystemUI disables the
//! entry and the keys until the lockout ends, which is what [`PinPad::ready`] tells apart.

use crate::tree::AndroidNode;

/// The package of the keyguard's windows.
const SYSTEMUI: &str = "com.android.systemui";

/// What the keyguard asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bouncer {
    /// No bouncer: an app, the home screen, or the lock screen's clock before it is swiped up.
    None,
    /// A PIN bouncer: SystemUI's `pinEntry` is a password `EditText` (its `password` flag is set
    /// and its class ends with `EditText`) and the keys are there. A `pinEntry` that is not
    /// both is no PIN entry that can be typed into, and reads as [`Bouncer::Other`].
    Pin(PinPad),
    /// A password bouncer (`passwordEntry`).
    Password,
    /// A pattern bouncer (`lockPatternView`).
    Pattern,
    /// SystemUI shows a keyguard view that is none of those: the fingerprint-only bouncer
    /// (`alternate_bouncer`), a security view of a kind this crate does not know.
    Other,
}

/// A PIN bouncer as the hierarchy shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinPad {
    /// How many digits the entry holds: its characters, none while it shows its hint.
    pub dots: usize,
    /// The entry and all ten keys are there and enabled. A lockout after wrong codes, or a
    /// bouncer still animating in, is not ready: typing then is not taken.
    pub ready: bool,
}

/// The bouncer the windows of a dump show. A SystemUI `pinEntry` counts as a PIN entry only when
/// it is a password `EditText` (a class ending with `EditText`, `password` set): any other one is
/// [`Bouncer::Other`], never a [`PinPad`], so a digit is not sent to something that is not the
/// PIN entry.
pub fn bouncer_of(windows: &[AndroidNode]) -> Bouncer {
    let nodes: Vec<&AndroidNode> =
        windows.iter().flat_map(AndroidNode::nodes).filter(|n| n.package == SYSTEMUI).collect();
    let find = |name: &str| nodes.iter().find(|n| id_is(n, name)).copied();

    let entry = find("pinEntry");
    if let Some(entry) = entry.filter(|e| e.password && e.class.ends_with("EditText")) {
        let dots = if entry.showing_hint { 0 } else { entry.text.chars().count() };
        let keys = (0..=9).all(|d| find(&format!("key{d}")).is_some_and(|k| k.enabled));
        return Bouncer::Pin(PinPad { dots, ready: entry.enabled && keys });
    }
    if find("passwordEntry").is_some() {
        return Bouncer::Password;
    }
    if find("lockPatternView").is_some() {
        return Bouncer::Pattern;
    }
    // A `pinEntry` that is no password EditText is a keyguard view we cannot type into.
    let keyguard_view = entry.is_some()
        || nodes.iter().any(|n| {
            n.resource_id
                .split_once(":id/")
                .is_some_and(|(_, name)| name.starts_with("keyguard_") || name.starts_with("alternate_bouncer"))
        });
    if keyguard_view { Bouncer::Other } else { Bouncer::None }
}

/// Whether the node's resource id is `<package>:id/<name>`.
fn id_is(node: &AndroidNode, name: &str) -> bool {
    node.resource_id.strip_suffix(name).is_some_and(|rest| rest.ends_with(":id/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::parse_hierarchy;

    fn read(name: &str) -> Bouncer {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/keyguard").join(name);
        let xml = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        bouncer_of(&parse_hierarchy(&xml).unwrap())
    }

    #[test]
    fn pin_bouncer_empty() {
        assert_eq!(read("pin_empty.xml"), Bouncer::Pin(PinPad { dots: 0, ready: true }));
    }

    #[test]
    fn pin_bouncer_counts_dots() {
        assert_eq!(read("pin_two_dots.xml"), Bouncer::Pin(PinPad { dots: 2, ready: true }));
    }

    #[test]
    fn pin_bouncer_locked_out_is_not_ready() {
        assert!(matches!(read("pin_locked_out.xml"), Bouncer::Pin(PinPad { ready: false, .. })));
    }

    #[test]
    fn pin_entry_not_password_is_other() {
        assert_eq!(read("pin_entry_not_password.xml"), Bouncer::Other);
    }

    #[test]
    fn pin_entry_not_edittext_is_other() {
        assert_eq!(read("pin_entry_not_edittext.xml"), Bouncer::Other);
    }

    #[test]
    fn a_password_edittext_subclass_is_a_pin_entry() {
        let xml = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/keyguard/pin_empty.xml"),
        )
        .unwrap()
        .replace("class=\"android.widget.EditText\"", "class=\"androidx.appcompat.widget.AppCompatEditText\"");
        assert_eq!(bouncer_of(&parse_hierarchy(&xml).unwrap()), Bouncer::Pin(PinPad { dots: 0, ready: true }));
    }

    #[test]
    fn password_and_pattern() {
        assert_eq!(read("password.xml"), Bouncer::Password);
        assert_eq!(read("pattern.xml"), Bouncer::Pattern);
    }

    #[test]
    fn fingerprint_only_bouncer_is_other() {
        assert_eq!(read("alternate.xml"), Bouncer::Other);
    }

    #[test]
    fn an_app_screen_is_none() {
        assert_eq!(read("app.xml"), Bouncer::None);
    }

    #[test]
    fn a_pin_entry_outside_systemui_is_none() {
        // app.xml has an app's own `pinEntry` and `key0`..`key9`.
        let xml = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/keyguard/app.xml"),
        )
        .unwrap();
        assert!(xml.contains("com.example.notes:id/pinEntry"));
        assert_eq!(read("app.xml"), Bouncer::None);
    }

    #[test]
    fn a_missing_key_is_not_ready() {
        let xml = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/keyguard/pin_empty.xml"),
        )
        .unwrap()
        .replace("id/key7", "id/keySeven");
        assert_eq!(bouncer_of(&parse_hierarchy(&xml).unwrap()), Bouncer::Pin(PinPad { dots: 0, ready: false }));
    }

    #[test]
    fn no_windows_is_none() {
        assert_eq!(bouncer_of(&[]), Bouncer::None);
    }
}
