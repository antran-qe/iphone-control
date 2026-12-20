//! The Android instance registry, and what a named instance must have to start.
//!
//! Named instances are registered like the iOS ones (`ictl_protocol::instance`: one `<name>.env` each), in a directory
//! of their own beside the iOS registry: `instances-android` next to `instances` (the registry of [`Config`]). An iOS
//! instance doesn't restrict an Android daemon, nor an Android one an iOS daemon.

use std::path::PathBuf;

use ictl_protocol::{env, instance};

use crate::Config;

const DIR: &str = "instances-android";

/// The Android registry directory: beside the iOS registry of `cfg` ([`Config::registry`]), with the same parent
pub fn android_registry_dir(cfg: &Config) -> PathBuf {
    cfg.registry.with_file_name(DIR)
}

/// Whether this daemon may only use the devices its own registration names: it is the default instance, and named
/// Android instances are registered or reserved (what the iOS daemon does with its own registry,
/// `Config::shared_with_others`). A registry that can't be read counts as having some, since a default instance that
/// took a device a named one has would take it from that one
pub fn restricted(cfg: &Config) -> bool {
    cfg.instance.is_none() && instance::scan(&android_registry_dir(cfg)).map(|s| s.any()).unwrap_or(true)
}

/// Before a daemon starts: a named instance has its device and its id (it starts from its registration, as
/// `instance add` wrote it)
pub fn check_instance(cfg: &Config) -> anyhow::Result<()> {
    let Some(name) = &cfg.instance else { return Ok(()) };
    if cfg.device.is_none() || cfg.instance_id.is_empty() {
        anyhow::bail!(
            "{}",
            ictl_l10n::trf!(
                "实例 {} 缺 {} 或 {}：命名实例要按它的登记启动（--instance {}）",
                "The instance {} has no {} or {}: a named instance starts from its registration (--instance {})",
                name,
                env::UDID,
                env::INSTANCE_ID,
                name
            )
        );
    }
    Ok(())
}

