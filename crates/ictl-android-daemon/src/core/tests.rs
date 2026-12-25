//! The supervision round against a fake adb server ([`crate::fake_adb`]): never the host's adb server.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ictl_android::adb::AdbTarget;
use ictl_android::identity::DeviceId;
use ictl_protocol::{Data, DeviceState, Link, Request, Response, StatusData, instance};

use super::*;
use crate::dev::Dev;
use crate::fake_adb::{FakeAdb, FakeEndpoint};
use crate::notify::{AgentWatch, Event};
use crate::wifi::records::{WifiRecord, WifiRecords};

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

fn phone_on_wifi(serial: &str, address: &str, transport: u64) -> FakeEndpoint {
    FakeEndpoint::device(address, transport)
        .prop("ro.serialno", serial)
        .prop("ro.product.model", "Pixel 8a")
        .prop("ro.build.version.release", "16")
}

const PHONE: &str = "0A1B2C3D4E5F";
const WIFI: &str = "192.0.2.10:5555";

fn phone_on_usb(transport: u64) -> FakeEndpoint {
    FakeEndpoint::device(PHONE, transport)
        .on_usb()
        .prop("ro.serialno", PHONE)
        .prop("ro.product.model", "Pixel 8a")
        .prop("ro.build.version.release", "16")
}

/// Wi-Fi control turned on for [`PHONE`] at [`WIFI`], as `wifi on` records it
fn turned_on(cfg: &Config) {
    let record = WifiRecord { id: PHONE.into(), address: WIFI.into(), enabled_at: 1_800_000_000 };
    WifiRecords::new(cfg.wifi_dir()).save(&record).unwrap();
}

fn on(serial: &str, transport: u64) -> AdbTarget {
    AdbTarget::Transport { id: transport, serial: serial.into() }
}

fn id(text: &str) -> DeviceId {
    DeviceId::parse(text).unwrap()
}

async fn round(d: &Arc<Daemon>) {
    assert!(d.clone().tick().await, "the round ran");
}

/// Who holds the lease of `id`, as its hint says; `None` when no one does (the lease is then taken and let go of)
fn holder(cfg: &Config, id: &DeviceId) -> Option<Holder> {
    match lease::try_claim(&cfg.devices_dir(), id, &Holder::instance("probe")).unwrap() {
        Claim::Got(_) => None,
        Claim::Held(h) => Some(h.expect("a hint")),
    }
}

fn en<T>(f: impl FnOnce() -> T) -> T {
    ictl_l10n::with_lang(ictl_l10n::Lang::En, f)
}

#[tokio::test]
async fn the_device_found_is_controlled_and_published() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let d = Daemon::new(config(tmp.path(), adb.adb()));
    round(&d).await;

    let s = d.snapshot();
    assert_eq!(s.state, DeviceState::WdaStarting { last_error: None });
    assert_eq!(s.state_reason, None);
    let device = s.device.expect("controlled");
    assert_eq!(en(|| devices::device_label(&device)), "Pixel_9a (sdk_gphone64_arm64 Android 16, emulator:Pixel_9a)");
    assert_eq!(s.devices, [device]);
    assert_eq!(s.link, None, "an emulator is no USB or Wi-Fi link");
    assert!(s.links.is_empty());
    {
        let g = d.inner.lock().await;
        let current = g.current.as_ref().unwrap();
        assert_eq!((current.id.to_string().as_str(), current.serial.as_str()), ("emulator:Pixel_9a", "emulator-5554"));
        assert_eq!(current.props["ro.build.version.release"], "16");
    }
    let h = holder(&d.cfg, &id("emulator:Pixel_9a")).expect("its lease held");
    assert_eq!(
        (h.by.as_str(), h.name.as_str(), h.model.as_str(), h.android.as_str()),
        ("instance:default", "Pixel_9a", "sdk_gphone64_arm64", "16")
    );
    // the next round keeps it, the properties not read again
    round(&d).await;
    assert_eq!(adb.props_reads(), 1);
    assert_eq!(d.snapshot().state, DeviceState::WdaStarting { last_error: None });
    drop(d);
    adb.finish().await;
}

#[tokio::test]
async fn a_phone_on_wifi_is_published_with_its_link() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![phone_on_wifi("0A1B2C3D4E5F", "192.0.2.10:5555", 1)]).await;
    let cfg = config(tmp.path(), adb.adb());
    turned_on(&cfg);
    let d = Daemon::new(cfg);
    round(&d).await;
    let s = d.snapshot();
    assert_eq!(s.device.unwrap().udid, "0A1B2C3D4E5F");
    assert_eq!(s.link, Some(Link::Wifi));
    assert_eq!(s.links.get("0A1B2C3D4E5F").map(Vec::as_slice), Some(&[Link::Wifi][..]));
    adb.finish().await;
}

#[tokio::test]
async fn pinned_device_held_elsewhere_is_claimed_elsewhere() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "A", 1), emulator("emulator-5556", "B", 2)]).await;
    let mut cfg = config(tmp.path(), adb.adb());
    cfg.device = Some("emulator:A".into());
    let other = match lease::try_claim(&cfg.devices_dir(), &id("emulator:A"), &Holder::instance("other")).unwrap() {
        Claim::Got(l) => l,
        Claim::Held(_) => panic!("free"),
    };
    let d = Daemon::new(cfg);
    round(&d).await;
    let s = d.snapshot();
    assert_eq!(s.state, DeviceState::ClaimedElsewhere { by: "other".into() });
    assert_eq!(s.device, None, "B isn't taken in its place");
    assert_eq!(s.pinned.as_deref(), Some("emulator:A"));
    assert!(holder(&d.cfg, &id("emulator:B")).is_none(), "nor its lease");
    // let go of: taken over
    drop(other);
    round(&d).await;
    assert_eq!(d.snapshot().device.unwrap().udid, "emulator:A");
    adb.finish().await;
}

#[tokio::test]
async fn automatic_takes_another_device_when_the_first_is_elsewhere() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "A", 1), emulator("emulator-5556", "B", 2)]).await;
    let cfg = config(tmp.path(), adb.adb());
    let _other = match lease::try_claim(&cfg.devices_dir(), &id("emulator:A"), &Holder::instance("other")).unwrap() {
        Claim::Got(l) => l,
        Claim::Held(_) => panic!("free"),
    };
    let d = Daemon::new(cfg);
    round(&d).await;
    assert_eq!(d.snapshot().device.unwrap().udid, "emulator:B");
    // another instance on the same leases: every device someone else's, none here, and said whose
    let tmp2 = tempfile::tempdir().unwrap();
    let mut cfg = config(tmp2.path(), adb.adb());
    cfg.root = d.cfg.root.clone();
    cfg.instance = Some("y".into());
    let second = Daemon::new(cfg);
    round(&second).await;
    let s = second.snapshot();
    assert_eq!(s.state, DeviceState::Absent);
    assert_eq!(s.device, None);
    assert_eq!(en(|| s.state_reason.unwrap()), en(|| DeviceState::ClaimedElsewhere { by: "other".into() }.describe()));
    adb.finish().await;
}

#[tokio::test]
async fn two_emulators_of_one_avd_are_neither_controlled() {
    let tmp = tempfile::tempdir().unwrap();
    let adb =
        FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1), emulator("emulator-5556", "Pixel_9a", 2)]).await;
    let d = Daemon::new(config(tmp.path(), adb.adb()));
    ictl_l10n::scope(ictl_l10n::Lang::En, round(&d)).await;
    let s = d.snapshot();
    assert_eq!(s.state, DeviceState::Absent);
    assert_eq!(s.device, None);
    assert!(s.devices.is_empty());
    assert_eq!(
        s.state_reason.as_deref(),
        Some("Two emulators are running the AVD Pixel_9a, so it cannot be told which device is which")
    );
    assert!(holder(&d.cfg, &id("emulator:Pixel_9a")).is_none(), "no lease taken");
    adb.finish().await;
}

#[tokio::test]
async fn an_unauthorized_phone_alone_needs_trust() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![FakeEndpoint::unauthorized("0A1B2C3D4E5F")]).await;
    let d = Daemon::new(config(tmp.path(), adb.adb()));
    ictl_l10n::scope(ictl_l10n::Lang::En, round(&d)).await;
    let s = d.snapshot();
    assert_eq!(s.state, DeviceState::NeedsTrust);
    assert_eq!(
        s.state_reason.as_deref(),
        Some("0A1B2C3D4E5F hasn't allowed USB debugging yet: tap “Allow” on the device")
    );
    adb.finish().await;
}

#[tokio::test]
async fn restricted_default_instance_needs_selection() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let cfg = config(tmp.path(), adb.adb());
    let android = registry::android_registry_dir(&cfg);
    std::fs::create_dir_all(&android).unwrap();
    let named = instance::Registered {
        name: "x".into(),
        managed: instance::Managed {
            socket: tmp.path().join("x.sock"),
            data_dir: tmp.path().join("x"),
            udid: "emulator:Other".into(),
            port: 8801,
            id: "id-x".into(),
        },
        settings: vec![],
    };
    instance::write_file(&android, "x.env", instance::render(&named).unwrap().as_bytes()).unwrap();
    let d = Daemon::new(cfg);
    round(&d).await;
    let s = d.snapshot();
    assert_eq!(s.state, DeviceState::NeedsSelection);
    assert_eq!(s.device, None);
    assert_eq!(s.devices.len(), 1, "the devices found are still listed");
    assert!(holder(&d.cfg, &id("emulator:Pixel_9a")).is_none());
    adb.finish().await;
}

