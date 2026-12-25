//! Listing the devices and selecting one, against a fake adb server ([`crate::fake_adb`]): never the host's

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ictl_android::identity::DeviceId;
use ictl_protocol::{Data, DeviceState, ListedDevice, Request, Response, instance};

use crate::core::{CallCtx, Daemon};
use crate::dispatch::tests::{device, error, rig, text};
use crate::fake_adb::{FakeAdb, FakeEndpoint};
use crate::lease::{self, Claim, Holder, Lease};
use crate::state::Saved;
use crate::{Config, registry};

const A: &str = "A (sdk_gphone64_arm64 Android 16, emulator:A)";
const B: &str = "B (sdk_gphone64_arm64 Android 16, emulator:B)";

fn config(root: &Path, adb: ictl_android::adb::Adb) -> Config {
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
        adb,
    }
}

fn emulator(serial: &str, avd: &str, transport: u64) -> FakeEndpoint {
    FakeEndpoint::device(serial, transport)
        .prop("ro.boot.qemu.avd_name", avd)
        .prop("ro.product.model", "sdk_gphone64_arm64")
        .prop("ro.build.version.release", "16")
}

fn id(text: &str) -> DeviceId {
    DeviceId::parse(text).unwrap()
}

/// A fake adb server listing `avds` (emulators), and a daemon of `cfg` after one round: the first one controlled
struct Setup {
    tmp: tempfile::TempDir,
    adb: FakeAdb,
    d: Arc<Daemon>,
}

async fn setup_with(avds: &[&str], edit: impl FnOnce(&mut Config)) -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let endpoints =
        avds.iter().enumerate().map(|(i, avd)| emulator(&format!("emulator-{}", 5554 + 2 * i), avd, i as u64 + 1));
    let adb = FakeAdb::start(endpoints.collect()).await;
    let mut cfg = config(tmp.path(), adb.adb());
    edit(&mut cfg);
    let d = Daemon::new(cfg);
    assert!(d.clone().tick().await, "the round ran");
    Setup { tmp, adb, d }
}

async fn setup(avds: &[&str]) -> Setup {
    setup_with(avds, |_| {}).await
}

impl Setup {
    async fn call(&self, req: Request) -> Response {
        ictl_l10n::scope(ictl_l10n::Lang::En, self.d.handle(req, Instant::now(), CallCtx::default())).await
    }

    async fn select(&self, device: &str) -> Response {
        self.call(Request::SelectDevice { device: device.into(), source: Some("cli".into()) }).await
    }

    async fn list(&self, links: bool) -> (String, Option<Data>) {
        match self.call(Request::ListDevices { links }).await {
            Response::Text { text, data, .. } => (text, data),
            other => panic!("{other:?}"),
        }
    }

    fn saved(&self) -> Option<String> {
        Saved::load_checked(&self.d.cfg.state_file()).unwrap().selected
    }

    async fn controlled(&self) -> Option<String> {
        self.d.inner.lock().await.current.as_ref().map(|c| c.id.to_string())
    }

    /// The lease of `avd`, taken by the instance `by`
    fn hold(&self, avd: &str, by: &str) -> Lease {
        match lease::try_claim(&self.d.cfg.devices_dir(), &id(&format!("emulator:{avd}")), &Holder::instance(by)) {
            Ok(Claim::Got(l)) => l,
            other => panic!("{other:?}"),
        }
    }

    fn holder(&self, avd: &str) -> Option<String> {
        let h = lease::holder(&self.d.cfg.devices_dir(), &id(&format!("emulator:{avd}")))?;
        h.instance_name().map(str::to_owned)
    }

    async fn finish(self) {
        drop(self.d);
        self.adb.finish().await;
        drop(self.tmp);
    }
}