/// A named instance's daemon, its lifecycle lock just taken: its registration is still there, with its id and data
/// directory (removed meanwhile, or removed and added again, it doesn't start from what it read before)
pub fn check_still_registered(cfg: &Config) -> anyhow::Result<()> {
    let Some(name) = &cfg.instance else { return Ok(()) };
    let reg = instance::read(&android_registry_dir(cfg), name)?;
    let ok = reg.is_some_and(|r| r.managed.id == cfg.instance_id && r.managed.data_dir == cfg.data_dir);
    anyhow::ensure!(
        ok,
        "{}",
        ictl_l10n::trf!(
            "实例 {} 的登记已经不是这个进程启动时读的那份（被移除或重新添加过），不启动",
            "The instance {}'s registration isn't the one this process started from (removed, or added again): not started",
            name
        )
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use ictl_protocol::instance::{Managed, Registered};

    use super::*;

    fn config(root: &Path) -> Config {
        Config {
            data_dir: root.join("data"),
            root: root.join("data"),
            instance: None,
            instance_id: instance::DEFAULT_ID.into(),
            registry: root.join("instances"),
            socket: root.join("ctl.sock"),
            device: None,
            agent_apks: (root.join("server.apk"), root.join("test.apk")),
            offline_alert: Duration::ZERO,
            maintenance_dir: Some(root.join("maintenance")),
            adb: ictl_android::adb::Adb::new(([127, 0, 0, 1], 9).into()),
        }
    }

    fn register(dir: &Path, name: &str, id: &str, data_dir: &Path) {
        let r = Registered {
            name: name.into(),
            managed: Managed {
                socket: dir.join(format!("{name}.sock")),
                data_dir: data_dir.into(),
                udid: "emulator:Pixel_9a_automation".into(),
                port: 8801,
                id: id.into(),
            },
            settings: vec![],
        };
        instance::write_file(dir, &format!("{name}.env"), instance::render(&r).unwrap().as_bytes()).unwrap();
    }

    fn named(root: &Path, name: &str) -> Config {
        let mut cfg = config(root);
        cfg.instance = Some(name.into());
        cfg.instance_id = "3f2a".into();
        cfg.data_dir = root.join("data/instances").join(name);
        cfg.device = Some("emulator:Pixel_9a_automation".into());
        cfg
    }

    #[test]
    fn android_registry_is_beside_the_ios_one() {
        let cfg = config(Path::new("/c/iphone-control"));
        assert_eq!(android_registry_dir(&cfg), Path::new("/c/iphone-control/instances-android"));
    }

    #[test]
    fn restricted_only_for_default_with_named_android_instances() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = config(tmp.path());
        let android = android_registry_dir(&cfg);
        assert!(!restricted(&cfg), "no registry at all");
        // an iOS instance doesn't restrict the Android daemon
        std::fs::create_dir_all(&cfg.registry).unwrap();
        register(&cfg.registry, "y", "id-y", &tmp.path().join("y"));
        assert!(!restricted(&cfg));
        // a named Android one does, the default instance only
        std::fs::create_dir_all(&android).unwrap();
        register(&android, "x", "id-x", &tmp.path().join("x"));
        assert!(restricted(&cfg));
        let mut named = cfg.clone();
        named.instance = Some("x".into());
        assert!(!restricted(&named));
    }

    #[test]
    fn restricted_when_the_registry_cannot_be_read() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = config(tmp.path());
        let android = android_registry_dir(&cfg);
        std::fs::create_dir_all(&android).unwrap();
        std::fs::write(android.join("x.env"), "not a registration").unwrap();
        assert!(restricted(&cfg));
    }

    #[test]
    fn named_instance_needs_its_device_and_id() {
        let tmp = tempfile::tempdir().unwrap();
        check_instance(&config(tmp.path())).unwrap();
        check_instance(&named(tmp.path(), "a")).unwrap();
        let mut no_device = named(tmp.path(), "a");
        no_device.device = None;
        let mut no_id = named(tmp.path(), "a");
        no_id.instance_id = String::new();
        for cfg in [no_device, no_id] {
            let e = ictl_l10n::with_lang(ictl_l10n::Lang::En, || check_instance(&cfg)).unwrap_err().to_string();
            assert_eq!(
                e,
                "The instance a has no IPHONE_UDID or IPHONE_CONTROL_INSTANCE_ID: a named instance starts from its \
                 registration (--instance a)"
            );
        }
    }

    #[test]
    fn named_instance_starts_only_from_its_registration_as_it_is() {
        let tmp = tempfile::tempdir().unwrap();
        check_still_registered(&config(tmp.path())).unwrap();
        let cfg = named(tmp.path(), "a");
        let dir = android_registry_dir(&cfg);
        std::fs::create_dir_all(&dir).unwrap();
        let refused = |cfg: &Config| {
            ictl_l10n::with_lang(ictl_l10n::Lang::En, || check_still_registered(cfg)).unwrap_err().to_string()
        };
        let text = "The instance a's registration isn't the one this process started from (removed, or added again): \
                    not started";
        assert_eq!(refused(&cfg), text, "not registered");
        // registered in the iOS registry only
        std::fs::create_dir_all(&cfg.registry).unwrap();
        register(&cfg.registry, "a", &cfg.instance_id, &cfg.data_dir);
        assert_eq!(refused(&cfg), text, "an iOS registration is not an Android one");
        register(&dir, "a", &cfg.instance_id, &cfg.data_dir);
        check_still_registered(&cfg).unwrap();
        register(&dir, "a", "another-id", &cfg.data_dir);
        assert_eq!(refused(&cfg), text, "added again: another id");
        register(&dir, "a", &cfg.instance_id, &tmp.path().join("elsewhere"));
        assert_eq!(refused(&cfg), text, "added again: another data directory");
    }
}