/// R11: a device a named Android instance has (registered, or reserved while it is added) isn't the default
/// instance's to take by itself, though it is the only one there
#[tokio::test]
async fn default_instance_leaves_a_device_reserved_by_a_named_android_instance() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let cfg = config(tmp.path(), adb.adb());
    let android = registry::android_registry_dir(&cfg);
    std::fs::create_dir_all(&android).unwrap();
    let named = instance::Registered {
        name: "x".into(),
        managed: instance::Managed {
            socket: tmp.path().join("x.sock"),
            data_dir: tmp.path().join("x"),
            udid: "emulator:Pixel_9a".into(),
            port: 8801,
            id: "id-x".into(),
        },
        settings: vec![],
    };
    instance::write_file(&android, "x.env", instance::render(&named).unwrap().as_bytes()).unwrap();
    assert_eq!(instance::scan(&android).unwrap().reserved_by("emulator:Pixel_9a"), Some("x"));
    let d = Daemon::new(cfg);
    round(&d).await;
    round(&d).await;
    let s = d.snapshot();
    assert_eq!((s.state, s.device), (DeviceState::NeedsSelection, None));
    assert!(holder(&d.cfg, &id("emulator:Pixel_9a")).is_none(), "not taken");
    adb.finish().await;
}

/// The named Android instance `x`, registered for `udid` beside the default instance of `cfg`
fn register_x(cfg: &Config, udid: &str) {
    let android = registry::android_registry_dir(cfg);
    std::fs::create_dir_all(&android).unwrap();
    let root = cfg.data_dir.parent().unwrap();
    let named = instance::Registered {
        name: "x".into(),
        managed: instance::Managed {
            socket: root.join("x.sock"),
            data_dir: root.join("x"),
            udid: udid.into(),
            port: 8801,
            id: "id-x".into(),
        },
        settings: vec![],
    };
    instance::write_file(&android, "x.env", instance::render(&named).unwrap().as_bytes()).unwrap();
}

/// C1: the default instance doesn't select a device a named Android instance has, by its id or its name, with the
/// iOS daemon's words (`may_take`); nothing is written and its lease isn't taken. A registry that can't be read
/// refuses as well
#[tokio::test]
async fn default_instance_refuses_to_select_a_device_reserved_by_a_named_android_instance() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let cfg = config(tmp.path(), adb.adb());
    register_x(&cfg, "emulator:Pixel_9a");
    let d = Daemon::new(cfg);
    round(&d).await;
    let select = |device: &str| {
        let req = Request::SelectDevice { device: device.into(), source: Some("cli".into()) };
        ictl_l10n::scope(ictl_l10n::Lang::En, d.handle(req, std::time::Instant::now(), CallCtx::default()))
    };
    for q in ["emulator:Pixel_9a", "Pixel_9a"] {
        assert_eq!(
            crate::dispatch::tests::error(select(q).await).0,
            "This device is registered to the instance x; the default instance can't control it",
            "{q}"
        );
    }
    // ahead, offline, a device an instance is being added for (`instance add` under way): the same
    let p = instance::Pending { name: "y".into(), udid: "emulator:Gone".into(), port: 8802, started: 0 };
    let android = registry::android_registry_dir(&d.cfg);
    instance::write_file(&android, "y.pending", serde_json::to_string(&p).unwrap().as_bytes()).unwrap();
    assert_eq!(
        crate::dispatch::tests::error(select("emulator:Gone").await).0,
        "This device is registered to the instance y; the default instance can't control it"
    );
    assert_eq!(state::Saved::load_checked(&d.cfg.state_file()).unwrap().selected, None, "nothing written");
    assert!(holder(&d.cfg, &id("emulator:Pixel_9a")).is_none(), "not taken");
    assert_eq!(d.snapshot().state, DeviceState::NeedsSelection);
    // a registry that can't be read: no switch
    std::fs::write(android.join("z.env"), "not a registration").unwrap();
    let e = crate::dispatch::tests::error(select("emulator:Other").await).0;
    assert!(e.starts_with("The instance registry can't be read (") && e.ends_with("; not switched"), "{e}");
    adb.finish().await;
}

/// C1: a selection saved before the device was given to a named instance (or by an older version) doesn't make the
/// default instance control it: it needs another selection
#[tokio::test]
async fn a_saved_selection_of_a_reserved_device_is_not_controlled() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let cfg = config(tmp.path(), adb.adb());
    std::fs::create_dir_all(&cfg.data_dir).unwrap();
    Saved { selected: Some("emulator:Pixel_9a".into()) }.save(&cfg.state_file()).unwrap();
    register_x(&cfg, "emulator:Pixel_9a");
    let d = Daemon::new(cfg);
    round(&d).await;
    round(&d).await;
    let s = d.snapshot();
    assert_eq!((s.state, s.device), (DeviceState::NeedsSelection, None));
    assert!(holder(&d.cfg, &id("emulator:Pixel_9a")).is_none(), "not taken");
    adb.finish().await;
}

#[tokio::test]
async fn a_selected_device_away_keeps_its_lease_an_automatic_one_lets_go() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let selected = tmp.path().join("selected");
    let cfg = config(&selected, adb.adb());
    std::fs::create_dir_all(&cfg.data_dir).unwrap();
    Saved { selected: Some("emulator:Pixel_9a".into()) }.save(&cfg.state_file()).unwrap();
    let sel = Daemon::new(cfg);
    assert_eq!(sel.snapshot().pinned.as_deref(), Some("emulator:Pixel_9a"), "the selection is read at start");
    round(&sel).await;
    assert_eq!(sel.snapshot().device.unwrap().udid, "emulator:Pixel_9a");

    adb.set(vec![]);
    round(&sel).await;
    let s = sel.snapshot();
    assert_eq!((s.state, s.device), (DeviceState::Absent, None));
    let h = holder(&sel.cfg, &id("emulator:Pixel_9a")).expect("still held");
    assert_eq!(h.by, "instance:default");
    // back, on another port: the same device
    adb.set(vec![emulator("emulator-5556", "Pixel_9a", 2)]);
    round(&sel).await;
    assert_eq!(sel.inner.lock().await.current.as_ref().unwrap().serial, "emulator-5556");
    drop(sel);

    let auto = Daemon::new(config(&tmp.path().join("auto"), adb.adb()));
    round(&auto).await;
    assert_eq!(auto.snapshot().device.unwrap().udid, "emulator:Pixel_9a");
    adb.set(vec![]);
    round(&auto).await;
    assert_eq!(auto.snapshot().state, DeviceState::Absent);
    assert!(holder(&auto.cfg, &id("emulator:Pixel_9a")).is_none(), "let go of with the device");
    adb.finish().await;
}

#[tokio::test]
async fn the_device_counts_as_gone_only_after_three_rounds_without_adb() {
    let tmp = tempfile::tempdir().unwrap();
    let mut adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let d = Daemon::new(config(tmp.path(), adb.adb()));
    round(&d).await;
    adb.close().await;
    for _ in 0..LIST_ERRORS_OFFLINE - 1 {
        round(&d).await;
        assert_eq!(d.snapshot().state, DeviceState::WdaStarting { last_error: None }, "a blip");
    }
    ictl_l10n::scope(ictl_l10n::Lang::En, round(&d)).await;
    let s = d.snapshot();
    assert_eq!((s.state, s.device), (DeviceState::Absent, None));
    assert_eq!(s.state_reason.as_deref(), Some("The adb server is not running (connection refused)"));
    assert!(holder(&d.cfg, &id("emulator:Pixel_9a")).is_none());
    adb.finish().await;
}

#[tokio::test]
async fn a_round_is_skipped_while_a_request_holds_the_device() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let d = Daemon::new(config(tmp.path(), adb.adb()));
    let g = d.inner.lock().await;
    assert!(!d.clone().tick().await);
    drop(g);
    round(&d).await;
    adb.finish().await;
}

#[tokio::test]
async fn a_new_device_starts_from_waiting_for_its_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "A", 1)]).await;
    let d = Daemon::new(config(tmp.path(), adb.adb()));
    round(&d).await;
    d.inner.lock().await.state = DeviceState::Ready;
    // nothing changed: what the agent's supervision found stays
    round(&d).await;
    assert_eq!(d.snapshot().state, DeviceState::Ready);
    // A gone and B there in the same round: B's agent isn't A's
    adb.set(vec![emulator("emulator-5556", "B", 2)]);
    round(&d).await;
    let s = d.snapshot();
    assert_eq!(s.device.unwrap().udid, "emulator:B");
    assert_eq!(s.state, DeviceState::WdaStarting { last_error: None });
    // the same after a failure on the device of before
    d.inner.lock().await.state = DeviceState::WdaStarting { last_error: Some("A's agent".into()) };
    adb.set(vec![emulator("emulator-5554", "A", 3)]);
    round(&d).await;
    assert_eq!(d.snapshot().state, DeviceState::WdaStarting { last_error: None });
    adb.finish().await;
}

#[tokio::test]
async fn the_same_device_on_another_connection_starts_again() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let d = Daemon::new(config(tmp.path(), adb.adb()));
    round(&d).await;
    assert_eq!(d.inner.lock().await.current.as_ref().unwrap().transport_id, Some(1), "its transport is kept");
    // the emulator restarted on another port: its agent is gone
    d.inner.lock().await.state = DeviceState::Ready;
    adb.set(vec![emulator("emulator-5556", "Pixel_9a", 2)]);
    round(&d).await;
    assert_eq!(d.snapshot().state, DeviceState::WdaStarting { last_error: None });
    // on the same port, connected again (a new transport)
    d.inner.lock().await.state = DeviceState::Ready;
    adb.set(vec![emulator("emulator-5556", "Pixel_9a", 3)]);
    round(&d).await;
    assert_eq!(d.snapshot().state, DeviceState::WdaStarting { last_error: None });
    let g = d.inner.lock().await;
    let current = g.current.as_ref().unwrap();
    assert_eq!((current.serial.as_str(), current.transport_id), ("emulator-5556", Some(3)));
    drop(g);
    adb.finish().await;
}

