//! The Android instance registry, and what a named instance must have to start.
//!
//! Named instances are registered like the iOS ones (`ictl_protocol::instance`: one `<name>.env` each), in a directory
//! of their own beside the iOS registry: `instances-android` next to `instances` (the registry of [`Config`]). An iOS
//! instance doesn't restrict an Android daemon, nor an Android one an iOS daemon.

use std::path::{Path, PathBuf};

use ictl_protocol::env;
use ictl_protocol::instance::{self, Anchor};
use ictl_protocol::platform;

use crate::Config;

/// The Android registry directory: beside the iOS registry of `cfg` ([`Config::registry`]), with the same parent
pub fn android_registry_dir(cfg: &Config) -> PathBuf {
    platform::android_registry_dir(&cfg.registry)
}

/// Whether this daemon may only use the devices its own registration names: it is the default instance, and named
/// Android instances are registered or reserved (what the iOS daemon does with its own registry,
/// `Config::shared_with_others`). A registry that can't be read counts as having some, since a default instance that
/// took a device a named one has would take it from that one
pub fn restricted(cfg: &Config) -> bool {
    cfg.instance.is_none() && instance::scan(&android_registry_dir(cfg)).map(|s| s.any()).unwrap_or(true)
}

/// For the default instance, what the Android registry holds now: the devices named instances have or are getting
/// ([`instance::Scan::reserved_by`]). `None` for a named instance (its device is its registration's), or a registry
/// that can't be read (then [`restricted`] holds the default instance to its selection)
pub fn reservations(cfg: &Config) -> Option<instance::Scan> {
    cfg.instance.is_none().then(|| instance::scan(&android_registry_dir(cfg)).ok()).flatten()
}

/// The default instance may not take a device a named Android instance has or is getting, the iOS daemon's
/// `may_take` and its words. Read now, every time (an instance may be under way); a registry that can't be read
/// refuses. A named instance may (its device is its registration's)
pub fn may_take(cfg: &Config, udid: &str) -> Result<(), String> {
    if cfg.instance.is_some() {
        return Ok(());
    }
    let registry = android_registry_dir(cfg);
    let scan = instance::scan(&registry).map_err(|e| {
        ictl_l10n::trf!(
            "读不了实例登记（{}）：{e}；没有切换",
            "The instance registry can't be read ({}): {e}; not switched",
            registry.display()
        )
    })?;
    match scan.reserved_by(udid) {
        Some(n) => Err(ictl_l10n::trf!(
            "这台设备登记给了实例 {n}，默认实例不能控制它",
            "This device is registered to the instance {n}; the default instance can't control it"
        )),
        None => Ok(()),
    }
}

/// With an anchor, the registry and data root this process works out for itself must be its: a process whose
/// `XDG_CONFIG_HOME` or `XDG_DATA_HOME` differs would miss the registry and the shared records. `registry`: the iOS
/// registry as this process sees it ([`Config::registry`]); `root`: the data directory of the default instance as it
/// sees it. A copy of `ictl_protocol::instance::check_anchor` that takes the anchor, as the iOS daemon checks it
fn check_anchor(anchor: Option<&Anchor>, registry: &Path, root: &Path) -> Result<(), String> {
    if let Some(a) = anchor {
        if !same_dir(&a.registry, registry) {
            return Err(ictl_l10n::trf!(
                "实例登记在 {}，这个进程的设置目录却是 {}（XDG_CONFIG_HOME 不同）：有命名实例时所有进程要用同一个设置目录",
                "The instances are registered in {}, but this process's settings directory is {} (another XDG_CONFIG_HOME): with named instances every process must use the same settings directory",
                a.registry.display(),
                registry.display()
            ));
        }
        if !same_dir(&a.root, root) {
            return Err(ictl_l10n::trf!(
                "实例共用的数据目录是 {}，这个进程的却是 {}（XDG_DATA_HOME 或 ICTL_DATA_DIR 不同）：有命名实例时不支持别的数据目录",
                "The instances share the data directory {}, but this process's is {} (another XDG_DATA_HOME or ICTL_DATA_DIR): with named instances no other data directory is supported",
                a.root.display(),
                root.display()
            ));
        }
    }
    Ok(())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canon(a) == canon(b)
}