#[tokio::test]
async fn list_marks_controlled() {
    let s = setup(&["A", "B", "C"]).await;
    let other = s.hold("B", "x");
    let (text, data) = s.list(false).await;
    assert_eq!(
        text,
        format!(
            "3 connected, automatic (switches only when the controlled one disconnects):\n\
             → controlled {A}\n  \
             {B} (controlled by the instance x)\n  \
             C (sdk_gphone64_arm64 Android 16, emulator:C)\n\
             Switch: iphone-control select or the iphone_select_device tool (UDID or device name), auto to go back to \
             automatic\n\
             auto-unlock: save a PIN with iphone-control passcode set; if a failure turned it off, \
             run iphone-control unlock-reset"
        )
    );
    assert_eq!(data, None, "the data only when the links are asked for");
    // with the links: how each is reached, and the same as data
    let (text, data) = s.list(true).await;
    assert!(text.lines().any(|l| l == format!("→ controlled {A} · emulator")), "{text}");
    let listed =
        |avd: &str| ListedDevice { udid: format!("emulator:{avd}"), name: avd.into(), links: vec!["emulator".into()] };
    assert_eq!(data, Some(Data::Devices { devices: vec![listed("A"), listed("B"), listed("C")] }));
    // every other one someone else's: nothing to switch to
    let _c = s.hold("C", "y");
    let (text, _) = s.list(false).await;
    assert!(!text.contains("Switch:"), "{text}");
    drop(other);
    s.finish().await;
}

#[tokio::test]
async fn list_says_the_selection_or_the_pin() {
    let s = setup(&[]).await;
    assert_eq!(s.list(false).await.0, "No device connected");
    s.finish().await;
    let s = setup_with(&["A"], |c| c.device = Some("emulator:A".into())).await;
    assert_eq!(
        s.list(false).await.0,
        format!(
            "1 connected, IPHONE_UDID pins emulator:A:\n→ controlled {A}\nauto-unlock: save a PIN with iphone-control passcode set; \
             if a failure turned it off, run iphone-control unlock-reset"
        )
    );
    s.finish().await;
    let s = setup_with(&[], |c| c.device = Some("emulator:A".into())).await;
    assert_eq!(s.list(false).await.0, "No device connected (selected: emulator:A)");
    s.finish().await;
}

#[tokio::test]
async fn select_switches_claiming_the_new_lease_first() {
    let s = setup(&["A", "B"]).await;
    assert_eq!(s.controlled().await.as_deref(), Some("emulator:A"));
    // by its name, in any case, or a part of it
    assert_eq!(
        text(s.select("b").await),
        format!(
            "Switched to {B}; it stays selected from now on. State: Starting the UiAutomator2 agent; the agent takes \
             5-30 seconds, check readiness with iphone-control status or iphone_status first"
        )
    );
    assert_eq!(s.controlled().await.as_deref(), Some("emulator:B"));
    assert_eq!(s.saved().as_deref(), Some("emulator:B"));
    assert_eq!(s.holder("B").as_deref(), Some("default"));
    assert_eq!(s.holder("A"), None, "the old lease let go of");
    let snap = s.d.snapshot();
    assert_eq!(snap.pinned.as_deref(), Some("emulator:B"));
    assert_eq!(snap.device.map(|d| d.udid).as_deref(), Some("emulator:B"));
    // the next round keeps it
    assert!(s.d.clone().tick().await);
    assert_eq!(s.controlled().await.as_deref(), Some("emulator:B"));
    s.finish().await;
}

#[tokio::test]
async fn select_same_device_says_already() {
    let s = setup(&["A", "B"]).await;
    assert_eq!(text(s.select("emulator:A").await), format!("Already controlling {A}; it stays selected from now on"));
    assert_eq!(s.saved().as_deref(), Some("emulator:A"));
    s.finish().await;
}

#[tokio::test]
async fn select_held_elsewhere_keeps_the_old_device() {
    let s = setup(&["A", "B"]).await;
    let other = s.hold("B", "x");
    assert_eq!(
        error(s.select("emulator:B").await).0,
        format!("{B} is controlled by the instance x; can't switch to it")
    );
    assert_eq!(s.controlled().await.as_deref(), Some("emulator:A"));
    assert_eq!(s.holder("A").as_deref(), Some("default"), "the old lease kept");
    assert_eq!(s.saved(), None, "nothing written");
    drop(other);
    s.finish().await;
}

