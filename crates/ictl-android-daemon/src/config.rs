//! What the daemon is started with: its directories and socket, the device it is pinned to, the agent's APKs and the
//! adb server it talks to.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ictl_protocol::instance::Anchor;
use ictl_protocol::{env, instance, maintenance};

/// Upper bound for `OFFLINE_ALERT_MIN` (minutes), as the iOS daemon has it
const MAX_OFFLINE_ALERT_MIN: u64 = 60 * 24 * 365;
/// Upper bound for `ICTL_WIFI_HANDOFF_SECS`, as the iOS daemon has it
const MAX_WIFI_HANDOFF_SECS: u64 = 86_400 * 365;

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
    /// The agent's server APK and test APK, as [`find_agent_apks`] chooses them: the variables `U2_SERVER_APK` and
    /// `U2_TEST_APK` when either is set, else the pair in the data directory ([`data_agent_apks`]) when both files
    /// match their hashes, else the pair the install ships ([`BUNDLED_SERVER`] beside the binary, or
    /// [`SHARE_AGENT_DIR`] in the prefix), else the data directory's paths, where `setup` downloads them
    pub agent_apks: (PathBuf, PathBuf),
    /// Which of those [`Self::agent_apks`] came from
    pub agent_source: ApkSource,
    /// How long the device may be offline before it is told (`OFFLINE_ALERT_MIN`)
    pub offline_alert: Duration,
    /// How long the default instance waits for a Wi-Fi phone that went away before it takes another device
    /// (`ICTL_WIFI_HANDOFF_SECS`, the iOS daemon's variable)
    pub wifi_handoff: Duration,
    /// Where the alerts go (Telegram, Bark, Slack), read from the same variables as the iOS daemon's
    pub notify: ictl_notify::NotifyConfig,
    /// Where the maintenance lease is taken: `None` for the host's ([`maintenance::shared`]), a directory of its own
    /// for tests ([`maintenance::shared_in`])
    pub maintenance_dir: Option<PathBuf>,
    /// The adb server
    pub adb: ictl_android::adb::Adb,
}

/// The server APK as the install ships it, beside the binary (a release archive)
pub const BUNDLED_SERVER: &str = "uiautomator2-server.apk";
/// The test APK as the install ships it, beside the binary
pub const BUNDLED_TEST: &str = "uiautomator2-server-test.apk";
/// Where a package install (`<prefix>/bin/..`) ships the pair, as `server.apk` and `test.apk`
pub const SHARE_AGENT_DIR: &str = "share/iphone-control/android-agent";

/// Where [`Config::agent_apks`] came from
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApkSource {
    /// The variables `U2_SERVER_APK` / `U2_TEST_APK`, taken as they are
    Env,
    /// The data directory's pair, both files matching their hashes
    DataDir,
    /// The pair the install ships, in this directory, both files matching their hashes
    Bundled(PathBuf),
    /// No pair matched: the paths are the data directory's, where `setup` downloads them
    Missing,
}

/// The data directory's pair: `<root>/android-agent/v<version>/server.apk` and `test.apk`
pub fn data_agent_apks(root: &Path) -> (PathBuf, PathBuf) {
    let dir = root.join("android-agent").join(format!("v{}", ictl_android::agent::AGENT_VERSION));
    (dir.join("server.apk"), dir.join("test.apk"))
}

/// This executable's real path (symlinks followed, as a Homebrew `bin/` link is), `None` when it can't be told
pub fn current_exe_resolved() -> Option<PathBuf> {
    std::env::current_exe().ok()?.canonicalize().ok()
}

/// Chooses the agent's APKs: the variables when either is set (whatever they name, the missing one taken from the
/// data directory), else the data directory's pair, else the pair beside the executable
/// (`<exe dir>/`[`BUNDLED_SERVER`] and [`BUNDLED_TEST`]), else the one in the prefix
/// (`<exe dir>/../`[`SHARE_AGENT_DIR`]`/server.apk`, `test.apk`). A pair counts when both files exist and match the
/// agent's hashes. When none does: [`ApkSource::Missing`], with the data directory's paths. This reads the files
/// (about 18 MB) to hash them, so it is for starting up, not for every request
pub fn find_agent_apks(
    root: &Path,
    server_env: Option<String>,
    test_env: Option<String>,
    exe: Option<&Path>,
) -> ((PathBuf, PathBuf), ApkSource) {
    find_agent_apks_with(
        root,
        server_env,
        test_env,
        exe,
        (ictl_android::agent::SERVER_APK_SHA256, ictl_android::agent::TEST_APK_SHA256),
    )
}

