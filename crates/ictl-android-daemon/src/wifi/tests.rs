//! `wifi on`, `wifi off` and `wifi list` against a fake adb server ([`crate::fake_adb`]): never the host's

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ictl_android::adb::AdbTarget;
use ictl_android::identity::DeviceId;
use ictl_android::wifi::IP_CMD;
use ictl_protocol::{Data, DeviceState, Request, Response, instance};

use super::records::{WifiRecord, WifiRecords};
use crate::core::{CallCtx, Daemon};
use crate::fake_adb::{FakeAdb, FakeEndpoint};
use crate::lease::{self, Claim, Holder};
use crate::{Config, supervise};

const PHONE: &str = "0A1B2C3D4E5F";
const OTHER: &str = "0B0B0B0B0B0B";
const WIFI: &str = "192.0.2.10:5555";
const OTHER_WIFI: &str = "192.0.2.11:5555";
const ON_WIFI: &str = "30: wlan0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500\n    inet 192.0.2.10/24 brd 192.0.2.255 scope global wlan0\n";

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

fn pixel(endpoint: FakeEndpoint, serial: &str) -> FakeEndpoint {
    endpoint.prop("ro.serialno", serial).prop("ro.product.model", "Pixel 8a").prop("ro.build.version.release", "16")
}

/// [`PHONE`] on the cable, on adb's transport `transport`, on Wi-Fi at [`WIFI`], adbd on USB only
fn phone_on_usb(transport: u64) -> FakeEndpoint {
    pixel(FakeEndpoint::device(PHONE, transport).on_usb(), PHONE).shell(IP_CMD, ON_WIFI)
}

/// The phone `serial` reached at `address`, on adb's transport `transport`
fn phone_on_wifi(serial: &str, address: &str, transport: u64) -> FakeEndpoint {
    pixel(FakeEndpoint::device(address, transport), serial)
}

fn emulator(serial: &str, avd: &str, transport: u64) -> FakeEndpoint {
    FakeEndpoint::device(serial, transport)
        .prop("ro.boot.qemu.avd_name", avd)
        .prop("ro.product.model", "sdk_gphone64_arm64")
        .prop("ro.build.version.release", "16")
}

fn phone() -> DeviceId {
    DeviceId::Real(PHONE.into())
}

fn on(serial: &str, transport: u64) -> AdbTarget {
    AdbTarget::Transport { id: transport, serial: serial.into() }
}

fn remember(cfg: &Config, id: &str, address: &str) {
    let record = WifiRecord { id: id.into(), address: address.into(), enabled_at: 1_800_000_000 };
    WifiRecords::new(cfg.wifi_dir()).save(&record).unwrap();
}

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

struct Setup {
    _tmp: tempfile::TempDir,
    adb: FakeAdb,
    d: Arc<Daemon>,
    targets: Arc<std::sync::Mutex<Vec<AdbTarget>>>,
}

/// A fake adb server listing `endpoints` (connecting to [`WIFI`] reaches [`PHONE`] on transport 2), and a daemon of
/// the config `edit` leaves after one round
async fn setup_with(endpoints: Vec<FakeEndpoint>, edit: impl FnOnce(&mut Config)) -> Setup {
    setup_reaching(endpoints, Ok(phone_on_wifi(PHONE, WIFI, 2)), edit).await
}

/// [`setup_with`], connecting to [`WIFI`] giving `wifi`
async fn setup_reaching(
    endpoints: Vec<FakeEndpoint>,
    wifi: Result<FakeEndpoint, String>,
    edit: impl FnOnce(&mut Config),
) -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let adb = FakeAdb::start(endpoints).await;
    adb.on_connect(WIFI, wifi);
    let mut cfg = config(tmp.path(), adb.adb());
    edit(&mut cfg);
    let (launch, targets) = recording();
    let d = Daemon::with_launch(cfg, launch);
    assert!(d.clone().tick().await, "the round ran");
    Setup { _tmp: tmp, adb, d, targets }
}