/// Another connection to the device is another endpoint: what was read of the screen goes, a task looks again before
/// it acts; another device ends the task
#[tokio::test]
async fn another_connection_is_another_endpoint() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let d = Daemon::new(config(tmp.path(), adb.adb()));
    round(&d).await;
    let first = d.snapshot().endpoint_id.expect("an endpoint");
    let (task, opened) = d.open_task("t", "o", &[], None).await.unwrap();
    d.inner.lock().await.cache.elements = Some((std::time::Instant::now(), ictl_ui::Tree::default()));
    round(&d).await;
    assert_eq!(d.snapshot().endpoint_id.as_deref(), Some(first.as_str()), "the same connection");
    assert!(d.inner.lock().await.cache.elements.is_some());
    // connected again
    adb.set(vec![emulator("emulator-5554", "Pixel_9a", 2)]);
    round(&d).await;
    assert_ne!(d.snapshot().endpoint_id.as_deref(), Some(first.as_str()));
    assert!(d.inner.lock().await.cache.elements.is_none(), "what was read is of another connection");
    let tap = || Request::Tap { x: 1.0, y: 1.0, count: 1 };
    let ctx = || CallCtx { task: Some(opened.token.clone()), ..CallCtx::default() };
    let r = d.handle(tap(), std::time::Instant::now(), ctx());
    match ictl_l10n::scope(ictl_l10n::Lang::En, r).await {
        Response::Error { message, .. } => assert!(message.starts_with("The screen may have changed"), "{message}"),
        other => panic!("{other:?}"),
    }
    // another device: the task can't go on
    adb.set(vec![emulator("emulator-5556", "Other", 3)]);
    round(&d).await;
    assert!(!task.is_active(), "the task ended with its device");
    adb.finish().await;
}

// ------------------------------------------------------------------ the agent ([`crate::supervise`])

/// Waits up to 5 s for a round to be asked for (an agent's start ended)
async fn woken(d: &Daemon) {
    tokio::time::timeout(Duration::from_secs(5), d.wake.notified()).await.expect("woken");
}

/// A start that fails with `error` at once, counting the starts
fn failing(error: &'static str, starts: Arc<AtomicUsize>) -> supervise::Launch {
    Arc::new(move |_, _, _| {
        starts.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Err(error.to_string()) })
    })
}

#[tokio::test]
async fn a_missing_apk_is_why_the_agent_does_not_start() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let cfg = config(tmp.path(), adb.adb());
    let server_apk = cfg.agent_apks.0.clone();
    let d = Daemon::with_launch(cfg, supervise::real_launch());
    round(&d).await;
    assert_eq!(d.snapshot().state, DeviceState::WdaStarting { last_error: None });
    woken(&d).await;
    round(&d).await;
    let DeviceState::WdaStarting { last_error: Some(e) } = d.snapshot().state else { panic!("{:?}", d.snapshot()) };
    assert!(e.contains(&server_apk.display().to_string()), "{e}");
    assert!(e.contains(ictl_protocol::env::U2_SERVER_APK), "{e}");
    // the device was asked whether it holds the agent, and nothing more (no start without it)
    assert!(adb.shells().iter().all(|c| c.starts_with("pm path ")), "{:?}", adb.shells());
    assert!(d.inner.lock().await.surface().is_none());
    adb.finish().await;
}

#[tokio::test]
async fn a_failed_start_shows_its_error_and_waits_before_the_next() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let starts = Arc::new(AtomicUsize::new(0));
    let d = Daemon::with_launch(config(tmp.path(), adb.adb()), failing("no agent", starts.clone()));
    round(&d).await;
    woken(&d).await;
    for _ in 0..3 {
        round(&d).await;
        assert_eq!(d.snapshot().state, DeviceState::WdaStarting { last_error: Some("no agent".into()) });
    }
    assert_eq!(starts.load(Ordering::SeqCst), 1, "the next start waits {:?}", supervise::BACKOFF_START);
    let s = d.handle(Request::Status, std::time::Instant::now(), CallCtx::default()).await;
    assert!(matches!(s, Response::Text { data: Some(Data::Status(StatusData { wda_ready: false, .. })), .. }), "{s:?}");
    // another device: started at once, the waits of before not its
    adb.set(vec![emulator("emulator-5556", "Other", 2)]);
    round(&d).await;
    assert_eq!(starts.load(Ordering::SeqCst), 2);
    adb.finish().await;
}

#[tokio::test]
async fn a_start_ended_for_a_device_gone_is_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "A", 1)]).await;
    let gate = Arc::new(Notify::new());
    let launch: supervise::Launch = Arc::new({
        let gate = gate.clone();
        move |_, target: AdbTarget, _| {
            let gate = gate.clone();
            Box::pin(async move {
                if target.serial() == "emulator-5554" {
                    gate.notified().await;
                    return Err("A's agent".to_string());
                }
                std::future::pending().await
            })
        }
    });
    let d = Daemon::with_launch(config(tmp.path(), adb.adb()), launch);
    round(&d).await;
    // A gone, B there: A's start, ending now, says nothing of B's agent
    adb.set(vec![emulator("emulator-5556", "B", 2)]);
    round(&d).await;
    gate.notify_one();
    tokio::time::sleep(Duration::from_millis(50)).await;
    round(&d).await;
    let s = d.snapshot();
    assert_eq!(s.device.unwrap().udid, "emulator:B");
    assert_eq!(s.state, DeviceState::WdaStarting { last_error: None });
    adb.finish().await;
}

/// The agent is started on the device's adb transport, and its properties were read there: an emulator started again
/// on the same port has the same serial, and gets nothing meant for the one before
#[tokio::test]
async fn the_agent_is_started_on_the_devices_transport_id() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 7)]).await;
    let targets = Arc::new(std::sync::Mutex::new(Vec::new()));
    let launch: supervise::Launch = Arc::new({
        let targets = targets.clone();
        move |_, target: AdbTarget, _| {
            targets.lock().unwrap().push(target);
            Box::pin(std::future::pending())
        }
    });
    let d = Daemon::with_launch(config(tmp.path(), adb.adb()), launch);
    round(&d).await;
    assert_eq!(*targets.lock().unwrap(), [AdbTarget::Transport { id: 7, serial: "emulator-5554".into() }]);
    assert_eq!(adb.transports(), ["host:transport-id:7"], "the properties, read on the transport");
    adb.finish().await;
}

/// Install and uninstall reach the device controlled through adb alone ([`Remote`]), by its transport id. Once the
/// emulator is started again on the same port (the same serial, transport 2 after 1), what is meant for the device of
/// before is refused, nothing sent, and never sent by the serial to the device there now
#[tokio::test]
async fn remote_install_uses_the_transport_id() {
    use crate::tools::apps::Remote;
    use ictl_protocol::{ActionFailure, Delivery, FailureStage};

    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let d = Daemon::new(config(tmp.path(), adb.adb()));
    round(&d).await;
    let conn = Conn::of(d.inner.lock().await.current.as_ref().unwrap());
    let remote = Remote::adb(adb.adb(), &conn);
    let apk = tmp.path().join("app.apk");
    std::fs::write(&apk, b"not an apk").unwrap();

    // the fake refuses `sync:`, so the push fails and the clean-up after it runs; then a shell of uninstall's
    let read = adb.transports().len();
    remote.install(&apk).await.unwrap_err();
    remote.shell("pm list packages", Duration::from_secs(5)).await.unwrap();
    assert_eq!(adb.transports()[read..], ["host:transport-id:1"; 3]);
    assert_eq!(adb.shells(), ["rm -f '/data/local/tmp/ictl-app.apk'", "pm list packages"]);

    adb.set(vec![emulator("emulator-5554", "Pixel_9a", 2)]);
    let read = adb.transports().len();
    let install = remote.install(&apk).await.unwrap_err();
    assert!(install.message.contains("device 'emulator-5554' not found"), "{}", install.message);
    let shell = remote.shell("pm uninstall com.example.app", Duration::from_secs(5)).await.unwrap_err();
    assert!(shell.message.contains("device 'emulator-5554' not found"), "{}", shell.message);
    assert_eq!(shell.action, Some(ActionFailure { delivery: Delivery::NotSent, stage: FailureStage::Connect }));
    assert_eq!(adb.shells().len(), 2, "nothing ran on the device there now: {:?}", adb.shells());
    assert!(adb.transports()[read..].iter().all(|t| t == "host:transport-id:1"), "{:?}", adb.transports());
    adb.finish().await;
}

// ------------------------------------------------------------------ Wi-Fi: the agent's connection, the read route

/// A start that never ends, the targets it was asked for kept
fn recording() -> (supervise::Launch, Arc<std::sync::Mutex<Vec<AdbTarget>>>) {
    let targets = Arc::new(std::sync::Mutex::new(Vec::new()));
    let launch: supervise::Launch = Arc::new({
        let targets = targets.clone();
        move |_, target: AdbTarget, _| {
            targets.lock().unwrap().push(target);
            Box::pin(std::future::pending())
        }
    });
    (launch, targets)
}

/// The agent up on the connection the device is reached by now, its start replaced: a scripted surface. The next
/// round routes its reads and checks it
async fn agent_up(d: &Daemon) {
    let mut g = d.inner.lock().await;
    let conn = Conn::of(g.current.as_ref().expect("a device"));
    g.agent.install(conn, Dev::Fake(Box::new(crate::dispatch::tests::device())));
}

/// Which agent runs on the device controlled now (none: `None`)
async fn agent_id(d: &Daemon) -> Option<u64> {
    d.inner.lock().await.mjpeg_route().map(|r| r.agent)
}

/// Where the agent's surface was told reads go
async fn reads(d: &Daemon) -> Option<AdbTarget> {
    d.inner.lock().await.surface().expect("an agent").fake().read_target().cloned()
}