/// [`find_agent_apks`] with the hashes (server, test) as parameters, so a test need not have the real APKs
pub(crate) fn find_agent_apks_with(
    root: &Path,
    server_env: Option<String>,
    test_env: Option<String>,
    exe: Option<&Path>,
    hashes: (&str, &str),
) -> ((PathBuf, PathBuf), ApkSource) {
    let data = data_agent_apks(root);
    if server_env.is_some() || test_env.is_some() {
        let apks = (server_env.map_or(data.0.clone(), PathBuf::from), test_env.map_or(data.1.clone(), PathBuf::from));
        return (apks, ApkSource::Env);
    }
    let matches = |(server, test): &(PathBuf, PathBuf)| {
        ictl_android::agent::verify_apk(server, hashes.0).is_ok()
            && ictl_android::agent::verify_apk(test, hashes.1).is_ok()
    };
    if matches(&data) {
        return (data, ApkSource::DataDir);
    }
    if let Some(exe_dir) = exe.and_then(Path::parent) {
        let beside = (exe_dir.join(BUNDLED_SERVER), exe_dir.join(BUNDLED_TEST));
        if matches(&beside) {
            return (beside, ApkSource::Bundled(exe_dir.to_owned()));
        }
        // `<exe dir>/..` written out, so the directory `Bundled` carries has no `..` in it
        if let Some(prefix) = exe_dir.parent() {
            let share = prefix.join(SHARE_AGENT_DIR);
            let in_share = (share.join("server.apk"), share.join("test.apk"));
            if matches(&in_share) {
                return (in_share, ApkSource::Bundled(share));
            }
        }
    }
    (data, ApkSource::Missing)
}

fn offline_alert(minutes: Option<String>) -> Duration {
    let minutes = minutes.and_then(|v| v.parse().ok()).unwrap_or(10u64);
    Duration::from_secs(minutes.min(MAX_OFFLINE_ALERT_MIN).saturating_mul(60))
}