async fn setup(endpoints: Vec<FakeEndpoint>) -> Setup {
    setup_with(endpoints, |_| {}).await
}

impl Setup {
    async fn call(&self, req: Request) -> Result<String, String> {
        match ictl_l10n::scope(ictl_l10n::Lang::En, self.d.handle(req, Instant::now(), CallCtx::default())).await {
            Response::Text { text, .. } => Ok(text),
            Response::Error { message, .. } => Err(message),
            other => panic!("{other:?}"),
        }
    }

    async fn wifi(&self, device: Option<&str>, on: bool) -> Result<String, String> {
        self.call(Request::Wifi { udid: device.map(str::to_owned), on }).await
    }

    async fn round(&self) {
        assert!(self.d.clone().tick().await, "the round ran");
    }

    fn record(&self) -> Option<WifiRecord> {
        self.d.wifi.get(&phone())
    }

    /// Nothing reached the phone's adbd or adb's connections
    fn nothing_sent(&self) {
        assert!(self.adb.services().is_empty(), "{:?}", self.adb.services());
        assert!(self.adb.hosts().is_empty(), "{:?}", self.adb.hosts());
    }

    async fn finish(self) {
        drop(self.d);
        self.adb.finish().await;
    }
}

#[tokio::test]
async fn wifi_on_turns_on_tcpip_connects_and_saves_the_record() {
    let s = setup(vec![phone_on_usb(1)]).await;
    let text = s.wifi(Some(PHONE), true).await.unwrap();
    assert_eq!(
        text,
        "Enabled Wi-Fi control for Pixel 8a (Pixel 8a Android 16, 0A1B2C3D4E5F), at 192.0.2.10:5555. You can unplug \
         the cable.\n\
         adb tcpip opens port 5555 on the LAN, unencrypted (the RSA key you allowed is still needed). Use it on a \
         trusted network only; turn it off with iphone-control wifi off.\n\
         If the phone restarts or changes network, plug it in by USB once and the daemon turns it back on."
    );
    assert_eq!(s.adb.services(), ["tcpip:5555"]);
    assert_eq!(s.adb.hosts(), [format!("host:connect:{WIFI}")]);
    let record = s.record().expect("remembered");
    assert_eq!((record.id.as_str(), record.address.as_str()), (PHONE, WIFI));
    assert!(record.enabled_at > 1_700_000_000, "when: {}", record.enabled_at);
    s.finish().await;
}

/// One group in brackets, the phone's: the address follows it in words
#[tokio::test]
async fn wifi_on_in_chinese_gives_the_address_after_the_phone() {
    let s = setup(vec![phone_on_usb(1)]).await;
    let req = Request::Wifi { udid: Some(PHONE.into()), on: true };
    let r = ictl_l10n::scope(ictl_l10n::Lang::Zh, s.d.handle(req, Instant::now(), CallCtx::default())).await;
    let Response::Text { text, .. } = r else { panic!("{r:?}") };
    let first = text.lines().next().unwrap();
    assert!(first.starts_with("已打开 Pixel 8a"), "{first}");
    assert!(first.ends_with(" 的 Wi-Fi 控制，地址 192.0.2.10:5555，可以拔线了。"), "{first}");
    assert_eq!(first.matches(['(', '（']).count(), 1, "{first}");
    s.finish().await;
}

#[tokio::test]
async fn wifi_on_skips_tcpip_when_the_phone_is_already_on_5555() {
    let s = setup(vec![phone_on_usb(1).prop("service.adb.tcp.port", "5555")]).await;
    let text = s.wifi(None, true).await.unwrap();
    assert!(text.contains(WIFI), "{text}");
    assert!(s.adb.services().is_empty(), "{:?}", s.adb.services());
    assert_eq!(s.record().map(|r| r.address), Some(WIFI.into()));
    s.finish().await;
}