/// A daemon for [`PHONE`], turned on for Wi-Fi, reached through `endpoints`, its agent up after two rounds
async fn phone_with_agent(root: &Path, adb: &FakeAdb) -> (Arc<Daemon>, Arc<std::sync::Mutex<Vec<AdbTarget>>>) {
    let cfg = config(root, adb.adb());
    turned_on(&cfg);
    let (launch, targets) = recording();
    let d = Daemon::with_launch(cfg, launch);
    round(&d).await;
    agent_up(&d).await;
    round(&d).await;
    assert_eq!(d.snapshot().state, DeviceState::Ready);
    (d, targets)
}

#[tokio::test]
async fn pulling_the_cable_keeps_the_agent_on_wifi() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![phone_on_usb(1), phone_on_wifi(PHONE, WIFI, 2)]).await;
    let (d, targets) = phone_with_agent(tmp.path(), &adb).await;
    assert_eq!(*targets.lock().unwrap(), [on(WIFI, 2)], "started on Wi-Fi");
    {
        let g = d.inner.lock().await;
        let current = g.current.as_ref().unwrap();
        assert_eq!(current.read_target(), on(PHONE, 1), "reads on the cable");
    }
    assert_eq!(reads(&d).await, Some(on(PHONE, 1)));
    assert_eq!(d.snapshot().link, Some(Link::Usb));
    let (agent, endpoint) = (agent_id(&d).await.expect("up"), d.snapshot().endpoint_id);

    adb.set(vec![phone_on_wifi(PHONE, WIFI, 2)]);
    round(&d).await;
    assert_eq!(agent_id(&d).await, Some(agent), "the same agent");
    assert_eq!(targets.lock().unwrap().len(), 1, "no new start");
    assert_eq!(d.snapshot().endpoint_id, endpoint);
    assert_eq!(reads(&d).await, Some(on(WIFI, 2)), "reads on the agent's connection");
    let s = d.snapshot();
    assert_eq!((s.state, s.link), (DeviceState::Ready, Some(Link::Wifi)));
    adb.finish().await;
}

#[tokio::test]
async fn plugging_the_cable_back_moves_only_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![phone_on_wifi(PHONE, WIFI, 2)]).await;
    let (d, targets) = phone_with_agent(tmp.path(), &adb).await;
    assert_eq!(reads(&d).await, Some(on(WIFI, 2)));
    assert_eq!(d.snapshot().link, Some(Link::Wifi));
    let (agent, endpoint) = (agent_id(&d).await.expect("up"), d.snapshot().endpoint_id);

    adb.set(vec![phone_on_usb(3), phone_on_wifi(PHONE, WIFI, 2)]);
    round(&d).await;
    assert_eq!(agent_id(&d).await, Some(agent), "the same agent");
    assert_eq!(*targets.lock().unwrap(), [on(WIFI, 2)], "no new start");
    assert_eq!(d.snapshot().endpoint_id, endpoint);
    assert_eq!(reads(&d).await, Some(on(PHONE, 3)));
    let s = d.snapshot();
    assert_eq!((s.state, s.link), (DeviceState::Ready, Some(Link::Usb)));
    adb.finish().await;
}

#[tokio::test]
async fn wifi_lost_with_the_cable_in_restarts_on_usb() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![phone_on_usb(1), phone_on_wifi(PHONE, WIFI, 2)]).await;
    let (d, targets) = phone_with_agent(tmp.path(), &adb).await;
    let endpoint = d.snapshot().endpoint_id;

    adb.set(vec![phone_on_usb(1)]);
    round(&d).await;
    assert_eq!(agent_id(&d).await, None, "the agent on Wi-Fi is gone");
    assert_eq!(*targets.lock().unwrap(), [on(WIFI, 2), on(PHONE, 1)], "started again on the cable");
    let s = d.snapshot();
    assert_eq!(s.state, DeviceState::WdaStarting { last_error: None });
    assert_ne!(s.endpoint_id, endpoint, "another connection");
    let g = d.inner.lock().await;
    let current = g.current.as_ref().unwrap();
    assert_eq!((current.serial.as_str(), current.transport_id), (PHONE, Some(1)));
    drop(g);
    adb.finish().await;
}

#[tokio::test]
async fn without_a_record_the_agent_stays_on_the_cable() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![phone_on_usb(1), phone_on_wifi(PHONE, WIFI, 2)]).await;
    let (launch, targets) = recording();
    let d = Daemon::with_launch(config(tmp.path(), adb.adb()), launch);
    round(&d).await;
    assert_eq!(*targets.lock().unwrap(), [on(PHONE, 1)]);
    assert_eq!(d.inner.lock().await.found.ignored_wifi, [WIFI]);
    let s = d.snapshot();
    assert_eq!(s.link, Some(Link::Usb));
    assert_eq!(s.links.get(PHONE).map(Vec::as_slice), Some(&[Link::Usb][..]), "the network one doesn't count");
    adb.finish().await;
}

#[tokio::test]
async fn a_request_made_before_unplug_is_not_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![phone_on_usb(1), phone_on_wifi(PHONE, WIFI, 2)]).await;
    let (d, _) = phone_with_agent(tmp.path(), &adb).await;
    let endpoint = d.snapshot().endpoint_id.expect("an endpoint");

    adb.set(vec![phone_on_wifi(PHONE, WIFI, 2)]);
    round(&d).await;
    let ctx = CallCtx { expect_endpoint: Some(endpoint), ..CallCtx::default() };
    let tap = Request::Tap { x: 10.0, y: 20.0, count: 1 };
    let r = ictl_l10n::scope(ictl_l10n::Lang::En, d.handle(tap, std::time::Instant::now(), ctx)).await;
    assert_eq!(crate::dispatch::tests::text(r), "Tapped (10,20)");
    adb.finish().await;
}

#[tokio::test]
async fn a_shell_that_ends_starts_the_agent_again_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let (launch, targets) = recording();
    let d = Daemon::with_launch(config(tmp.path(), adb.adb()), launch);
    round(&d).await;
    assert_eq!(targets.lock().unwrap().len(), 1);
    {
        // up, in a shell that ends at once (the fake has no `am instrument`)
        let child = adb.adb().shell_spawn(on("emulator-5554", 1), "am instrument -w agent").await.unwrap();
        let mut g = d.inner.lock().await;
        let conn = Conn::of(g.current.as_ref().unwrap());
        let surface = Dev::Fake(Box::new(crate::dispatch::tests::device()));
        g.agent.install_with_shell(conn, surface, child, d.wake.clone());
    }
    woken(&d).await;
    round(&d).await;
    assert_eq!(agent_id(&d).await, None, "the agent whose shell ended is gone");
    assert_eq!(*targets.lock().unwrap(), [on("emulator-5554", 1), on("emulator-5554", 1)], "started again");
    // no check passed since its start: a lost agent, said why
    let why = "The UiAutomator2 agent's shell ended before it passed a check";
    assert_eq!(d.snapshot().state, DeviceState::WdaStarting { last_error: Some(why.into()) });
    adb.finish().await;
}

/// The shell of an agent that passed a check ends (its connection lost, `wifi off`): started again at once, no error,
/// nothing counted toward the agent-down alert
#[tokio::test]
async fn a_shell_ending_after_a_passed_check_restarts_at_once_without_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let (launch, targets) = recording();
    let d = Daemon::with_launch(config(tmp.path(), adb.adb()), launch);
    round(&d).await;
    for n in 2..5 {
        agent_up(&d).await;
        round(&d).await;
        assert_eq!(d.snapshot().state, DeviceState::Ready, "the check passed");
        d.inner.lock().await.agent.end_shell();
        round(&d).await;
        assert_eq!(agent_id(&d).await, None);
        assert_eq!(targets.lock().unwrap().len(), n, "started again at once");
        assert_eq!(d.snapshot().state, DeviceState::WdaStarting { last_error: None });
    }
    assert_eq!(d.inner.lock().await.alerts.agent, AgentWatch::default(), "nothing counted");
    adb.finish().await;
}

/// An agent that comes up and whose shell ends before any check passes, start after start: started again at once the
/// first time, then only after a wait, and the agent-down alert is told at the third
#[tokio::test]
async fn a_shell_ending_before_any_check_backs_off_and_tells_the_agent_is_down() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let (launch, targets) = recording();
    let d = Daemon::with_launch(config(tmp.path(), adb.adb()), launch);
    round(&d).await;
    let up_and_ended = || async {
        let mut g = d.inner.lock().await;
        let conn = Conn::of(g.current.as_ref().unwrap());
        g.agent.install(conn, Dev::Fake(Box::new(crate::dispatch::tests::device())));
        g.agent.end_shell();
    };
    up_and_ended().await;
    round(&d).await;
    assert_eq!(targets.lock().unwrap().len(), 2, "the first: started again at once");
    up_and_ended().await;
    round(&d).await;
    round(&d).await;
    assert_eq!(targets.lock().unwrap().len(), 2, "the second: waits {:?}", supervise::BACKOFF_START);
    assert!(told(&d).is_empty(), "{:?}", told(&d));
    d.inner.lock().await.agent.hurry();
    round(&d).await;
    assert_eq!(targets.lock().unwrap().len(), 3, "started after the wait");
    up_and_ended().await;
    round(&d).await;
    let down = Event::AgentDown { why: "The UiAutomator2 agent's shell ended before it passed a check".into() };
    assert_eq!(told(&d), [words(&down, "Pixel_9a")]);
    adb.finish().await;
}

#[tokio::test]
async fn the_picture_follows_the_read_route() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![phone_on_usb(1), phone_on_wifi(PHONE, WIFI, 2)]).await;
    let (d, _) = phone_with_agent(tmp.path(), &adb).await;
    let target = || d.mjpeg_route.borrow().as_ref().map(|r| r.target.clone());
    assert_eq!(target(), Some(on(PHONE, 1)));
    adb.set(vec![phone_on_wifi(PHONE, WIFI, 2)]);
    round(&d).await;
    assert_eq!(target(), Some(on(WIFI, 2)));
    adb.finish().await;
}

