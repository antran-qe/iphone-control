//! What the daemon is started with: its directories and socket, the device it is pinned to, the agent's APKs and the
//! adb server it talks to.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ictl_protocol::instance::Anchor;
use ictl_protocol::{env, instance, maintenance};

/// Upper bound for `OFFLINE_ALERT_MIN` (minutes), as the iOS daemon has it
const MAX_OFFLINE_ALERT_MIN: u64 = 60 * 24 * 365;

#[derive(Debug, Clone)]
pub struct Config {
    /// This instance's own data directory (state, logs)
    pub data_dir: PathBuf,
    /// What every instance on this host shares (device leases, the agent's APKs): the default instance's data
    /// directory ([`instance`]). The same as [`Self::data_dir`] for the default instance
    pub root: PathBuf,
    /// The named instance this is, `None` for the default one
    pub instance: Option<String>,
    /// This instance's id ([`instance::DEFAULT_ID`] for the default one)
    pub instance_id: String,
    /// The iOS instance registry as this process works it out (its own settings directory), as the iOS daemon reads
    /// it: the Android registry is beside it ([`crate::registry::android_registry_dir`])
    pub registry: PathBuf,
    /// The host's instance anchor, read once at start (`None`: no instance was ever added). Unit tests give it
    /// themselves and never read the host's
    pub anchor: Option<Anchor>,
    /// The control socket
    pub socket: PathBuf,
    /// The device this daemon is pinned to (`IPHONE_UDID`): a device id string, `None` to pick one
    pub device: Option<String>,
    /// The agent's server APK and test APK
    pub agent_apks: (PathBuf, PathBuf),
    /// How long the device may be offline before it is told (`OFFLINE_ALERT_MIN`)
    pub offline_alert: Duration,
    /// Where the maintenance lease is taken: `None` for the host's ([`maintenance::shared`]), a directory of its own
    /// for tests ([`maintenance::shared_in`])
    pub maintenance_dir: Option<PathBuf>,
    /// The adb server
    pub adb: ictl_android::adb::Adb,
}

/// The agent's APKs: the variables when set, else `<root>/android-agent/v<version>/server.apk` and `test.apk`
fn agent_apks(root: &Path, server: Option<String>, test: Option<String>) -> (PathBuf, PathBuf) {
    let dir = root.join("android-agent").join(format!("v{}", ictl_android::agent::AGENT_VERSION));
    (
        server.map_or_else(|| dir.join("server.apk"), PathBuf::from),
        test.map_or_else(|| dir.join("test.apk"), PathBuf::from),
    )
}

fn offline_alert(minutes: Option<String>) -> Duration {
    let minutes = minutes.and_then(|v| v.parse().ok()).unwrap_or(10u64);
    Duration::from_secs(minutes.min(MAX_OFFLINE_ALERT_MIN).saturating_mul(60))
}

impl Config {
    /// From the environment and the host's instance anchor, like the iOS daemon (`ictl-daemon`'s `Config::from_env`).
    /// The socket is a placeholder: the command line gives the real one. An anchor that can't be read is an error (the
    /// registry it names could be another one), not taken for none
    pub fn from_env(data_dir: &Path) -> std::io::Result<Self> {
        Self::from_env_with(data_dir, instance::anchor())
    }

    /// [`Self::from_env`] with the anchor as read (or not): tests give it, so they never read the host's
    pub fn from_env_with(data_dir: &Path, anchor: std::io::Result<Option<Anchor>>) -> std::io::Result<Self> {
        let anchor = anchor?;
        // this process's own registry, not the anchor's: [`registry::check_instance`] compares the two, so a process
        // with another `XDG_CONFIG_HOME` doesn't start (the layout would take the anchor's for its own)
        let own_registry = instance::config_dir().join("instances");
        let layout = instance::resolve_layout_with_anchor(data_dir, anchor.as_ref(), own_registry.clone());
        let agent_apks = agent_apks(&layout.root, env::get(env::U2_SERVER_APK), env::get(env::U2_TEST_APK));
        Ok(Self {
            data_dir: data_dir.to_owned(),
            root: layout.root,
            instance: layout.instance,
            instance_id: layout.instance_id,
            registry: own_registry,
            anchor,
            socket: ictl_protocol::default_socket(),
            device: env::get(env::UDID),
            agent_apks,
            offline_alert: offline_alert(env::get(env::OFFLINE_ALERT_MIN)),
            maintenance_dir: None,
            adb: ictl_android::adb::Adb::default(),
        })
    }

    /// The instance's name as shown: `default` for the default one
    pub fn instance_name(&self) -> &str {
        self.instance.as_deref().unwrap_or(instance::DEFAULT)
    }