#[tokio::test]
async fn wifi_on_refuses_a_phone_off_wifi() {
    let off_wifi =
        pixel(FakeEndpoint::device(PHONE, 1).on_usb(), PHONE).shell(IP_CMD, "Device \"wlan0\" does not exist.\n");
    let s = setup(vec![off_wifi]).await;
    let e = s.wifi(Some(PHONE), true).await.unwrap_err();
    assert_eq!(e, "The phone isn't on Wi-Fi (no address on wlan0): connect it to a Wi-Fi network and try again");
    assert_eq!(s.record(), None);
    s.nothing_sent();
    s.finish().await;
}

#[tokio::test]
async fn wifi_on_refuses_another_phone_at_that_address() {
    let s = setup(vec![phone_on_usb(1).prop("service.adb.tcp.port", "5555")]).await;
    s.adb.on_connect(WIFI, Ok(phone_on_wifi("0F0F0F0F0F0F", WIFI, 2)));
    let e = s.wifi(Some(PHONE), true).await.unwrap_err();
    assert_eq!(
        e,
        "Another device answers at 192.0.2.10:5555 (0F0F0F0F0F0F, not 0A1B2C3D4E5F) and was disconnected: check the \
         phone's Wi-Fi and retry"
    );
    assert_eq!(s.adb.hosts(), [format!("host:connect:{WIFI}"), format!("host:disconnect:{WIFI}")]);
    let listed = s.adb.adb().devices().await.unwrap();
    assert!(listed.iter().all(|e| e.serial != WIFI), "no longer connected: {listed:?}");
    assert_eq!(s.record(), None);
    assert!(s.adb.services().is_empty(), "the port was open before: left so");
    s.finish().await;
}

const MISMATCH: &str = "Another device answers at 192.0.2.10:5555 (0F0F0F0F0F0F, not 0A1B2C3D4E5F) and was \
                        disconnected: check the phone's Wi-Fi and retry";

#[tokio::test]
async fn a_failed_wifi_on_closes_the_port_it_opened() {
    let s = setup(vec![phone_on_usb(1)]).await;
    s.adb.on_connect(WIFI, Ok(phone_on_wifi("0F0F0F0F0F0F", WIFI, 2)));
    let e = s.wifi(Some(PHONE), true).await.unwrap_err();
    assert_eq!(e, MISMATCH);
    assert_eq!(s.adb.services(), ["tcpip:5555", "usb:"]);
    assert_eq!(s.record(), None);
    s.finish().await;
}

#[tokio::test]
async fn a_port_that_cant_be_closed_is_said_to_stay_open() {
    let s = setup(vec![phone_on_usb(1).refuses("usb:")]).await;
    s.adb.on_connect(WIFI, Ok(phone_on_wifi("0F0F0F0F0F0F", WIFI, 2)));
    let e = s.wifi(Some(PHONE), true).await.unwrap_err();
    assert_eq!(
        e,
        format!("{MISMATCH}\nPort 5555 on the phone stays open until iphone-control wifi off or its next reboot.")
    );
    assert_eq!(s.adb.services(), ["tcpip:5555", "usb:"]);
    s.finish().await;
}

/// [`phone_on_usb`] whose `tcpip:5555` stream is cut as adbd restarts, the phone back on the cable on transport 3 as
/// `then` makes it
fn cut_by_tcpip(then: impl FnOnce(FakeEndpoint) -> FakeEndpoint) -> FakeEndpoint {
    phone_on_usb(1).cut("tcpip:5555", Some(then(phone_on_usb(3))))
}

/// `tcpip:` failed but adbd did restart on port 5555: carried on as a port opened here, so Wi-Fi is turned on
#[tokio::test]
async fn a_tcpip_error_after_adbd_restarted_on_5555_carries_on() {
    let s = setup(vec![cut_by_tcpip(|p| p.prop("service.adb.tcp.port", "5555"))]).await;
    let text = s.wifi(Some(PHONE), true).await.unwrap();
    assert!(text.starts_with("Enabled Wi-Fi control for"), "{text}");
    assert_eq!(s.adb.services(), ["tcpip:5555"]);
    assert_eq!(s.record().map(|r| r.address), Some(WIFI.into()));
    s.finish().await;
}