// ------------------------------------------------------------------ Wi-Fi: reconnect, re-enable, the wait ([`crate::wifi::Keeper`])

/// Waits up to 5 s for the keeper's connections and re-enable to end
async fn settled(d: &Daemon) {
    for _ in 0..500 {
        if d.inner.lock().await.keeper.idle() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the keeper's work still runs after 5 s");
}

/// A round, then the keeper's work it started ended
async fn round_settled(d: &Arc<Daemon>) {
    round(d).await;
    settled(d).await;
}

const ON_WIFI: &str = "30: wlan0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500\n    inet 192.0.2.10/24 brd 192.0.2.255 scope global wlan0\n";

/// [`PHONE`] on the cable, its Wi-Fi address `ip_output` says, adbd on USB only (it restarted)
fn plugged_in(transport: u64, ip_output: &str) -> FakeEndpoint {
    phone_on_usb(transport).shell(ictl_android::wifi::IP_CMD, ip_output)
}

#[tokio::test]
async fn a_remembered_address_is_reconnected() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![]).await;
    adb.on_connect(WIFI, Ok(phone_on_wifi(PHONE, WIFI, 2)));
    let cfg = config(tmp.path(), adb.adb());
    turned_on(&cfg);
    let d = Daemon::new(cfg);
    round_settled(&d).await;
    assert_eq!(adb.hosts(), [format!("host:connect:{WIFI}")]);
    round(&d).await;
    let s = d.snapshot();
    assert_eq!((s.device.map(|d| d.udid), s.link), (Some(PHONE.into()), Some(Link::Wifi)));
    // listed: not connected again
    round_settled(&d).await;
    assert_eq!(adb.hosts().len(), 1);
    adb.finish().await;
}

#[tokio::test]
async fn a_different_phone_at_the_address_is_dropped_and_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![]).await;
    adb.on_connect(WIFI, Ok(phone_on_wifi("0F0F0F0F0F0F", WIFI, 2)));
    let cfg = config(tmp.path(), adb.adb());
    turned_on(&cfg);
    let d = Daemon::new(cfg);
    round_settled(&d).await;
    let dropped = [format!("host:connect:{WIFI}"), format!("host:disconnect:{WIFI}")];
    assert_eq!(adb.hosts(), dropped);
    for _ in 0..3 {
        // however long it waited
        d.inner.lock().await.keeper.hurry();
        round_settled(&d).await;
    }
    assert_eq!(adb.hosts(), dropped, "left alone");
    assert_eq!(d.snapshot().device, None);
    adb.finish().await;
}

#[tokio::test]
async fn two_pinned_instances_reconnect_only_their_own() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![]).await;
    let pinned = |dir: &str, name: &str, device: &str| {
        let mut cfg = config(tmp.path(), adb.adb());
        cfg.data_dir = tmp.path().join(dir);
        cfg.instance = Some(name.into());
        cfg.instance_id = name.into();
        cfg.device = Some(device.into());
        cfg
    };
    let a = pinned("a", "a", PHONE);
    let records = WifiRecords::new(a.wifi_dir());
    records.save(&WifiRecord { id: PHONE.into(), address: WIFI.into(), enabled_at: 1_800_000_000 }).unwrap();
    let other = WifiRecord { id: "0B0B0B0B0B0B".into(), address: "192.0.2.11:5555".into(), enabled_at: 1_800_000_000 };
    records.save(&other).unwrap();
    let a = Daemon::new(a);
    round_settled(&a).await;
    assert_eq!(adb.hosts(), [format!("host:connect:{WIFI}")], "A connects its own alone");
    let b = Daemon::new(pinned("b", "b", "0B0B0B0B0B0B"));
    round_settled(&b).await;
    assert_eq!(adb.hosts()[1..], ["host:connect:192.0.2.11:5555".to_owned()], "B its own alone");
    adb.finish().await;
}

/// A daemon for [`PHONE`], turned on for Wi-Fi, whose connection to [`WIFI`] just failed, its agent's starts kept
async fn lost_tcpip(root: &Path, adb: &FakeAdb) -> (Arc<Daemon>, Arc<std::sync::Mutex<Vec<AdbTarget>>>) {
    adb.on_connect(WIFI, Err(format!("failed to connect to '{WIFI}': Connection refused")));
    let cfg = config(root, adb.adb());
    turned_on(&cfg);
    let (launch, targets) = recording();
    let d = Daemon::with_launch(cfg, launch);
    round_settled(&d).await;
    assert_eq!(adb.hosts(), [format!("host:connect:{WIFI}")]);
    (d, targets)
}

#[tokio::test]
async fn plugging_a_phone_that_lost_tcpip_reenables_it() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![]).await;
    let (d, targets) = lost_tcpip(tmp.path(), &adb).await;
    // restarted: plugged in, adbd on USB alone; reachable over Wi-Fi once port 5555 is open again
    adb.on_connect(WIFI, Ok(phone_on_wifi(PHONE, WIFI, 2)));
    adb.set(vec![plugged_in(1, ON_WIFI)]);
    round(&d).await;
    assert!(targets.lock().unwrap().is_empty(), "no agent on the cable while Wi-Fi is turned back on");
    settled(&d).await;
    assert_eq!(adb.services(), ["tcpip:5555"]);
    round(&d).await;
    assert_eq!(*targets.lock().unwrap(), [on(WIFI, 2)], "the agent started on Wi-Fi first");
    assert_eq!(d.wifi.get(&id(PHONE)).unwrap().address, WIFI, "the same address");
    // done once: not again on later rounds
    round_settled(&d).await;
    assert_eq!(adb.services(), ["tcpip:5555"]);
    adb.finish().await;
}

/// Wi-Fi turned back on when plugged in, the agent up on it, then requests back to back keep rounds 30 s apart, the
/// cable in all along: when Wi-Fi drops, the agent restarts on the cable at once, Wi-Fi isn't turned back on again
#[tokio::test]
async fn wifi_lost_with_the_cable_in_after_rounds_far_apart_restarts_on_usb() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![]).await;
    let (d, targets) = lost_tcpip(tmp.path(), &adb).await;
    adb.on_connect(WIFI, Ok(phone_on_wifi(PHONE, WIFI, 2)));
    adb.set(vec![plugged_in(1, ON_WIFI)]);
    round_settled(&d).await;
    round(&d).await;
    assert_eq!(*targets.lock().unwrap(), [on(WIFI, 2)], "the agent started on Wi-Fi");
    agent_up(&d).await;
    round(&d).await;
    assert_eq!(d.snapshot().state, DeviceState::Ready);
    for _ in 0..3 {
        d.inner.lock().await.keeper.later(Duration::from_secs(30));
        round_settled(&d).await;
    }
    assert_eq!(adb.services(), ["tcpip:5555"]);

    // Wi-Fi drops (the agent's shell ends), the cable still in
    adb.on_connect(WIFI, Err(format!("failed to connect to '{WIFI}': Connection refused")));
    adb.set(vec![plugged_in(1, ON_WIFI)]);
    d.inner.lock().await.keeper.later(Duration::from_secs(30));
    round(&d).await;
    assert!(!d.inner.lock().await.keeper.reenabling_for(&id(PHONE)), "Wi-Fi not turned back on");
    assert_eq!(*targets.lock().unwrap(), [on(WIFI, 2), on(PHONE, 1)], "started again on the cable at once");
    settled(&d).await;
    assert_eq!(adb.services(), ["tcpip:5555"], "no `tcpip:` again");
    adb.finish().await;
}

#[tokio::test]
async fn reenable_updates_a_changed_address() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![]).await;
    let (d, targets) = lost_tcpip(tmp.path(), &adb).await;
    let moved = "192.0.2.12:5555";
    adb.on_connect(moved, Ok(phone_on_wifi(PHONE, moved, 2)));
    adb.set(vec![plugged_in(1, &ON_WIFI.replace("192.0.2.10", "192.0.2.12"))]);
    round_settled(&d).await;
    assert_eq!(d.wifi.get(&id(PHONE)).unwrap().address, moved);
    round_settled(&d).await;
    assert_eq!(*targets.lock().unwrap(), [on(moved, 2)]);
    assert_eq!(d.snapshot().link, Some(Link::Usb), "reads on the cable");
    assert_eq!(adb.hosts(), [format!("host:connect:{WIFI}"), format!("host:connect:{moved}")], "the old address left");
    adb.finish().await;
}

#[tokio::test]
async fn a_phone_off_wifi_is_not_held_back_and_looked_at_again_each_minute_without_a_task() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![]).await;
    let (d, targets) = lost_tcpip(tmp.path(), &adb).await;
    adb.set(vec![plugged_in(1, "")]);
    round_settled(&d).await;
    assert!(adb.services().is_empty(), "nothing changed on a phone off Wi-Fi");
    round(&d).await;
    assert_eq!(*targets.lock().unwrap(), [on(PHONE, 1)], "the agent starts on the cable");
    let looked = |adb: &FakeAdb| adb.shells().iter().filter(|c| *c == ictl_android::wifi::IP_CMD).count();
    // not again before a minute has passed, however many rounds run
    for _ in 0..3 {
        round_settled(&d).await;
    }
    assert_eq!(looked(&adb), 1, "{:?}", adb.shells());
    // a minute later with a task open: left alone (turning Wi-Fi on would restart the agent mid-task)
    let (task, _) = d.open_task("t", "o", &[], None).await.unwrap();
    d.inner.lock().await.keeper.hurry();
    round_settled(&d).await;
    round_settled(&d).await;
    assert_eq!(looked(&adb), 1, "{:?}", adb.shells());
    // no task open: looked at again
    let stop = Request::TaskControl {
        id: task.id().to_owned(),
        action: "stop".into(),
        step: None,
        approve: false,
        by: Some("test".into()),
        for_pid: None,
        text: None,
    };
    d.handle(stop, std::time::Instant::now(), CallCtx::default()).await;
    assert!(d.tasks.active().is_none(), "the task ended");
    round_settled(&d).await;
    assert_eq!(looked(&adb), 2, "{:?}", adb.shells());
    round_settled(&d).await;
    assert_eq!(looked(&adb), 2, "then a minute later again");
    assert!(adb.services().is_empty());
    assert_eq!(targets.lock().unwrap().len(), 1, "the agent left alone");
    adb.finish().await;
}