#[tokio::test]
async fn select_offline_preselects() {
    let s = setup(&["A"]).await;
    assert_eq!(
        text(s.select("emulator:Pixel_9a").await),
        "Selected emulator:Pixel_9a (currently offline); it stays selected from now on. It will take over \
         automatically once online; check readiness with iphone-control status or iphone_status"
    );
    assert_eq!(s.saved().as_deref(), Some("emulator:Pixel_9a"));
    assert_eq!(s.controlled().await, None, "A is no longer controlled");
    assert_eq!(s.holder("Pixel_9a").as_deref(), Some("default"), "its lease is this instance's");
    assert_eq!(s.holder("A"), None);
    assert_eq!(s.d.snapshot().state, DeviceState::Absent);
    // again: nothing changes
    assert_eq!(
        text(s.select("emulator:Pixel_9a").await),
        "Already selected emulator:Pixel_9a (currently offline); it stays selected from now on and will take over \
         once online"
    );
    // a round keeps waiting for it, A not taken in its place
    assert!(s.d.clone().tick().await);
    assert_eq!(s.controlled().await, None);
    // a phone's serial too; a name is looked for among the devices connected alone
    assert!(text(s.select("0A1B2C3D4E5F").await).starts_with("Selected 0A1B2C3D4E5F (currently offline)"));
    let (message, failure) = error(s.select("pixel").await);
    assert_eq!(message, format!("“pixel” is not connected; connected are {A}"));
    assert_eq!(failure, None);
    assert_eq!(s.saved().as_deref(), Some("0A1B2C3D4E5F"));
    // an adb serial is never a device's id
    assert!(error(s.select("emulator-5556").await).0.starts_with("“emulator-5556” is not connected"));
    s.finish().await;
}

#[tokio::test]
async fn select_pinned_refused_with_ios_wording() {
    let s = setup_with(&["A", "B"], |c| c.device = Some("emulator:A".into())).await;
    assert_eq!(
        error(s.select("emulator:B").await).0,
        "IPHONE_UDID pins emulator:A; to switch devices, change IPHONE_UDID in ~/.config/iphone-control/env and \
         restart the daemon"
    );
    assert_eq!(
        error(s.select("auto").await).0,
        "IPHONE_UDID pins emulator:A; to go back to automatic, remove it from ~/.config/iphone-control/env and \
         restart the daemon"
    );
    // the one pinned: nothing to write
    assert_eq!(text(s.select("A").await), format!("Already controlling {A}; it stays selected from now on"));
    assert_eq!(s.saved(), None);
    s.finish().await;
    let s = setup_with(&["A", "B"], |c| {
        c.device = Some("emulator:A".into());
        c.instance = Some("x".into());
    })
    .await;
    assert_eq!(
        error(s.select("B").await).0,
        "The instance x is registered for emulator:A and doesn't switch devices; control another one from the \
         default instance or another named instance (iphone-control instance add)"
    );
    s.finish().await;
}

/// A pinned daemon whose device went away keeps its lease; selecting that device is already done, whatever is saved
/// (nothing is: a pin isn't written), not a switch that finds its own lease taken
#[tokio::test]
async fn pinned_reselects_its_own_offline_device() {
    let s = setup_with(&["A"], |c| c.device = Some("emulator:A".into())).await;
    assert_eq!(s.controlled().await.as_deref(), Some("emulator:A"));
    s.adb.set(vec![]);
    assert!(s.d.clone().tick().await);
    assert_eq!(s.controlled().await, None);
    assert_eq!(s.holder("A").as_deref(), Some("default"), "its lease kept while it is away");
    let t0 = Instant::now();
    assert_eq!(
        text(s.select("emulator:A").await),
        "Already selected emulator:A (currently offline); it stays selected from now on and will take over once online"
    );
    assert!(t0.elapsed() < Duration::from_secs(1), "no wait for its own lease: {:?}", t0.elapsed());
    assert_eq!(s.holder("A").as_deref(), Some("default"));
    assert_eq!(s.saved(), None, "a pin isn't written");
    s.finish().await;
}