/// ... and a step that fails after it closes the port again, as for any port opened here
#[tokio::test]
async fn a_tcpip_error_after_adbd_restarted_on_5555_closes_the_port_when_what_follows_fails() {
    let s = setup(vec![cut_by_tcpip(|p| p.prop("service.adb.tcp.port", "5555"))]).await;
    s.adb.on_connect(WIFI, Ok(phone_on_wifi("0F0F0F0F0F0F", WIFI, 2)));
    let e = s.wifi(Some(PHONE), true).await.unwrap_err();
    assert_eq!(e, MISMATCH);
    assert_eq!(s.adb.services(), ["tcpip:5555", "usb:"]);
    assert_eq!(s.record(), None);
    s.finish().await;
}

/// `tcpip:` failed and the phone's port can't be read after it: said that port 5555 may stay open
#[tokio::test]
async fn a_tcpip_error_with_the_port_unreadable_says_it_may_stay_open() {
    let s = setup(vec![cut_by_tcpip(FakeEndpoint::props_fail)]).await;
    let e = s.wifi(Some(PHONE), true).await.unwrap_err();
    assert_eq!(
        e,
        "Couldn't have the phone accept adb on port 5555: adb: \nPort 5555 on the phone may stay open until iphone-control \
         wifi off or its next reboot."
    );
    assert_eq!(s.adb.services(), ["tcpip:5555"]);
    assert!(s.adb.hosts().is_empty(), "{:?}", s.adb.hosts());
    assert_eq!(s.record(), None);
    s.finish().await;
}

/// `tcpip:` refused and the phone still on USB only: the error alone, nothing said of a port that isn't open
#[tokio::test]
async fn a_refused_tcpip_on_a_phone_still_on_usb_is_the_error_alone() {
    let s = setup(vec![phone_on_usb(1).refuses("tcpip:5555")]).await;
    let e = s.wifi(Some(PHONE), true).await.unwrap_err();
    assert_eq!(e, "Couldn't have the phone accept adb on port 5555: adb: closed");
    assert_eq!(s.adb.services(), ["tcpip:5555"]);
    assert_eq!(s.record(), None);
    s.finish().await;
}

#[tokio::test]
async fn wifi_on_refuses_an_emulator() {
    let s = setup(vec![emulator("emulator-5554", "ictl-ci", 1)]).await;
    for query in [Some("emulator:ictl-ci"), None] {
        let e = s.wifi(query, true).await.unwrap_err();
        assert_eq!(
            e,
            "Wi-Fi control is for phones: an emulator (emulator:ictl-ci) is reached through this computer's adb already"
        );
    }
    s.nothing_sent();
    assert!(s.d.wifi.load_all().is_empty());
    s.finish().await;
}

#[tokio::test]
async fn wifi_on_restarts_the_agent_on_wifi() {
    let s = setup(vec![phone_on_usb(1)]).await;
    assert_eq!(*s.targets.lock().unwrap(), [on(PHONE, 1)], "started on the cable");
    let endpoint = s.d.snapshot().endpoint_id;
    s.wifi(None, true).await.unwrap();
    {
        let g = s.d.inner.lock().await;
        let current = g.current.as_ref().unwrap();
        assert_eq!((current.serial.as_str(), current.transport_id), (WIFI, Some(2)), "the agent's connection");
        assert_eq!(current.read_target(), on(PHONE, 1), "reads stay on the cable");
    }
    let snapshot = s.d.snapshot();
    assert_eq!(snapshot.state, DeviceState::WdaStarting { last_error: None });
    assert_ne!(snapshot.endpoint_id, endpoint, "another connection");
    s.round().await;
    assert_eq!(*s.targets.lock().unwrap(), [on(PHONE, 1), on(WIFI, 2)], "started again on Wi-Fi");
    s.finish().await;
}