/// The phone answers at the address after `tcpip:` is another one: the re-enable fails (the port closed again with
/// `usb:`), the cable comes back on another transport each time, and still Wi-Fi is tried once in this plug-in and the
/// agent starts on the cable
#[tokio::test]
async fn a_failed_reenable_is_tried_once_per_plug_and_the_agent_starts_on_usb() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![]).await;
    let (d, targets) = lost_tcpip(tmp.path(), &adb).await;
    adb.on_connect(WIFI, Ok(phone_on_wifi("0F0F0F0F0F0F", WIFI, 9)));
    adb.set(vec![plugged_in(1, ON_WIFI)]);
    round_settled(&d).await;
    assert_eq!(adb.services(), ["tcpip:5555", "usb:"], "tried, and the port closed again");
    assert!(targets.lock().unwrap().is_empty());
    for transport in 2..6 {
        // adbd restarted: back on another transport
        adb.set(vec![plugged_in(transport, ON_WIFI)]);
        round_settled(&d).await;
    }
    assert_eq!(adb.services(), ["tcpip:5555", "usb:"], "once in this plug-in");
    let started = targets.lock().unwrap().clone();
    assert!(!started.is_empty() && started.iter().all(|t| t.serial() == PHONE), "on the cable: {started:?}");
    adb.finish().await;
}

/// The daemon starts with the phone already on its cable, never connected over Wi-Fi yet: Wi-Fi is turned back on
/// before the agent's first start, without a plain connection first
#[tokio::test]
async fn a_phone_plugged_in_at_start_is_reenabled_before_the_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![plugged_in(1, ON_WIFI)]).await;
    adb.on_connect(WIFI, Ok(phone_on_wifi(PHONE, WIFI, 2)));
    let cfg = config(tmp.path(), adb.adb());
    turned_on(&cfg);
    let (launch, targets) = recording();
    let d = Daemon::with_launch(cfg, launch);
    round(&d).await;
    assert!(targets.lock().unwrap().is_empty(), "held back");
    settled(&d).await;
    round(&d).await;
    assert_eq!(*targets.lock().unwrap(), [on(WIFI, 2)], "the first start on Wi-Fi");
    assert_eq!(adb.services(), ["tcpip:5555"]);
    assert_eq!(adb.hosts(), [format!("host:connect:{WIFI}")], "the re-enable's connection alone");
    adb.finish().await;
}

/// Another phone took the address: once the phone is plugged in, Wi-Fi is turned back on at its new address rather
/// than the old one connected again
#[tokio::test]
async fn plugging_in_after_another_phone_took_the_address_reenables_at_the_new_one() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![]).await;
    adb.on_connect(WIFI, Ok(phone_on_wifi("0F0F0F0F0F0F", WIFI, 2)));
    let cfg = config(tmp.path(), adb.adb());
    turned_on(&cfg);
    let (launch, targets) = recording();
    let d = Daemon::with_launch(cfg, launch);
    round_settled(&d).await;
    let dropped = [format!("host:connect:{WIFI}"), format!("host:disconnect:{WIFI}")];
    assert_eq!(adb.hosts(), dropped);
    let moved = "192.0.2.12:5555";
    adb.on_connect(moved, Ok(phone_on_wifi(PHONE, moved, 3)));
    adb.set(vec![plugged_in(1, &ON_WIFI.replace("192.0.2.10", "192.0.2.12"))]);
    d.inner.lock().await.keeper.hurry();
    round_settled(&d).await;
    assert_eq!(adb.hosts()[2..], [format!("host:connect:{moved}")], "not the old address");
    assert_eq!(d.wifi.get(&id(PHONE)).unwrap().address, moved);
    round(&d).await;
    assert_eq!(*targets.lock().unwrap(), [on(moved, 3)]);
    adb.finish().await;
}

/// Another phone took the address; the phone is plugged in off Wi-Fi: Wi-Fi isn't turned back on, and the old address
/// isn't connected again however long it waits
#[tokio::test]
async fn plugging_in_off_wifi_after_another_phone_took_the_address_leaves_it_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![]).await;
    adb.on_connect(WIFI, Ok(phone_on_wifi("0F0F0F0F0F0F", WIFI, 2)));
    let cfg = config(tmp.path(), adb.adb());
    turned_on(&cfg);
    let (launch, _) = recording();
    let d = Daemon::with_launch(cfg, launch);
    round_settled(&d).await;
    let dropped = [format!("host:connect:{WIFI}"), format!("host:disconnect:{WIFI}")];
    assert_eq!(adb.hosts(), dropped);
    adb.set(vec![plugged_in(1, "")]);
    for _ in 0..4 {
        d.inner.lock().await.keeper.hurry();
        round_settled(&d).await;
    }
    assert!(adb.shells().iter().any(|c| c == ictl_android::wifi::IP_CMD), "looked at: {:?}", adb.shells());
    assert!(adb.services().is_empty(), "{:?}", adb.services());
    assert_eq!(adb.hosts(), dropped, "the old address left alone");
    adb.finish().await;
}

/// adb lists the remembered address as another phone's (it connected a lost address again by itself, and the address
/// is that phone's now): disconnected in the background and left alone from then on
#[tokio::test]
async fn a_remembered_address_adb_lists_as_another_phone_is_disconnected_and_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![phone_on_wifi("0F0F0F0F0F0F", WIFI, 1)]).await;
    adb.on_connect(WIFI, Ok(phone_on_wifi("0F0F0F0F0F0F", WIFI, 2)));
    let cfg = config(tmp.path(), adb.adb());
    turned_on(&cfg);
    let d = Daemon::new(cfg);
    round_settled(&d).await;
    let dropped = [format!("host:disconnect:{WIFI}")];
    assert_eq!(adb.hosts(), dropped, "not connected first");
    assert_eq!(d.snapshot().device, None, "the other phone isn't controlled");
    for _ in 0..3 {
        d.inner.lock().await.keeper.hurry();
        round_settled(&d).await;
    }
    assert_eq!(adb.hosts(), dropped, "left alone");
    adb.finish().await;
}

/// A reconnection to the address waits for it to be usable when the phone is plugged in and Wi-Fi is turned back on:
/// it is stopped, so its wait running out during adbd's restart doesn't disconnect the new link
#[tokio::test]
async fn a_reenable_stops_a_reconnection_to_the_same_address() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![]).await;
    // connected, never usable: the reconnection waits up to 10 s
    adb.on_connect(WIFI, Ok(FakeEndpoint::offline(WIFI)));
    let cfg = config(tmp.path(), adb.adb());
    turned_on(&cfg);
    let (launch, _) = recording();
    let d = Daemon::with_launch(cfg, launch);
    round(&d).await;
    for _ in 0..500 {
        if !adb.hosts().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(d.inner.lock().await.keeper.connecting_to(WIFI), "the reconnection waits");
    adb.set(vec![plugged_in(1, ON_WIFI), FakeEndpoint::offline(WIFI)]);
    round(&d).await;
    let g = d.inner.lock().await;
    assert!(g.keeper.reenabling_for(&id(PHONE)), "turning Wi-Fi back on");
    assert!(!g.keeper.connecting_to(WIFI), "the reconnection stopped");
    drop(g);
    drop(d);
    adb.finish().await;
}

/// An AI task is open and the agent started on the cable in this plug-in, then its start failed: Wi-Fi isn't turned
/// back on (it would restart the agent mid-task); once no task is open, it is
#[tokio::test]
async fn a_failed_agent_start_mid_task_does_not_reenable() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![plugged_in(1, ON_WIFI), phone_on_wifi(PHONE, WIFI, 2)]).await;
    let cfg = config(tmp.path(), adb.adb());
    turned_on(&cfg);
    let starts = Arc::new(AtomicUsize::new(0));
    let d = Daemon::with_launch(cfg, failing("boom", starts.clone()));
    round(&d).await;
    round(&d).await;
    assert!(starts.load(Ordering::SeqCst) >= 1, "the agent was started in this plug-in");
    let (task, _) = d.open_task("t", "o", &[], None).await.unwrap();
    // Wi-Fi lost with the cable in, and not reachable
    adb.on_connect(WIFI, Err(format!("failed to connect to '{WIFI}': Connection refused")));
    adb.set(vec![plugged_in(1, ON_WIFI)]);
    round_settled(&d).await;
    round_settled(&d).await;
    round_settled(&d).await;
    assert_eq!(d.tasks.active().map(|t| t.id().to_owned()), Some(task.id().to_owned()));
    assert!(adb.services().is_empty(), "{:?}", adb.services());
    assert!(!adb.shells().iter().any(|c| c == ictl_android::wifi::IP_CMD), "not even looked at");
    adb.finish().await;
}