/// Before a daemon starts: the registry and data root are the ones every instance uses (`check_anchor`, the anchor
/// is [`Config::anchor`]); a named instance has its device and id, and its data directory where the data root is
/// worked out from (`<data root>/instances-android/<name>`)
pub fn check_instance(cfg: &Config) -> anyhow::Result<()> {
    check_anchor(cfg.anchor.as_ref(), &cfg.registry, &cfg.root).map_err(anyhow::Error::msg)?;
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
    let at_home = cfg.data_dir.file_name().is_some_and(|f| f == name.as_str())
        && cfg.data_dir.parent().and_then(Path::file_name).is_some_and(|f| f == platform::ANDROID_REGISTRY);
    if cfg.anchor.is_none() && !at_home {
        anyhow::bail!(
            "{}",
            ictl_l10n::trf!(
                "实例 {} 的数据目录 {} 不在 <数据根>/instances-android/{} 下，找不到共用的数据根",
                "The instance {}'s data directory {} isn't <data root>/instances-android/{}: the shared data root can't be found",
                name,
                cfg.data_dir.display(),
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

    use ictl_protocol::instance::{Anchor, Managed, Registered};

    use super::*;

    fn config(root: &Path) -> Config {
        Config {
            data_dir: root.join("data"),
            root: root.join("data"),
            instance: None,
            instance_id: instance::DEFAULT_ID.into(),
            registry: root.join("instances"),
            anchor: None,
            socket: root.join("ctl.sock"),
            device: None,
            agent_apks: (root.join("server.apk"), root.join("test.apk")),
            agent_source: crate::config::ApkSource::DataDir,
            offline_alert: Duration::ZERO,
            wifi_handoff: Duration::ZERO,
            notify: ictl_notify::NotifyConfig::default(),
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
        cfg.data_dir = root.join("data/instances-android").join(name);
        cfg.device = Some("emulator:Pixel_9a_automation".into());
        cfg
    }

    /// An anchor that names the registry and data root `cfg` has: nothing to refuse
    fn anchor_of(cfg: &Config) -> Anchor {
        Anchor { registry: cfg.registry.clone(), root: cfg.root.clone() }
    }

    fn refusal(cfg: &Config) -> String {
        ictl_l10n::with_lang(ictl_l10n::Lang::En, || check_instance(cfg)).unwrap_err().to_string()
    }

    #[test]
    fn the_daemon_reports_the_android_registry() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = config(tmp.path());
        let reported = crate::Daemon::new(cfg.clone()).identity().registry;
        assert_eq!(reported, tmp.path().join("instances-android"));
        assert_eq!(reported.file_name().unwrap(), ictl_protocol::platform::ANDROID_REGISTRY);
        assert_eq!(android_registry_dir(&cfg), reported);
    }

    #[test]
    fn named_instance_refused_when_this_process_has_another_registry() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = named(tmp.path(), "a");
        cfg.anchor = Some(Anchor { registry: tmp.path().join("elsewhere/instances"), ..anchor_of(&cfg) });
        assert_eq!(
            refusal(&cfg),
            format!(
                "The instances are registered in {}, but this process's settings directory is {} (another \
                 XDG_CONFIG_HOME): with named instances every process must use the same settings directory",
                tmp.path().join("elsewhere/instances").display(),
                cfg.registry.display()
            )
        );
        cfg.anchor = Some(anchor_of(&cfg));
        check_instance(&cfg).unwrap();
    }

    #[test]
    fn named_instance_refused_when_this_process_has_another_data_root() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = named(tmp.path(), "a");
        cfg.anchor = Some(Anchor { root: tmp.path().join("elsewhere"), ..anchor_of(&cfg) });
        assert_eq!(
            refusal(&cfg),
            format!(
                "The instances share the data directory {}, but this process's is {} (another XDG_DATA_HOME or \
                 ICTL_DATA_DIR): with named instances no other data directory is supported",
                tmp.path().join("elsewhere").display(),
                cfg.root.display()
            )
        );
    }

    #[test]
    fn default_instance_checks_the_anchor_too() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = config(tmp.path());
        check_instance(&cfg).unwrap();
        cfg.anchor = Some(anchor_of(&cfg));
        check_instance(&cfg).unwrap();
        cfg.anchor = Some(Anchor { registry: tmp.path().join("elsewhere/instances"), ..anchor_of(&cfg) });
        assert!(refusal(&cfg).starts_with("The instances are registered in "), "{}", refusal(&cfg));
        cfg.anchor = Some(Anchor { root: tmp.path().join("elsewhere"), ..anchor_of(&cfg) });
        assert!(refusal(&cfg).starts_with("The instances share the data directory "), "{}", refusal(&cfg));
    }

    #[test]
    fn the_anchor_is_checked_before_the_device_and_id() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = named(tmp.path(), "a");
        cfg.device = None;
        cfg.anchor = Some(Anchor { root: tmp.path().join("elsewhere"), ..anchor_of(&cfg) });
        assert!(refusal(&cfg).starts_with("The instances share the data directory "), "{}", refusal(&cfg));
    }

    #[test]
    fn named_instance_without_anchor_must_be_at_home() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = named(tmp.path(), "a");
        assert!(cfg.anchor.is_none());
        check_instance(&cfg).unwrap();
        // the iOS layout isn't an Android instance's home
        let mut ios_home = cfg.clone();
        ios_home.data_dir = cfg.root.join("instances").join("a");
        let text = format!(
            "The instance a's data directory {} isn't <data root>/instances-android/a: the shared data root can't be \
             found",
            ios_home.data_dir.display()
        );
        assert_eq!(refusal(&ios_home), text);
        let mut other_name = cfg.clone();
        other_name.data_dir = cfg.root.join("instances-android").join("b");
        assert!(refusal(&other_name).contains("isn't <data root>/instances-android/a"));
        // with an anchor the data root is known, wherever the data directory is
        ios_home.anchor = Some(anchor_of(&ios_home));
        check_instance(&ios_home).unwrap();
    }

    #[test]
    fn unreadable_anchor_refuses_to_start() {
        let tmp = tempfile::tempdir().unwrap();
        let broken = std::io::Error::other("not an anchor");
        let e = Config::from_env_with(tmp.path(), Err(broken)).unwrap_err();
        assert_eq!(e.to_string(), "not an anchor");
        let ok = Config::from_env_with(tmp.path(), Ok(None)).unwrap();
        assert!(ok.anchor.is_none());
    }

    #[test]
    fn default_instance_leaves_a_device_reserved_by_a_named_android_instance() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = config(tmp.path());
        let android = android_registry_dir(&cfg);
        std::fs::create_dir_all(&android).unwrap();
        register(&android, "x", "id-x", &tmp.path().join("x"));
        let scan = instance::scan(&android).unwrap();
        assert_eq!(scan.reserved_by("emulator:Pixel_9a_automation"), Some("x"));
        assert!(restricted(&cfg));
        // a reservation not yet registered (`instance add` under way) counts as well
        let mut pending = cfg.clone();
        pending.registry = tmp.path().join("other/instances");
        assert!(!restricted(&pending), "no named instance there");
        let p = instance::Pending { name: "y".into(), udid: "0A1B2C3D4E5F".into(), port: 8802, started: 0 };
        std::fs::create_dir_all(android_registry_dir(&pending)).unwrap();
        instance::write_file(
            &android_registry_dir(&pending),
            "y.pending",
            serde_json::to_string(&p).unwrap().as_bytes(),
        )
        .unwrap();
        assert!(restricted(&pending));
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