#[tokio::test]
async fn select_auto_goes_back_unless_restricted() {
    let s = setup(&["A", "B"]).await;
    text(s.select("B").await);
    assert_eq!(
        text(s.select("auto").await),
        format!("Back to automatic; controlling {B}, switches to another connected device when it disconnects")
    );
    assert_eq!(s.saved(), None);
    assert_eq!(s.d.snapshot().pinned, None);
    // a named Android instance beside it: the default one doesn't choose by itself
    let android = registry::android_registry_dir(&s.d.cfg);
    std::fs::create_dir_all(&android).unwrap();
    let named = instance::Registered {
        name: "x".into(),
        managed: instance::Managed {
            socket: s.tmp.path().join("x.sock"),
            data_dir: s.tmp.path().join("x"),
            udid: "emulator:Other".into(),
            port: 8801,
            id: "id-x".into(),
        },
        settings: vec![],
    };
    instance::write_file(&android, "x.env", instance::render(&named).unwrap().as_bytes()).unwrap();
    assert_eq!(
        error(s.select("auto").await).0,
        "With named instances the default instance can't choose a device by itself (it could take another \
         instance's): select one with iphone-control select <UDID>"
    );
    // a device may still be selected
    assert!(text(s.select("A").await).starts_with("Switched to "));
    s.finish().await;
}

#[tokio::test]
async fn select_names_several_devices() {
    let s = setup(&["Pixel_9a", "Pixel_9a_api35"]).await;
    let (message, _) = error(s.select("pixel").await);
    assert_eq!(
        message,
        "“pixel” matches more than one device: Pixel_9a (sdk_gphone64_arm64 Android 16, emulator:Pixel_9a), \
         Pixel_9a_api35 (sdk_gphone64_arm64 Android 16, emulator:Pixel_9a_api35); use the UDID"
    );
    // the whole name is that one
    assert!(text(s.select("Pixel_9a").await).starts_with("Already controlling Pixel_9a "));
    s.finish().await;
}

/// A switch doesn't wait for an install on the device controlled, as the iOS daemon: refused while it runs
#[tokio::test]
async fn select_refused_while_installing() {
    let apk = tempfile::NamedTempFile::new().unwrap();
    let r = rig(device()).await;
    let held = r.d.fake_remote.gate.clone().lock_owned().await;
    let d = r.d.clone();
    let req = Request::InstallApp { path: apk.path().display().to_string() };
    let installing = tokio::spawn(async move {
        ictl_l10n::scope(ictl_l10n::Lang::En, d.handle(req, Instant::now(), CallCtx::default())).await
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while r.d.fake_remote.ops.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "the install didn't start");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    for device in ["emulator:Other", "auto"] {
        let req = Request::SelectDevice { device: device.into(), source: None };
        let (message, failure) = error(r.call(req, CallCtx::default()).await);
        assert_eq!(message, "installing an app on the current device; not switched. Switch once it is done");
        // as the iOS daemon's refusals of a switch: no input to say anything of
        assert_eq!(failure, None);
    }
    drop(held);
    text(tokio::time::timeout(Duration::from_secs(5), installing).await.unwrap().unwrap());
    // done: switched
    let req = Request::SelectDevice { device: "emulator:Other".into(), source: None };
    assert!(text(r.call(req, CallCtx::default()).await).starts_with("Selected emulator:Other (currently offline)"));
}

#[test]
fn work_under_way_is_counted_until_it_ends() {
    let apart = Arc::new(super::Apart::default());
    let en = |a: &super::Apart| ictl_l10n::with_lang(ictl_l10n::Lang::En, || a.under_way());
    assert_eq!(en(&apart), None);
    let install = apart.start(true);
    let uninstall = apart.start(false);
    assert_eq!(en(&apart).as_deref(), Some("installing an app, uninstalling an app"));
    drop(install);
    assert_eq!(en(&apart).as_deref(), Some("uninstalling an app"));
    drop(uninstall);
    assert_eq!(en(&apart), None);
}