/// The device controlled changes while the phone's re-enable runs: the new device's agent starts, the re-enable isn't
/// stopped
#[tokio::test]
async fn switching_devices_during_a_reenable_starts_the_new_ones_agent() {
    let tmp = tempfile::tempdir().unwrap();
    // the connection after `tcpip:` keeps failing: the re-enable waits 10 s for the phone to listen
    let adb = FakeAdb::start(vec![plugged_in(1, ON_WIFI), emulator("emulator-5554", "ictl-ci", 2)]).await;
    adb.on_connect(WIFI, Err(format!("failed to connect to '{WIFI}': Connection refused")));
    let cfg = config(tmp.path(), adb.adb());
    turned_on(&cfg);
    let (launch, targets) = recording();
    let d = Daemon::with_launch(cfg, launch);
    round(&d).await;
    assert!(d.inner.lock().await.keeper.reenabling_for(&id(PHONE)), "turning Wi-Fi back on");
    assert!(targets.lock().unwrap().is_empty());
    for _ in 0..500 {
        if !adb.hosts().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(adb.services(), ["tcpip:5555"], "under way: port 5555 opened, the address tried");
    // the phone gone (adbd restarting): the emulator controlled now
    adb.set(vec![emulator("emulator-5554", "ictl-ci", 2)]);
    round(&d).await;
    assert_eq!(*targets.lock().unwrap(), [on("emulator-5554", 2)], "the new device's agent starts");
    assert!(d.inner.lock().await.keeper.reenabling_for(&id(PHONE)), "the re-enable runs on");
    drop(d);
    adb.finish().await;
}

#[tokio::test]
async fn a_wifi_phone_that_blinks_out_is_waited_for() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![phone_on_wifi(PHONE, WIFI, 1), emulator("emulator-5554", "ictl-ci", 2)]).await;
    let mut cfg = config(tmp.path(), adb.adb());
    cfg.wifi_handoff = Duration::from_millis(500);
    turned_on(&cfg);
    let d = Daemon::new(cfg);
    round(&d).await;
    assert_eq!(d.snapshot().device.unwrap().udid, PHONE);
    adb.set(vec![emulator("emulator-5554", "ictl-ci", 2)]);
    round(&d).await;
    round(&d).await;
    assert_eq!(d.snapshot().device, None, "not switched within the wait");
    assert_eq!(holder(&d.cfg, &id(PHONE)).expect("its lease kept").by, "instance:default");
    tokio::time::sleep(Duration::from_millis(500)).await;
    round(&d).await;
    assert_eq!(d.snapshot().device.unwrap().udid, "emulator:ictl-ci", "switched after it");
    // back within the wait: the phone again
    let tmp = tempfile::tempdir().unwrap();
    adb.set(vec![phone_on_wifi(PHONE, WIFI, 3), emulator("emulator-5554", "ictl-ci", 2)]);
    let mut cfg = config(tmp.path(), adb.adb());
    cfg.wifi_handoff = Duration::from_secs(30);
    turned_on(&cfg);
    let d = Daemon::new(cfg);
    round(&d).await;
    adb.set(vec![emulator("emulator-5554", "ictl-ci", 2)]);
    round(&d).await;
    adb.set(vec![emulator("emulator-5554", "ictl-ci", 2), phone_on_wifi(PHONE, WIFI, 4)]);
    round(&d).await;
    assert_eq!(d.snapshot().device.unwrap().udid, PHONE);
    settled(&d).await;
    adb.finish().await;
}

/// The Wi-Fi phone controlled gone past the limit: told with how to bring it back
#[tokio::test]
async fn a_wifi_phone_gone_is_told_to_be_plugged_in() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![phone_on_wifi(PHONE, WIFI, 1)]).await;
    let mut cfg = config(tmp.path(), adb.adb());
    cfg.offline_alert = Duration::from_millis(1);
    turned_on(&cfg);
    let d = Daemon::new(cfg);
    round(&d).await;
    adb.set(vec![]);
    round(&d).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    round_settled(&d).await;
    let offline = Event::DeviceOffline { minutes: 0, name: Some("Pixel 8a".into()), now_using: None, wifi: true };
    assert_eq!(told(&d), [words(&offline, "Android")]);
    adb.finish().await;
}

// ------------------------------------------------------------------ alerts ([`crate::notify`])

/// What the daemon told so far, (title, body) each
fn told(d: &Daemon) -> Vec<(String, String)> {
    d.told.lock().unwrap().clone()
}

/// `e`'s words as the daemon tells them, about `device`
fn words(e: &Event, device: &str) -> (String, String) {
    ictl_l10n::in_own_lang(|| e.title_body(device))
}

#[tokio::test]
async fn needs_trust_is_told_once_until_trusted() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![FakeEndpoint::unauthorized("0A1B2C3D4E5F")]).await;
    let d = Daemon::new(config(tmp.path(), adb.adb()));
    for _ in 0..3 {
        round(&d).await;
    }
    let trust = words(&Event::NeedsTrust, "Android");
    assert_eq!(told(&d), std::slice::from_ref(&trust), "once over three rounds");
    // allowed: a device controlled, the alert cleared
    adb.set(vec![emulator("emulator-5554", "Pixel_9a", 1)]);
    round(&d).await;
    assert!(!d.inner.lock().await.alerts.dedup.was_sent(Event::NeedsTrust.key()));
    assert_eq!(told(&d).len(), 1);
    // asking again: told again
    adb.set(vec![FakeEndpoint::unauthorized("0A1B2C3D4E5F")]);
    round(&d).await;
    round(&d).await;
    assert_eq!(told(&d), [trust.clone(), trust]);
    assert!(told(&d).iter().all(|(t, b)| !t.contains("0A1B2C3D4E5F") && !b.contains("0A1B2C3D4E5F")));
    adb.finish().await;
}

#[tokio::test]
async fn an_unauthorized_second_device_while_one_works_is_not_told() {
    let tmp = tempfile::tempdir().unwrap();
    let adb =
        FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1), FakeEndpoint::unauthorized("0A1B2C3D4E5F")])
            .await;
    let d = Daemon::new(config(tmp.path(), adb.adb()));
    round(&d).await;
    round(&d).await;
    assert_eq!(d.snapshot().state, DeviceState::WdaStarting { last_error: None });
    assert_eq!(told(&d), []);
    adb.finish().await;
}

/// The device controlled gone past the limit (a millisecond here) is told by its name, and once when it is back
#[tokio::test]
async fn a_device_gone_past_the_limit_is_told_by_name_and_when_back() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let mut cfg = config(tmp.path(), adb.adb());
    cfg.offline_alert = Duration::from_millis(1);
    let d = Daemon::new(cfg);
    round(&d).await;
    adb.set(vec![]);
    round(&d).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    round(&d).await;
    round(&d).await;
    let offline = Event::DeviceOffline { minutes: 0, name: Some("Pixel_9a".into()), now_using: None, wifi: false };
    assert_eq!(told(&d), [words(&offline, "Android")], "once");
    adb.set(vec![emulator("emulator-5554", "Pixel_9a", 2)]);
    round(&d).await;
    round(&d).await;
    let online = Event::DeviceOnline { minutes: 0, name: "Pixel_9a".into(), still_using: None };
    assert_eq!(told(&d), [words(&offline, "Android"), words(&online, "Pixel_9a")]);
    assert!(told(&d).iter().all(|(t, b)| !t.contains("emulator") && !b.contains("emulator")), "{:?}", told(&d));
    adb.finish().await;
}

/// A daemon on `adb` whose limit of a time away is a millisecond, `pinned` when given, `named` the device of a named
/// instance beside it when given, after rounds past that limit
async fn past_the_limit(root: &Path, adb: &FakeAdb, pinned: Option<&str>, named: Option<&str>) -> Arc<Daemon> {
    let mut cfg = config(root, adb.adb());
    cfg.offline_alert = Duration::from_millis(1);
    cfg.device = pinned.map(str::to_owned);
    if let Some(udid) = named {
        register_x(&cfg, udid);
    }
    let d = Daemon::new(cfg);
    round(&d).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    round(&d).await;
    round(&d).await;
    d
}

/// No device at all adb lists, past the limit: told as no device, once
#[tokio::test]
async fn no_device_at_all_is_told_as_no_device() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![]).await;
    let d = past_the_limit(tmp.path(), &adb, None, None).await;
    let none = Event::DeviceOffline { minutes: 0, name: None, now_using: None, wifi: false };
    assert_eq!(told(&d), [words(&none, "Android")]);
    adb.finish().await;
}

/// Devices there and none controlled (the phone pinned isn't there, an emulator is): not told as no device, but as
/// devices none of which is controlled, pointing to status and select, and never with the serial pinned
#[tokio::test]
async fn devices_present_but_none_controlled_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let d = past_the_limit(tmp.path(), &adb, Some("0A1B2C3D4E5F"), None).await;
    assert_eq!(d.snapshot().state, DeviceState::Absent);
    let uncontrolled = Event::Uncontrolled { minutes: 0, state: None };
    assert_eq!(told(&d), [words(&uncontrolled, "Android")], "once");
    let no_device = words(&Event::DeviceOffline { minutes: 0, name: None, now_using: None, wifi: false }, "Android");
    for lang in [ictl_l10n::Lang::Zh, ictl_l10n::Lang::En] {
        let (title, body) = ictl_l10n::with_lang(lang, || uncontrolled.title_body("Android"));
        let none = ictl_l10n::with_lang(lang, || {
            Event::DeviceOffline { minutes: 0, name: None, now_using: None, wifi: false }.title_body("Android")
        });
        assert_ne!((&title, &body), (&none.0, &none.1), "{lang:?}");
        assert!(body.contains("iphone-control status") && body.contains("iphone-control select"), "{lang:?}: {body}");
        assert!(!body.contains("USB"), "{lang:?}: not about the cable: {body}");
    }
    assert_ne!(told(&d)[0], no_device);
    for (title, body) in told(&d) {
        for serial in ["0A1B2C3D4E5F", "emulator-5554", "emulator:"] {
            assert!(!title.contains(serial) && !body.contains(serial), "{serial}: {title} / {body}");
        }
    }
    // controlled at last: told back, as after no device
    adb.set(vec![
        emulator("emulator-5554", "Pixel_9a", 1),
        FakeEndpoint::device("0A1B2C3D4E5F", 2)
            .prop("ro.serialno", "0A1B2C3D4E5F")
            .prop("ro.product.model", "Pixel 8a"),
    ]);
    round(&d).await;
    let online = Event::DeviceOnline { minutes: 0, name: "Pixel 8a".into(), still_using: None };
    assert_eq!(told(&d)[1..], [words(&online, "Pixel 8a")]);
    adb.finish().await;
}

