//! Which platform an instance is for: iOS (the default, what there always was) or Android
//! (docs/superpowers/specs/2026-12-19-android-support-design.md 5.1).
//!
//! A named Android instance is registered in its own registry, [`ANDROID_REGISTRY`] beside the iOS one (`instances`),
//! with the same file format: the iOS daemon only scans its own, so it never sees an Android instance. The platform
//! of a named instance is where it is registered; the default instance's is the [`env::PLATFORM`] setting.

use std::path::{Path, PathBuf};

use crate::env;

/// The directory name of the Android registry, beside the iOS registry
pub const ANDROID_REGISTRY: &str = "instances-android";

/// The Android registry beside the iOS registry `ios_registry`
pub fn android_registry_dir(ios_registry: &Path) -> PathBuf {
    ios_registry.with_file_name(ANDROID_REGISTRY)
}

/// Which daemon an instance runs ([`env::PLATFORM`])
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Platform {
    #[default]
    Ios,
    Android,
}

impl Platform {
    /// The platform from its setting (unset or empty: iOS). Any other value is an error, never taken for iOS: a
    /// daemon started for the wrong platform would leave the device alone and say nothing
    pub fn from_setting(v: Option<&str>) -> Result<Platform, String> {
        match v {
            None | Some("") | Some("ios") => Ok(Platform::Ios),
            Some("android") => Ok(Platform::Android),
            Some(v) => Err(ictl_l10n::trf!(
                "{} 的值 {:?} 不对：只能是 ios 或 android",
                "{} is {:?}: it can only be ios or android",
                env::PLATFORM,
                v
            )),
        }
    }

    /// The value of its setting: `ios` or `android`
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Ios => "ios",
            Platform::Android => "android",
        }
    }
}

impl std::fmt::Display for Platform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DaemonSnapshot, InstanceIdentity};

    /// Unset, empty and `ios` are iOS, `android` is Android; anything else is an error naming the setting and the
    /// value, never taken for iOS
    #[test]
    fn the_setting_reads_as_before() {
        assert_eq!(Platform::from_setting(None), Ok(Platform::Ios));
        assert_eq!(Platform::from_setting(Some("")), Ok(Platform::Ios));
        assert_eq!(Platform::from_setting(Some("ios")), Ok(Platform::Ios));
        assert_eq!(Platform::from_setting(Some("android")), Ok(Platform::Android));
        let e = ictl_l10n::with_lang(ictl_l10n::Lang::En, || Platform::from_setting(Some("wp"))).unwrap_err();
        assert_eq!(e, "ICTL_PLATFORM is \"wp\": it can only be ios or android");
        assert_eq!(Platform::default(), Platform::Ios);
        assert_eq!((Platform::Ios.to_string(), Platform::Android.to_string()), ("ios".into(), "android".into()));
    }

    /// The registry a daemon reports reading tells its platform: `instances-android` is Android, anything else (or
    /// no identity, an older daemon) iOS
    #[test]
    fn a_daemon_is_android_by_the_registry_it_reads() {
        let with = |registry: &str| DaemonSnapshot {
            instance: Some(InstanceIdentity {
                name: "default".into(),
                id: "default".into(),
                data_dir: "/d".into(),
                root: "/d".into(),
                registry: registry.into(),
                socket: "/d/ctl.sock".into(),
                boot_id: "b".into(),
                selection_generation: 0,
            }),
            ..Default::default()
        };
        assert_eq!(with("/x/instances-android").platform(), Platform::Android);
        assert_eq!(with("/x/instances").platform(), Platform::Ios);
        assert_eq!(DaemonSnapshot::default().platform(), Platform::Ios);
        assert_eq!(android_registry_dir(Path::new("/x/instances")), Path::new("/x/instances-android"));
    }
}
