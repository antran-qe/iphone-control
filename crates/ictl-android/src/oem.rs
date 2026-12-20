//! What differs between Android makers, kept as data.
//!
//! A maker's quirks (which package shows its permission dialog, which launcher it ships, which
//! battery settings kill a background agent) live in `oem/profiles.json`, not in branches of
//! code. Supporting a new maker or version means editing that file and adding a fixture.
//! [`detect`] picks the profile from `getprop`; a maker with no profile runs on `generic`, and
//! a profile that is not `verified` says so to the user.
//!
//! See section 5.16 of the Android spec.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::OnceLock;

const PROFILES_JSON: &str = include_str!("../oem/profiles.json");
const GENERIC: &str = "generic";

/// One `doctor` check for a maker, in both languages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DoctorCheck {
    /// Stable id of the check, unique inside its profile.
    pub id: String,
    pub title_zh: String,
    pub title_en: String,
    pub hint_zh: String,
    pub hint_en: String,
}

/// Everything the daemon needs to know about one maker. Package lists are Android package ids.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OemProfile {
    /// `generic`, `google`, `samsung`, `xiaomi`, `oppo` or `vivo`.
    pub name: String,
    /// Whether the profile was checked on a real device of this maker. `false` is shown to the
    /// user as "not verified on this maker".
    pub verified: bool,
    /// Packages that show a permission or system dialog (for `alert_check`).
    pub dialog_packages: Vec<String>,
    /// Packages that ask to confirm installing an app over USB.
    pub install_confirm_packages: Vec<String>,
    /// Home screen launchers (for `home` and waiting for the home screen).
    pub launcher_packages: Vec<String>,
    /// Packages that draw the lock screen.
    pub keyguard_packages: Vec<String>,
    /// Checks `doctor` runs only for this maker.
    pub doctor: Vec<DoctorCheck>,
    /// Ids of the battery settings that must be off (or exempt) for the agent.
    pub battery_settings: Vec<String>,
}

/// All profiles, loaded once from `oem/profiles.json`.
///
/// # Panics
///
/// Never in a build that passes its tests: the file is compiled in and checked by
/// `profiles_json_is_valid_and_unique`.
pub fn profiles() -> &'static [OemProfile] {
    static PROFILES: OnceLock<Vec<OemProfile>> = OnceLock::new();
    PROFILES.get_or_init(|| serde_json::from_str(PROFILES_JSON).expect("oem/profiles.json is valid"))
}

/// The profile named `name`, if there is one.
fn profile(name: &str) -> Option<&'static OemProfile> {
    profiles().iter().find(|p| p.name == name)
}

/// The value of a property, if it is set and not blank.
fn prop<'a>(props: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    props.get(key).map(|v| v.trim()).filter(|v| !v.is_empty())
}