/// The device pinned held by another instance: the state says whose, in the alert too
#[tokio::test]
async fn a_device_held_elsewhere_is_told_with_whose_it_is() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "A", 1)]).await;
    let cfg = config(tmp.path(), adb.adb());
    let _other = match lease::try_claim(&cfg.devices_dir(), &id("emulator:A"), &Holder::instance("other")).unwrap() {
        Claim::Got(l) => l,
        Claim::Held(_) => panic!("free"),
    };
    let d = past_the_limit(tmp.path(), &adb, Some("emulator:A"), None).await;
    let held = DeviceState::ClaimedElsewhere { by: "other".into() };
    assert_eq!(d.snapshot().state, held);
    let state = ictl_l10n::in_own_lang(|| held.describe());
    assert_eq!(told(&d), [words(&Event::Uncontrolled { minutes: 0, state: Some(state) }, "Android")]);
    adb.finish().await;
}

/// The default instance beside a named one waits for a selection by design: not told as no device, while the devices
/// work in the named instances
#[tokio::test]
async fn needs_selection_on_the_default_instance_is_not_told_as_no_device() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let d = past_the_limit(tmp.path(), &adb, None, Some("emulator:Other")).await;
    assert_eq!(d.snapshot().state, DeviceState::NeedsSelection);
    assert_eq!(told(&d), []);
    adb.finish().await;
}

/// A phone waiting for its USB debugging to be allowed is told so, and not also as no device
#[tokio::test]
async fn needs_trust_is_not_also_told_as_no_device() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![FakeEndpoint::unauthorized("0A1B2C3D4E5F")]).await;
    let d = past_the_limit(tmp.path(), &adb, None, None).await;
    assert_eq!(d.snapshot().state, DeviceState::NeedsTrust);
    assert_eq!(told(&d), [words(&Event::NeedsTrust, "Android")]);
    adb.finish().await;
}

/// The maintenance lease an update holds stops a start, and isn't the agent's failure
#[tokio::test]
async fn a_lease_failure_is_not_an_agent_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let starts = Arc::new(AtomicUsize::new(0));
    let d = Daemon::with_launch(config(tmp.path(), adb.adb()), failing("no agent", starts.clone()));
    let mut g = d.inner.lock().await;
    d.round(&mut g).await;
    // an update holds the maintenance lease (its directory made as the daemon makes it)
    drop(d.cfg.maintenance_shared().unwrap());
    let dir = d.cfg.maintenance_dir.clone().unwrap();
    let _update = ictl_fs::FileLock::try_lock_exclusive(&dir.join("maintenance.lock")).unwrap();
    d.supervise(&mut g).await;
    assert!(matches!(g.state, DeviceState::WdaStarting { last_error: Some(_) }), "{:?}", g.state);
    assert_eq!(starts.load(Ordering::SeqCst), 0, "not started");
    assert_eq!(g.alerts.agent, AgentWatch::default(), "nothing counted");
    drop(g);
    adb.finish().await;
}

/// A failed start counts toward [`Event::AgentDown`], kept across a reconnection of the device and forgotten with
/// another device
#[tokio::test]
async fn a_third_failed_start_tells_the_agent_is_down() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    let starts = Arc::new(AtomicUsize::new(0));
    let d = Daemon::with_launch(config(tmp.path(), adb.adb()), failing("no agent", starts.clone()));
    round(&d).await;
    woken(&d).await;
    // two starts failed before, on this device
    {
        let mut g = d.inner.lock().await;
        assert_eq!((g.alerts.agent.failed("first"), g.alerts.agent.failed("second")), (None, None));
    }
    // connected again: still counted
    adb.set(vec![]);
    round(&d).await;
    adb.set(vec![emulator("emulator-5554", "Pixel_9a", 2)]);
    round(&d).await;
    woken(&d).await;
    round(&d).await;
    assert_eq!(starts.load(Ordering::SeqCst), 2);
    let down = Event::AgentDown { why: "no agent".into() };
    assert_eq!(told(&d), [words(&down, "Pixel_9a")]);
    // another device: counted from none
    adb.set(vec![emulator("emulator-5556", "Other", 3)]);
    round(&d).await;
    assert_eq!(d.inner.lock().await.alerts.agent, AgentWatch::default());
    adb.finish().await;
}

/// The agent's error quotes the phone's serial (adb's "device '…' not found"): the state keeps it, the alert names the
/// phone instead
#[tokio::test]
async fn agent_down_tells_the_phone_by_name_not_its_serial() {
    let tmp = tempfile::tempdir().unwrap();
    let phone = FakeEndpoint::device("0A1B2C3D4E5F", 1)
        .prop("ro.serialno", "0A1B2C3D4E5F")
        .prop("ro.product.model", "Pixel 8a")
        .prop("ro.build.version.release", "16");
    let adb = FakeAdb::start(vec![phone]).await;
    let starts = Arc::new(AtomicUsize::new(0));
    let error = "device '0A1B2C3D4E5F' not found (nor emulator-5554)";
    let d = Daemon::with_launch(config(tmp.path(), adb.adb()), failing(error, starts.clone()));
    round(&d).await;
    woken(&d).await;
    {
        let mut g = d.inner.lock().await;
        assert_eq!((g.alerts.agent.failed("first"), g.alerts.agent.failed("second")), (None, None));
    }
    round(&d).await;
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    let told = told(&d);
    assert_eq!(told.len(), 1, "{told:?}");
    let (title, body) = &told[0];
    assert!(body.contains("device 'Pixel 8a' not found (nor Pixel 8a)"), "{body}");
    for serial in ["0A1B2C3D4E5F", "emulator-5554"] {
        assert!(!title.contains(serial) && !body.contains(serial), "{serial}: {title} / {body}");
    }
    let DeviceState::WdaStarting { last_error: Some(e) } = d.snapshot().state else { panic!("{:?}", d.snapshot()) };
    assert_eq!(e, error, "the state says it as it is");
    adb.finish().await;
}

#[tokio::test]
async fn the_status_answers_while_the_agent_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(vec![emulator("emulator-5554", "Pixel_9a", 1)]).await;
    // the start never ends
    let d = Daemon::new(config(tmp.path(), adb.adb()));
    round(&d).await;
    let status = tokio::time::timeout(
        Duration::from_secs(1),
        d.handle(Request::Status, std::time::Instant::now(), CallCtx::default()),
    )
    .await
    .expect("at once");
    assert!(matches!(status, Response::Text { .. }), "{status:?}");
    // and the rounds go on meanwhile, not starting another
    round(&d).await;
    assert_eq!(d.snapshot().state, DeviceState::WdaStarting { last_error: None });
    adb.finish().await;
}

mod display {
    use ictl_android::display::Display;
    use ictl_types::DisplayGeometry;

    use super::*;
    use crate::dispatch::tests::{self as rigs, Rig};

    const WM_SIZE: &str = "Physical size: 1080x2400\n";
    const WM_DENSITY: &str = "Physical density: 420\n";

    fn geometry(rotation: u16) -> DisplayGeometry {
        Display::parse(WM_SIZE, WM_DENSITY, rotation).unwrap().geometry()
    }

    async fn turn(r: &Rig, to: u16) {
        r.d.inner.lock().await.surface().expect("a device").fake().set_geometry(geometry(to));
    }

    #[tokio::test]
    async fn the_display_is_published_once_the_agent_is_ready() {
        let r = rigs::rig(rigs::device().with_geometry(geometry(0))).await;
        let shown = r.d.snapshot().display.expect("the agent is ready");
        assert_eq!(shown.id, "1080x2400@420r0");
        // dp: 1080 * 160 / 420 and 2400 * 160 / 420
        assert!((shown.width - 411.43).abs() < 0.01, "{}", shown.width);
        assert!((shown.height - 914.29).abs() < 0.01, "{}", shown.height);
        assert_eq!(shown.rotation, 0);
    }

    #[tokio::test]
    async fn no_agent_no_display() {
        let r = rigs::rig_with(None, DeviceState::WdaStarting { last_error: None }).await;
        assert_eq!(r.d.snapshot().display, None);
    }

    #[tokio::test]
    async fn an_agent_gone_takes_the_display_with_it() {
        let r = rigs::rig(rigs::device().with_geometry(geometry(0))).await;
        assert!(r.d.snapshot().display.is_some());
        let mut g = r.d.inner.lock().await;
        g.agent.reset();
        r.d.publish(&g);
        assert_eq!(r.d.snapshot().display, None);
    }

    #[tokio::test]
    async fn a_full_publish_keeps_the_display() {
        let r = rigs::rig(rigs::device().with_geometry(geometry(0))).await;
        let g = r.d.inner.lock().await;
        r.d.publish(&g);
        assert_eq!(r.d.snapshot().display.map(|d| d.id), Some("1080x2400@420r0".into()));
    }

    #[tokio::test]
    async fn a_rotation_read_republishes_the_display() {
        let r = rigs::rig(rigs::device().with_geometry(geometry(0))).await;
        assert_eq!(r.d.snapshot().display.map(|d| d.id), Some("1080x2400@420r0".into()));
        turn(&r, 90).await;
        let read = Request::ListElements { filter: Default::default(), limit: 10, max_age_ms: 0, keep_locked: false };
        r.call(read, CallCtx::default()).await;
        let shown = r.d.snapshot().display.expect("still there");
        assert_eq!((shown.id.as_str(), shown.rotation), ("2400x1080@420r90", 90));
        assert!((shown.width - 914.29).abs() < 0.01 && (shown.height - 411.43).abs() < 0.01, "{shown:?}");
    }
}