#[tokio::test]
async fn wifi_on_again_keeps_an_agent_already_on_wifi() {
    let on_5555 = phone_on_usb(1).prop("service.adb.tcp.port", "5555");
    let s = setup_with(vec![on_5555, phone_on_wifi(PHONE, WIFI, 2)], |cfg| remember(cfg, PHONE, WIFI)).await;
    assert_eq!(*s.targets.lock().unwrap(), [on(WIFI, 2)], "started on Wi-Fi");
    let endpoint = s.d.snapshot().endpoint_id;
    s.wifi(None, true).await.unwrap();
    s.round().await;
    assert_eq!(*s.targets.lock().unwrap(), [on(WIFI, 2)], "not started again");
    assert_eq!(s.d.snapshot().endpoint_id, endpoint);
    assert!(s.adb.services().is_empty());
    s.finish().await;
}

#[tokio::test]
async fn wifi_on_on_a_pinned_instance_refuses_another_device() {
    let s = setup_with(vec![phone_on_usb(1)], |cfg| cfg.device = Some(PHONE.into())).await;
    let e = s.wifi(Some(OTHER), true).await.unwrap_err();
    assert_eq!(e, "This instance is pinned to 0A1B2C3D4E5F and cannot change Wi-Fi control for 0B0B0B0B0B0B");
    s.nothing_sent();
    s.finish().await;
}

/// The lease of `id`, taken by the instance `by`
fn hold(cfg: &Config, id: &str, by: &str) -> lease::Lease {
    match lease::try_claim(&cfg.devices_dir(), &DeviceId::Real(id.into()), &Holder::instance(by)).unwrap() {
        Claim::Got(l) => l,
        Claim::Held(_) => panic!("free"),
    }
}

#[tokio::test]
async fn wifi_on_refuses_a_device_held_by_another_instance() {
    let mut held = None;
    let s = setup_with(vec![phone_on_usb(1)], |cfg| held = Some(hold(cfg, PHONE, "qa2"))).await;
    assert_eq!(s.d.snapshot().device, None, "not controlled here");
    let e = s.wifi(Some(PHONE), true).await.unwrap_err();
    assert!(e.contains("qa2"), "{e}");
    assert_eq!(
        e,
        "Pixel 8a (Pixel 8a Android 16, 0A1B2C3D4E5F) is controlled by the instance qa2; change its Wi-Fi control from \
         that instance"
    );
    s.nothing_sent();
    drop(held);
    s.finish().await;
}

#[tokio::test]
async fn wifi_off_removes_the_record_disconnects_and_closes_the_port() {
    let s = setup_with(vec![phone_on_usb(1), phone_on_wifi(PHONE, WIFI, 2)], |cfg| remember(cfg, PHONE, WIFI)).await;
    assert!(s.record().is_some());
    let text = s.wifi(None, false).await.unwrap();
    assert_eq!(text, "Disabled Wi-Fi control for Pixel 8a (Pixel 8a Android 16, 0A1B2C3D4E5F)");
    assert_eq!(s.adb.services(), ["usb:"]);
    assert_eq!(s.adb.hosts(), [format!("host:disconnect:{WIFI}")]);
    assert_eq!(s.record(), None);
    s.finish().await;
}

#[tokio::test]
async fn wifi_off_over_wifi_alone_says_the_phone_is_offline_now() {
    let s = setup_with(vec![phone_on_wifi(PHONE, WIFI, 2)], |cfg| {
        remember(cfg, PHONE, WIFI);
        cfg.offline_alert = Duration::from_millis(1);
    })
    .await;
    assert_eq!(s.d.snapshot().device.map(|d| d.udid), Some(PHONE.into()));
    let text = s.wifi(Some(PHONE), false).await.unwrap();
    assert_eq!(
        text,
        "Disabled Wi-Fi control for Pixel 8a (Pixel 8a Android 16, 0A1B2C3D4E5F)\n\
         It was controlled over Wi-Fi only, so it is offline now; plug it in by USB to control it again."
    );
    assert_eq!(s.adb.services(), ["usb:"], "closed over Wi-Fi, before the address went");
    assert_eq!(s.adb.hosts(), [format!("host:disconnect:{WIFI}")]);
    // let go of at once, as the iOS daemon does
    assert_eq!(s.d.snapshot().device, None);
    assert!(s.d.inner.lock().await.current.is_none());
    // a cut the user made: no "offline" alert follows, however long it stays away
    s.round().await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    s.round().await;
    let told = s.d.told.lock().unwrap().clone();
    assert!(told.is_empty(), "{told:?}");
    s.finish().await;
}