    /// The Android device leases, shared by every instance
    pub fn devices_dir(&self) -> PathBuf {
        self.root.join("android-devices")
    }

    /// This instance's logs
    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    /// This instance's saved state (the selected device)
    pub fn state_file(&self) -> PathBuf {
        self.data_dir.join("android-state.json")
    }

    /// Written by an update while it prepares (the iOS daemon's `Config::update_intent`): no new task is opened
    pub fn update_intent(&self) -> PathBuf {
        self.root.join("update-intent")
    }

    /// Makes the directories the daemon writes in (the data root and this instance's data directory, its logs, the
    /// device leases), every missing one kept in its parent ([`ictl_fs::create_tree`]), all private (0700). Before
    /// anything is written there, like the iOS daemon's `Config::prepare_dirs`
    pub fn prepare_dirs(&self) -> std::io::Result<()> {
        ictl_fs::create_tree(&self.root, &["android-devices"])?;
        ictl_fs::create_tree(&self.data_dir, &["logs"])?;
        for dir in [&self.root, &self.data_dir, &self.logs_dir(), &self.devices_dir()] {
            ictl_fs::ensure_private_dir(dir)?;
        }
        Ok(())
    }

    /// A shared maintenance lease: in [`Self::maintenance_dir`] when there is one, else the host's
    pub(crate) fn maintenance_shared(&self) -> std::io::Result<ictl_fs::FileLock> {
        match &self.maintenance_dir {
            Some(dir) => maintenance::shared_in(dir),
            None => maintenance::shared(),
        }
    }

    /// Whether an update holds the maintenance lease now ([`maintenance::active`], in [`Self::maintenance_dir`])
    pub(crate) fn maintenance_active(&self) -> Option<bool> {
        match self.maintenance_shared() {
            Ok(_) => Some(false),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Some(true),
            Err(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_apks_default_under_the_data_root() {
        let (server, test) = agent_apks(Path::new("/r"), None, None);
        assert_eq!(server, Path::new("/r/android-agent/v10.6.6/server.apk"));
        assert_eq!(test, Path::new("/r/android-agent/v10.6.6/test.apk"));
        let (server, test) = agent_apks(Path::new("/r"), Some("/s.apk".into()), Some("/t.apk".into()));
        assert_eq!((server.as_path(), test.as_path()), (Path::new("/s.apk"), Path::new("/t.apk")));
    }

    #[test]
    fn devices_and_state_beside_the_ios_ones() {
        let cfg = Config {
            data_dir: "/r/instances/a".into(),
            root: "/r".into(),
            instance: Some("a".into()),
            instance_id: "id".into(),
            registry: "/c/instances".into(),
            anchor: None,
            socket: "/s/ctl.sock".into(),
            device: None,
            agent_apks: agent_apks(Path::new("/r"), None, None),
            offline_alert: Duration::ZERO,
            maintenance_dir: None,
            adb: ictl_android::adb::Adb::new(([127, 0, 0, 1], 9).into()),
        };
        assert_eq!(cfg.devices_dir(), Path::new("/r/android-devices"));
        assert_eq!(cfg.state_file(), Path::new("/r/instances/a/android-state.json"));
        assert_eq!(cfg.instance_name(), "a");
    }

    #[test]
    fn prepare_dirs_makes_private_directories_from_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("a/b/root");
        let cfg = Config {
            data_dir: root.join("instances/x"),
            root: root.clone(),
            instance: Some("x".into()),
            instance_id: "id".into(),
            registry: tmp.path().join("instances"),
            anchor: None,
            socket: tmp.path().join("ctl.sock"),
            device: None,
            agent_apks: agent_apks(&root, None, None),
            offline_alert: Duration::ZERO,
            maintenance_dir: None,
            adb: ictl_android::adb::Adb::new(([127, 0, 0, 1], 9).into()),
        };
        cfg.prepare_dirs().unwrap();
        cfg.prepare_dirs().unwrap();
        for dir in [&cfg.root, &cfg.data_dir, &cfg.logs_dir(), &cfg.devices_dir()] {
            let mode = std::fs::metadata(dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "{dir:?}: {mode:o}");
        }
    }

    #[test]
    fn offline_alert_defaults_to_ten_minutes() {
        assert_eq!(offline_alert(None), Duration::from_secs(600));
        assert_eq!(offline_alert(Some("x".into())), Duration::from_secs(600));
        assert_eq!(offline_alert(Some("0".into())), Duration::ZERO);
        assert_eq!(offline_alert(Some(u64::MAX.to_string())), Duration::from_secs(MAX_OFFLINE_ALERT_MIN * 60));
    }
}