/// The profile of the device whose `getprop` is `props`.
///
/// A maker is told by its own ROM property (One UI, MIUI or HyperOS, ColorOS, vivo's OS); a
/// Google phone by its manufacturer. A blank value counts as absent. Anything else, including a
/// maker without a profile, is `generic`.
pub fn detect(props: &BTreeMap<String, String>) -> &'static OemProfile {
    let has = |key: &str| prop(props, key).is_some();
    let name = if has("ro.build.version.oneui") {
        "samsung"
    } else if has("ro.miui.ui.version.name") || has("ro.mi.os.version.name") {
        "xiaomi"
    } else if has("ro.build.version.opporom") {
        "oppo"
    } else if has("ro.vivo.os.version") {
        "vivo"
    } else if prop(props, "ro.product.manufacturer").is_some_and(|m| m.eq_ignore_ascii_case("Google")) {
        "google"
    } else {
        GENERIC
    };
    profile(name).or_else(|| profile(GENERIC)).expect("oem/profiles.json has a generic profile")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    const PIXEL_GETPROP: &str = include_str!("../tests/fixtures/system/pixel-getprop.txt");
    const EMULATOR_GETPROP: &str = include_str!("../tests/fixtures/adb/getprop-emulator.txt");

    /// `[key]: [value]` lines, the shape of `getprop`.
    fn parse(text: &str) -> BTreeMap<String, String> {
        text.lines()
            .filter_map(|line| {
                let (key, value) = line.strip_prefix('[')?.split_once("]: [")?;
                Some((key.to_string(), value.strip_suffix(']')?.to_string()))
            })
            .collect()
    }

    fn props(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn detect_pixel_is_google() {
        let profile = detect(&parse(PIXEL_GETPROP));
        assert_eq!(profile.name, "google");
        assert!(profile.verified);
    }

    #[test]
    fn detect_emulator_follows_its_manufacturer() {
        // A Google-built emulator image reports manufacturer Google, so it gets the Google profile.
        assert_eq!(detect(&parse(EMULATOR_GETPROP)).name, "google");
    }

    #[test]
    fn detect_by_each_marker() {
        let cases: [(&[(&str, &str)], &str); 6] = [
            (&[("ro.product.manufacturer", "samsung"), ("ro.build.version.oneui", "70000")], "samsung"),
            (&[("ro.product.manufacturer", "Xiaomi"), ("ro.miui.ui.version.name", "V14")], "xiaomi"),
            (&[("ro.product.manufacturer", "Xiaomi"), ("ro.mi.os.version.name", "OS2")], "xiaomi"),
            (&[("ro.product.manufacturer", "OPPO"), ("ro.build.version.opporom", "V14.0")], "oppo"),
            (&[("ro.product.manufacturer", "vivo"), ("ro.vivo.os.version", "14.0")], "vivo"),
            (&[("ro.product.manufacturer", "Google")], "google"),
        ];
        for (pairs, name) in cases {
            assert_eq!(detect(&props(pairs)).name, name, "{pairs:?}");
        }
    }

    #[test]
    fn a_rom_marker_beats_the_manufacturer() {
        // A OnePlus phone reports its own manufacturer, but the ColorOS marker decides.
        let p = props(&[("ro.product.manufacturer", "OnePlus"), ("ro.build.version.opporom", "V13.1")]);
        assert_eq!(detect(&p).name, "oppo");
        // A blank marker is not a marker.
        let p = props(&[("ro.product.manufacturer", "Google"), ("ro.build.version.oneui", " ")]);
        assert_eq!(detect(&p).name, "google");
    }

    #[test]
    fn unknown_is_generic() {
        assert_eq!(detect(&props(&[("ro.product.manufacturer", "Fairphone")])).name, "generic");
        assert_eq!(detect(&BTreeMap::new()).name, "generic");
    }

    #[test]
    fn profiles_json_is_valid_and_unique() {
        let all = profiles();
        let names: BTreeSet<&str> = all.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names.len(), all.len(), "profile names are unique");
        for name in ["generic", "google", "samsung", "xiaomi", "oppo", "vivo"] {
            assert!(names.contains(name), "{name} has a profile");
        }
        for p in all {
            let ids: BTreeSet<&str> = p.doctor.iter().map(|d| d.id.as_str()).collect();
            assert_eq!(ids.len(), p.doctor.len(), "{}: doctor ids are unique", p.name);
            for d in &p.doctor {
                for (field, text) in [
                    ("title_zh", &d.title_zh),
                    ("title_en", &d.title_en),
                    ("hint_zh", &d.hint_zh),
                    ("hint_en", &d.hint_en),
                ] {
                    assert!(!text.trim().is_empty(), "{}/{}: {field} is filled", p.name, d.id);
                }
                assert!(!d.title_zh.is_ascii(), "{}/{}: title_zh is Chinese", p.name, d.id);
                assert!(!d.hint_zh.is_ascii(), "{}/{}: hint_zh is Chinese", p.name, d.id);
            }
            assert!(!p.dialog_packages.is_empty() && !p.keyguard_packages.is_empty(), "{}", p.name);
            let lists = [
                ("dialog_packages", &p.dialog_packages),
                ("install_confirm_packages", &p.install_confirm_packages),
                ("launcher_packages", &p.launcher_packages),
                ("keyguard_packages", &p.keyguard_packages),
            ];
            for (field, list) in lists {
                let unique: BTreeSet<&str> = list.iter().map(String::as_str).collect();
                assert_eq!(unique.len(), list.len(), "{}: {field} has no duplicates", p.name);
                for pkg in list {
                    // "android" is the framework's own package; every other id is dotted.
                    let shape_ok = !pkg.is_empty()
                        && pkg.chars().all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_' | '.'))
                        && !pkg.starts_with('.')
                        && !pkg.ends_with('.')
                        && !pkg.contains("..");
                    assert!(
                        shape_ok && (pkg.contains('.') || pkg == "android"),
                        "{}: {field}: bad package id {pkg:?}",
                        p.name
                    );
                }
            }
        }
    }

    #[test]
    fn profile_data_matches_the_spec() {
        let by = |name: &str| profile(name).unwrap();
        for name in ["generic", "google"] {
            let p = by(name);
            assert!(p.verified, "{name}");
            for pkg in ["com.android.permissioncontroller", "com.google.android.permissioncontroller", "android"] {
                assert!(p.dialog_packages.iter().any(|d| d == pkg), "{name}: {pkg}");
            }
        }
        let samsung = by("samsung");
        assert!(!samsung.verified);
        let ids: Vec<&str> = samsung.doctor.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["auto_blocker", "never_sleeping_apps"]);
        assert!(by("xiaomi").dialog_packages.iter().any(|d| d == "com.lbe.security.miui"));
        assert!(by("oppo").dialog_packages.iter().any(|d| d == "com.coloros.securitypermission"));
        for name in ["xiaomi", "oppo", "vivo"] {
            assert!(!by(name).verified, "{name}");
        }
    }
}