#[tokio::test]
async fn wifi_off_of_an_offline_phone_returns_at_once() {
    // not reachable at its address either: the round's reconnection fails
    let refused = Err(format!("failed to connect to '{WIFI}': Connection refused"));
    let s = setup_reaching(Vec::new(), refused, |cfg| remember(cfg, PHONE, WIFI)).await;
    let started = Instant::now();
    let text = s.wifi(Some(PHONE), false).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    assert_eq!(text, "Disabled Wi-Fi control for 0A1B2C3D4E5F\nPort 5555 on the phone closes at its next reboot.");
    assert_eq!(s.record(), None);
    assert!(s.adb.services().is_empty());
    // the only phone remembered, named or not
    remember(&s.d.cfg, PHONE, WIFI);
    assert!(s.wifi(None, false).await.is_ok());
    assert_eq!(s.record(), None);
    s.finish().await;
}

#[tokio::test]
async fn wifi_list_shows_each_record_and_its_state() {
    let s = setup(vec![phone_on_usb(1)]).await;
    assert_eq!(s.call(Request::WifiList).await.unwrap(), "Wi-Fi control is off for all devices");
    remember(&s.d.cfg, PHONE, WIFI);
    remember(&s.d.cfg, OTHER, OTHER_WIFI);
    s.adb.on_connect(OTHER_WIFI, Err(format!("failed to connect to '{OTHER_WIFI}': Connection refused")));
    s.adb.set(vec![phone_on_usb(1), phone_on_wifi(PHONE, WIFI, 2)]);
    s.round().await;
    let text = s.call(Request::WifiList).await.unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    lines.sort_unstable();
    assert_eq!(
        lines,
        ["0A1B2C3D4E5F · 192.0.2.10:5555 · connected over Wi-Fi", "0B0B0B0B0B0B · 192.0.2.11:5555 · not reachable"]
    );
    // another instance's phone: said whose
    let held = hold(&s.d.cfg, OTHER, "qa2");
    let text = s.call(Request::WifiList).await.unwrap();
    assert!(text.lines().any(|l| l == "0B0B0B0B0B0B · 192.0.2.11:5555 · held by the instance qa2"), "{text}");
    drop(held);
    s.finish().await;
}

#[tokio::test]
async fn devices_mentions_ignored_wifi_connections() {
    let s = setup(vec![phone_on_usb(1), phone_on_wifi(PHONE, WIFI, 2)]).await;
    let text = match s.call(Request::ListDevices { links: false }).await {
        Ok(text) => text,
        Err(e) => panic!("{e}"),
    };
    assert_eq!(
        text.lines().last(),
        Some(
            "Ignored network connections not turned on with wifi on: 192.0.2.10:5555; to control the phone over \
             Wi-Fi, plug it in by USB and run iphone-control wifi on"
        ),
        "{text}"
    );
    // a phone on that connection alone: none connected, and the connection named
    s.adb.set(vec![phone_on_wifi(PHONE, WIFI, 2)]);
    s.round().await;
    let d = s.d.inner.lock().await;
    let (text, data) = ictl_l10n::with_lang(ictl_l10n::Lang::En, || s.d.list_devices_text(&d, true));
    drop(d);
    assert!(text.starts_with("No device connected\nIgnored network connections"), "{text}");
    assert!(matches!(data, Some(Data::Devices { devices }) if devices.is_empty()));
    s.finish().await;
}