/// `ICTL_WIFI_HANDOFF_SECS` as the iOS daemon reads it: 30 s unless a number is set, capped at a year
fn wifi_handoff(secs: Option<String>) -> Duration {
    let secs = secs.and_then(|v| v.parse().ok()).unwrap_or(30u64);
    Duration::from_secs(secs.min(MAX_WIFI_HANDOFF_SECS))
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
        let (agent_apks, agent_source) = find_agent_apks(
            &layout.root,
            env::get(env::U2_SERVER_APK),
            env::get(env::U2_TEST_APK),
            current_exe_resolved().as_deref(),
        );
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
            agent_source,
            offline_alert: offline_alert(env::get(env::OFFLINE_ALERT_MIN)),
            wifi_handoff: wifi_handoff(env::get(env::WIFI_HANDOFF_SECS)),
            notify: ictl_notify::NotifyConfig::from_env(env::get),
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

    /// The phones Wi-Fi control is turned on for, one record each, shared by every instance
    pub fn wifi_dir(&self) -> PathBuf {
        self.devices_dir().join("wifi")
    }

    /// This instance's logs
    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    /// This instance's saved state (the selected device)
    pub fn state_file(&self) -> PathBuf {
        self.data_dir.join("android-state.json")
    }

    /// Whether the last run ended cleanly, and the abnormal restarts lately ([`ictl_notify::run_state::RunState`]):
    /// a name of its own, as the iOS daemon may keep its `run-state.json` in the same directory
    pub fn run_state_file(&self) -> PathBuf {
        self.data_dir.join("android-run-state.json")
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
    fn data_agent_apks_under_the_data_root() {
        let (server, test) = data_agent_apks(Path::new("/r"));
        assert_eq!(server, Path::new("/r/android-agent/v10.6.6/server.apk"));
        assert_eq!(test, Path::new("/r/android-agent/v10.6.6/test.apk"));
    }

    // what the stand-in APKs hash to (`printf server | shasum -a 256`, and the like)
    const SERVER_HASH: &str = "b3eacd33433b31b5252351032c9b3e7a2e7aa7738d5decdf0dd6c62680853c06";
    const TEST_HASH: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    const HASHES: (&str, &str) = (SERVER_HASH, TEST_HASH);

    fn write_pair(dir: &Path, server: &str, test: &str, content: (&str, &str)) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(server), content.0).unwrap();
        std::fs::write(dir.join(test), content.1).unwrap();
    }

    fn write_data_pair(root: &Path, content: (&str, &str)) {
        let (server, test) = data_agent_apks(root);
        write_pair(server.parent().unwrap(), "server.apk", "test.apk", content);
        assert!(test.exists());
    }

    #[test]
    fn env_wins_even_when_its_files_are_wrong() {
        let tmp = tempfile::tempdir().unwrap();
        // a good pair is in the data directory, and the variables still win
        write_data_pair(tmp.path(), ("server", "test"));
        let (apks, source) = find_agent_apks_with(
            tmp.path(),
            Some("/nowhere/s.apk".into()),
            Some("/nowhere/t.apk".into()),
            None,
            HASHES,
        );
        assert_eq!(source, ApkSource::Env);
        assert_eq!(apks, (PathBuf::from("/nowhere/s.apk"), PathBuf::from("/nowhere/t.apk")));
        // one variable alone is still the variables' choice, the other file is the data directory's
        let (apks, source) = find_agent_apks_with(tmp.path(), Some("/nowhere/s.apk".into()), None, None, HASHES);
        assert_eq!(source, ApkSource::Env);
        assert_eq!(apks, (PathBuf::from("/nowhere/s.apk"), data_agent_apks(tmp.path()).1));
    }

    #[test]
    fn data_dir_pair_is_used_when_both_match() {
        let tmp = tempfile::tempdir().unwrap();
        write_data_pair(tmp.path(), ("server", "test"));
        let (apks, source) = find_agent_apks_with(tmp.path(), None, None, None, HASHES);
        assert_eq!(source, ApkSource::DataDir);
        assert_eq!(apks, data_agent_apks(tmp.path()));
    }

    #[test]
    fn bundled_next_to_the_binary() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        write_pair(&bin, BUNDLED_SERVER, BUNDLED_TEST, ("server", "test"));
        let exe = bin.join("iphone-control");
        let root = tmp.path().join("root");
        let (apks, source) = find_agent_apks_with(&root, None, None, Some(&exe), HASHES);
        assert_eq!(source, ApkSource::Bundled(bin.clone()));
        assert_eq!(apks, (bin.join(BUNDLED_SERVER), bin.join(BUNDLED_TEST)));
    }

    #[test]
    fn bundled_in_share_through_a_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().canonicalize().unwrap();
        let real_bin = d.join("Cellar/x/bin");
        std::fs::create_dir_all(&real_bin).unwrap();
        std::fs::write(real_bin.join("iphone-control"), "").unwrap();
        let share = d.join("Cellar/x").join(SHARE_AGENT_DIR);
        write_pair(&share, "server.apk", "test.apk", ("server", "test"));
        std::fs::create_dir_all(d.join("bin")).unwrap();
        std::os::unix::fs::symlink(real_bin.join("iphone-control"), d.join("bin/iphone-control")).unwrap();
        let exe = d.join("bin/iphone-control").canonicalize().unwrap();
        let (apks, source) = find_agent_apks_with(&d.join("root"), None, None, Some(&exe), HASHES);
        assert_eq!(source, ApkSource::Bundled(share.clone()));
        assert_eq!(apks, (share.join("server.apk"), share.join("test.apk")));
    }

    #[test]
    fn a_pair_with_a_wrong_hash_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        let exe = bin.join("iphone-control");
        let root = tmp.path().join("root");
        write_data_pair(&root, ("wrong", "test"));
        write_pair(&bin, BUNDLED_SERVER, BUNDLED_TEST, ("server", "test"));
        let (apks, source) = find_agent_apks_with(&root, None, None, Some(&exe), HASHES);
        assert_eq!(source, ApkSource::Bundled(bin.clone()));
        assert_eq!(apks, (bin.join(BUNDLED_SERVER), bin.join(BUNDLED_TEST)));
        // every pair wrong: nothing matches, and the path is where `setup` will download to
        write_pair(&bin, BUNDLED_SERVER, BUNDLED_TEST, ("server", "wrong"));
        let (apks, source) = find_agent_apks_with(&root, None, None, Some(&exe), HASHES);
        assert_eq!(source, ApkSource::Missing);
        assert_eq!(apks, data_agent_apks(&root));
        // and with nothing at all, no binary either
        let (apks, source) = find_agent_apks_with(&tmp.path().join("empty"), None, None, None, HASHES);
        assert_eq!(source, ApkSource::Missing);
        assert_eq!(apks, data_agent_apks(&tmp.path().join("empty")));
    }

    /// What setup downloaded is used before what the install ships: a newer agent than the install's can be put there
    #[test]
    fn the_data_dir_pair_beats_the_bundled_ones() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let bin = tmp.path().join("prefix/bin");
        write_data_pair(&root, ("server", "test"));
        write_pair(&bin, BUNDLED_SERVER, BUNDLED_TEST, ("server", "test"));
        write_pair(&tmp.path().join("prefix").join(SHARE_AGENT_DIR), "server.apk", "test.apk", ("server", "test"));
        let (apks, source) = find_agent_apks_with(&root, None, None, Some(&bin.join("iphone-control")), HASHES);
        assert_eq!(source, ApkSource::DataDir);
        assert_eq!(apks, data_agent_apks(&root));
    }

    /// Both shipped pairs good: the one beside the binary (a release archive) before the one in `share/`
    #[test]
    fn beside_the_binary_beats_share() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("prefix/bin");
        let share = tmp.path().join("prefix").join(SHARE_AGENT_DIR);
        write_pair(&bin, BUNDLED_SERVER, BUNDLED_TEST, ("server", "test"));
        write_pair(&share, "server.apk", "test.apk", ("server", "test"));
        let exe = bin.join("iphone-control");
        let (apks, source) = find_agent_apks_with(&tmp.path().join("root"), None, None, Some(&exe), HASHES);
        assert_eq!(source, ApkSource::Bundled(bin.clone()));
        assert_eq!(apks, (bin.join(BUNDLED_SERVER), bin.join(BUNDLED_TEST)));
        // the one beside the binary wrong: `share/`'s
        write_pair(&bin, BUNDLED_SERVER, BUNDLED_TEST, ("server", "wrong"));
        let (apks, source) = find_agent_apks_with(&tmp.path().join("root"), None, None, Some(&exe), HASHES);
        assert_eq!(source, ApkSource::Bundled(share.clone()));
        assert_eq!(apks, (share.join("server.apk"), share.join("test.apk")));
    }

    #[test]
    fn only_one_file_of_a_pair_is_not_a_pair() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, _) = data_agent_apks(tmp.path());
        std::fs::create_dir_all(server.parent().unwrap()).unwrap();
        std::fs::write(&server, "server").unwrap();
        let (apks, source) = find_agent_apks_with(tmp.path(), None, None, None, HASHES);
        assert_eq!(source, ApkSource::Missing);
        assert_eq!(apks, data_agent_apks(tmp.path()));
        // the same beside the binary
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(BUNDLED_TEST), "test").unwrap();
        let (_, source) = find_agent_apks_with(tmp.path(), None, None, Some(&bin.join("iphone-control")), HASHES);
        assert_eq!(source, ApkSource::Missing);
    }

    /// The instance `a` of the data root `/r`
    fn instance_a() -> Config {
        Config {
            data_dir: "/r/instances/a".into(),
            root: "/r".into(),
            instance: Some("a".into()),
            instance_id: "id".into(),
            registry: "/c/instances".into(),
            anchor: None,
            socket: "/s/ctl.sock".into(),
            device: None,
            agent_apks: data_agent_apks(Path::new("/r")),
            agent_source: ApkSource::DataDir,
            offline_alert: Duration::ZERO,
            wifi_handoff: Duration::ZERO,
            notify: ictl_notify::NotifyConfig::default(),
            maintenance_dir: None,
            adb: ictl_android::adb::Adb::new(([127, 0, 0, 1], 9).into()),
        }
    }

    #[test]
    fn devices_and_state_beside_the_ios_ones() {
        let cfg = instance_a();
        assert_eq!(cfg.devices_dir(), Path::new("/r/android-devices"));
        assert_eq!(cfg.state_file(), Path::new("/r/instances/a/android-state.json"));
        assert_eq!(cfg.instance_name(), "a");
    }

    /// Not the iOS daemon's: both may run for the same data directory, and each tells its own restarts
    #[test]
    fn android_run_state_is_its_own_file() {
        let cfg = instance_a();
        assert_eq!(cfg.run_state_file(), Path::new("/r/instances/a/android-run-state.json"));
        assert_ne!(cfg.run_state_file(), cfg.data_dir.join("run-state.json"));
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
            agent_apks: data_agent_apks(&root),
            agent_source: ApkSource::DataDir,
            offline_alert: Duration::ZERO,
            wifi_handoff: Duration::ZERO,
            notify: ictl_notify::NotifyConfig::default(),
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

    #[test]
    fn wifi_handoff_defaults_to_thirty_seconds_as_on_ios() {
        assert_eq!(wifi_handoff(None), Duration::from_secs(30));
        assert_eq!(wifi_handoff(Some("x".into())), Duration::from_secs(30));
        assert_eq!(wifi_handoff(Some("0".into())), Duration::ZERO);
        assert_eq!(wifi_handoff(Some("5".into())), Duration::from_secs(5));
        assert_eq!(wifi_handoff(Some(u64::MAX.to_string())), Duration::from_secs(MAX_WIFI_HANDOFF_SECS));
    }
}
