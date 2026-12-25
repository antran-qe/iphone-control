//! Finding the Android devices adb reaches, choosing the one this daemon controls, and describing them.
//!
//! Every adb request made here is bounded ([`ADB_TIMEOUT`]): an adb server that accepts and then says nothing must
//! not hold up the supervision round.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::time::Duration;

use ictl_android::adb::{Adb, AdbError, Endpoint, EndpointState};
use ictl_android::identity::{self, Device, DeviceId};
use ictl_android::wifi::is_network_serial;
use ictl_protocol::{DeviceInfo, Link, ListedDevice};

use crate::wifi::records::WifiRecord;

/// The longest one adb request may take here (the device list, one device's properties, starting to watch)
pub const ADB_TIMEOUT: Duration = Duration::from_secs(5);

const MODEL_PROP: &str = "ro.product.model";
const RELEASE_PROP: &str = "ro.build.version.release";

/// The device this round controls, as [`pick`] chooses it
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    Device(DeviceId),
    /// No device to control
    Waiting,
    /// The default instance beside named ones, with no device selected and none controlled
    NeedsSelection,
    /// The device pinned or selected isn't there
    Offline(DeviceId),
}

/// The device to control among those `found`.
///
/// - `pinned` (`IPHONE_UDID`): that one and no other; not there, [`Pick::Offline`].
/// - Else `selected` (saved), the same way; one `reserved` by another instance (a named one has it or is getting it,
///   [`crate::registry::reservations`]) is not, [`Pick::NeedsSelection`].
/// - Else `restricted` (the default instance beside named ones, [`crate::registry::restricted`]): only the one
///   controlled now (`current`) while it is there, else [`Pick::NeedsSelection`].
/// - Else, `wait_for` (a Wi-Fi phone controlled a moment ago, `Keeper::recent`) while it isn't
///   there: [`Pick::Offline`], no other device taken meanwhile.
/// - Else the one controlled now while it is there, else the first one found.
pub fn pick(
    found: &[Device],
    pinned: Option<&str>,
    selected: Option<&str>,
    current: Option<&DeviceId>,
    restricted: bool,
    reserved: &dyn Fn(&DeviceId) -> bool,
    wait_for: Option<&DeviceId>,
) -> Pick {
    let present = |id: &DeviceId| found.iter().any(|d| &d.id == id);
    if let Some(fixed) = pinned.or(selected) {
        return match DeviceId::parse(fixed.trim()) {
            // a selection of a device another instance has isn't this one's to control: another one is to be selected
            Some(id) if pinned.is_none() && reserved(&id) => Pick::NeedsSelection,
            Some(id) if present(&id) => Pick::Device(id),
            Some(id) => Pick::Offline(id),
            // nothing that names a device: none other is taken in its place
            None => Pick::Waiting,
        };
    }
    if let Some(id) = wait_for.filter(|id| !present(id)) {
        return Pick::Offline(id.clone());
    }
    let kept = current.filter(|c| present(c)).cloned();
    if restricted {
        return kept.map_or(Pick::NeedsSelection, Pick::Device);
    }
    match kept.or_else(|| found.first().map(|d| d.id.clone())) {
        Some(id) => Pick::Device(id),
        None => Pick::Waiting,
    }
}

/// What adb reaches now
#[derive(Debug, Clone, Default)]
pub struct Found {
    /// The devices that can be used, in the order adb lists them ([`identity::group`])
    pub devices: Vec<Device>,
    /// Each device's system properties
    pub props: BTreeMap<DeviceId, BTreeMap<String, String>>,
    /// What adb lists that can't be used now (not authorized, offline, ...)
    pub unusable: Vec<Endpoint>,
    /// What could not be told apart or read ([`identity::group`])
    pub warnings: Vec<String>,
    /// The network connections `admit_network` dropped, by serial, for `devices` to mention. Never in `warnings`
    /// or a state's reason, so no alert carries an address
    pub ignored_wifi: Vec<String>,
    /// The network connections whose device couldn't be read, each with its warning: in `warnings` once
    /// `admit_network` admits it, else dropped with it
    pub unread_network: Vec<(String, String)>,
}

impl Found {
    /// The device `id`, as found
    pub fn device(&self, id: &DeviceId) -> Option<&Device> {
        self.devices.iter().find(|d| &d.id == id)
    }

    /// The device `id` described ([`device_info`])
    pub fn info(&self, id: &DeviceId) -> DeviceInfo {
        device_info(id, self.props.get(id).unwrap_or(&BTreeMap::new()))
    }
}

/// The properties read of each endpoint (by serial and adb's transport id, which is new at every connection), so a
/// device isn't asked again every round. An endpoint adb lists without a transport id isn't kept
pub type PropsCache = HashMap<(String, Option<u64>), BTreeMap<String, String>>;

/// `request`, given up after `limit` (an I/O error of kind `TimedOut`)
pub(crate) async fn within<T>(
    limit: Duration,
    request: impl Future<Output = Result<T, AdbError>>,
) -> Result<T, AdbError> {
    tokio::time::timeout(limit, request)
        .await
        .unwrap_or_else(|_| Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into()))
}

/// Every device adb reaches now, its properties read (once per connection, `cache`). Fails only when the list itself
/// can't be had; a device whose properties can't be read is left out with a warning
pub async fn discover(adb: &Adb, cache: &mut PropsCache) -> Result<Found, AdbError> {
    discover_within(adb, cache, ADB_TIMEOUT).await
}

pub(crate) async fn discover_within(adb: &Adb, cache: &mut PropsCache, limit: Duration) -> Result<Found, AdbError> {
    let endpoints = within(limit, adb.devices()).await?;
    let mut fresh = PropsCache::new();
    let mut usable = Vec::new();
    let mut unusable = Vec::new();
    let mut props = BTreeMap::new();
    for endpoint in endpoints {
        if endpoint.state != EndpointState::Device {
            unusable.push(endpoint);
            continue;
        }
        // without adb's transport id, the serial alone doesn't say it is the same connection (an emulator's port
        // may now be another AVD's): read every time. They are read on the transport id when there is one, so what
        // is kept under it is that connection's
        let key = endpoint.transport_id.map(|t| (endpoint.serial.clone(), Some(t)));
        let read = match key.as_ref().and_then(|k| cache.remove(k)) {
            Some(p) => Ok(p),
            None => within(limit, adb.getprops(&endpoint)).await.map_err(|e| e.to_string()),
        };
        let id = read.as_ref().map_err(Clone::clone).and_then(|p| identity::device_id(p, &endpoint.serial));
        if let (Ok(p), Ok(id)) = (read, &id) {
            if let Some(key) = key {
                fresh.insert(key, p.clone());
            }
            props.insert(id.clone(), p);
        }
        usable.push((endpoint, id));
    }
    // what is no longer connected is forgotten
    *cache = fresh;
    // whether a network connection whose device can't be read is warned of is `admit_network`'s to say
    let (unread, usable): (Vec<_>, Vec<_>) =
        usable.into_iter().partition(|(e, id)| id.is_err() && is_network_serial(&e.serial));
    let unread_network = unread
        .into_iter()
        .flat_map(|(e, id)| {
            let serial = e.serial.clone();
            identity::group(vec![(e, id)]).1.into_iter().map(move |w| (serial.clone(), w))
        })
        .collect();
    let (devices, warnings) = identity::group(usable);
    props.retain(|id, _| devices.iter().any(|d| &d.id == id));
    Ok(Found { devices, props, unusable, warnings, ignored_wifi: Vec::new(), unread_network })
}

fn prop(props: &BTreeMap<String, String>, key: &str) -> String {
    props.get(key).map(|v| v.trim().to_owned()).unwrap_or_default()
}

/// The device `id` as the protocol describes a device: its name is the AVD's for an emulator, else the model
pub fn device_info(id: &DeviceId, props: &BTreeMap<String, String>) -> DeviceInfo {
    let model = prop(props, MODEL_PROP);
    let name = match id {
        DeviceId::Emulator(avd) => avd.clone(),
        DeviceId::Real(_) => model.clone(),
    };
    DeviceInfo { udid: id.to_string(), name, product_type: model, product_version: prop(props, RELEASE_PROP) }
}

/// A device for people: `Pixel_9a (sdk_gphone64_arm64 Android 16, emulator:Pixel_9a)`, the same as the iOS daemon's
/// (`ictl-daemon/src/core.rs` `device_label`) with Android in place of iOS
pub fn device_label(i: &DeviceInfo) -> String {
    if i.name.is_empty() && i.product_type.is_empty() {
        i.udid.clone()
    } else {
        let (name, model, version, udid) = (&i.name, &i.product_type, &i.product_version, &i.udid);
        ictl_l10n::trf!("{name}({model} Android {version},{udid})", "{name} ({model} Android {version}, {udid})")
    }
}

/// How the device is reached through `endpoint`: `emulator`, `wifi` (a network address, `ip:port` or a paired
/// wireless debugging service) or `usb`
fn link_name(id: &DeviceId, endpoint: &Endpoint) -> &'static str {
    let network = endpoint.serial.contains(':') || endpoint.serial.contains("._adb-tls-");
    match id {
        DeviceId::Emulator(_) => "emulator",
        DeviceId::Real(_) if endpoint.usb || !network => "usb",
        DeviceId::Real(_) => "wifi",
    }
}

/// Every way the device is reached, a cable first, each once (`ListedDevice::links`)
pub fn links(device: &Device) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in &device.endpoints {
        let name = link_name(&device.id, e);
        if !out.iter().any(|l| l == name) {
            out.push(name.to_owned());
        }
    }
    out
}

/// How the snapshot says the device `id` is reached through `endpoint` ([`link_name`]); `None` for an emulator
pub(crate) fn wire_link(id: &DeviceId, endpoint: &Endpoint) -> Option<Link> {
    match link_name(id, endpoint) {
        "usb" => Some(Link::Usb),
        "wifi" => Some(Link::Wifi),
        _ => None,
    }
}

/// The links the snapshot can carry ([`Link`] has no emulator: an emulator has none)
pub fn wire_links(device: &Device) -> Vec<Link> {
    links(device)
        .iter()
        .filter_map(|l| match l.as_str() {
            "usb" => Some(Link::Usb),
            "wifi" => Some(Link::Wifi),
            _ => None,
        })
        .collect()
}

/// Keep of what adb lists on the network only what was turned on here: a phone's `ip:port` endpoint counts when a
/// record names that phone and that address (a phone left in `tcpip` mode, or connected by hand, doesn't). Paired
/// wireless debugging services (`_adb-tls-`) are the user's own doing and stay, and so does a loopback address
/// (`127.0.0.0/8`, `[::1]`, `localhost`: WSA, Genymotion, redroid, which no cable can turn on). A phone left with no
/// endpoint is gone; emulators are never touched. What adb lists on the network that can't be used (offline, not
/// authorized), or whose device can't be read ([`Found::unread_network`]), counts only when a record names its
/// address: a stale connection no one turned on drives no state, reason, warning or alert. What is dropped is in
/// [`Found::ignored_wifi`]. Returns the remembered addresses adb lists as another phone's than the record's (the
/// address given to another phone): dropped too, for the keeper to disconnect
pub(crate) fn admit_network(found: &mut Found, records: &[WifiRecord]) -> Vec<String> {
    let mut ignored = Vec::new();
    let mut taken = Vec::new();
    let unmanaged = |serial: &str| !is_network_serial(serial) || is_loopback(serial);
    for device in &mut found.devices {
        let DeviceId::Real(_) = device.id else { continue };
        let id = device.id.to_string();
        device.endpoints.retain(|e| {
            let admitted = unmanaged(&e.serial) || records.iter().any(|r| r.id == id && r.address == e.serial);
            if !admitted {
                ignored.push(e.serial.clone());
                if records.iter().any(|r| r.address == e.serial) {
                    taken.push(e.serial.clone());
                }
            }
            admitted
        });
    }
    let gone: Vec<DeviceId> = found.devices.iter().filter(|d| d.endpoints.is_empty()).map(|d| d.id.clone()).collect();
    found.devices.retain(|d| !d.endpoints.is_empty());
    for id in gone {
        found.props.remove(&id);
    }
    // whose it is can't be read on an endpoint that can't be used: the address alone says it was turned on
    found.unusable.retain(|e| {
        let admitted = unmanaged(&e.serial) || records.iter().any(|r| r.address == e.serial);
        if !admitted {
            ignored.push(e.serial.clone());
        }
        admitted
    });
    for (serial, warning) in std::mem::take(&mut found.unread_network) {
        if unmanaged(&serial) || records.iter().any(|r| r.address == serial) {
            found.warnings.push(warning);
        } else if !ignored.contains(&serial) {
            ignored.push(serial);
        }
    }
    found.ignored_wifi.extend(ignored);
    taken
}

/// Whether the network serial `serial` (`host:port`) is on this computer: `127.0.0.0/8`, `[::1]` or `localhost`
fn is_loopback(serial: &str) -> bool {
    let Some((host, _)) = serial.rsplit_once(':') else { return false };
    let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// The endpoint the agent runs on: `keep` (serial and adb's transport id) while that connection is still listed, so
/// it isn't moved for nothing; else the Wi-Fi one `wifi` names; else the first, a cable
pub(crate) fn agent_endpoint<'a>(
    device: &'a Device,
    wifi: Option<&WifiRecord>,
    keep: Option<(&str, Option<u64>)>,
) -> &'a Endpoint {
    keep.and_then(|(serial, transport)| {
        device.endpoints.iter().find(|e| e.serial == serial && (transport.is_none() || e.transport_id == transport))
    })
    .or_else(|| wifi.and_then(|w| device.endpoints.iter().find(|e| e.serial == w.address)))
    .unwrap_or(&device.endpoints[0])
}

/// Where reads go: the cable, when there is one
pub(crate) fn read_endpoint(device: &Device) -> Option<&Endpoint> {
    device.endpoints.iter().find(|e| e.usb)
}

/// The device as `ListDevices` lists it
pub fn listed_device(device: &Device, info: &DeviceInfo) -> ListedDevice {
    ListedDevice { udid: info.udid.clone(), name: info.name.clone(), links: links(device) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_adb::{FakeAdb, FakeEndpoint};

    fn emulator(avd: &str, serial: &str) -> Device {
        Device {
            id: DeviceId::Emulator(avd.into()),
            endpoints: vec![Endpoint {
                serial: serial.into(),
                state: EndpointState::Device,
                transport_id: Some(1),
                model: None,
                usb: false,
            }],
        }
    }

    fn real(serial: &str, endpoints: &[(&str, bool)]) -> Device {
        Device {
            id: DeviceId::Real(serial.into()),
            endpoints: endpoints
                .iter()
                .map(|&(s, usb)| Endpoint {
                    serial: s.into(),
                    state: EndpointState::Device,
                    transport_id: None,
                    model: None,
                    usb,
                })
                .collect(),
        }
    }

    fn id(text: &str) -> DeviceId {
        DeviceId::parse(text).unwrap()
    }

    /// No device reserved by another instance
    fn free(_: &DeviceId) -> bool {
        false
    }

    #[test]
    fn pick_pinned_never_falls_back() {
        let found = [emulator("B", "emulator-5554")];
        assert_eq!(pick(&found, Some("emulator:A"), None, None, false, &free, None), Pick::Offline(id("emulator:A")));
        // nor to the device held, nor when the instance is restricted
        let b = id("emulator:B");
        assert_eq!(
            pick(&found, Some("emulator:A"), None, Some(&b), true, &free, None),
            Pick::Offline(id("emulator:A"))
        );
        // an adb serial is never an id: the emulator on that port isn't taken for it
        assert_eq!(
            pick(&found, Some("emulator-5554"), None, None, false, &free, None),
            Pick::Offline(id("emulator-5554"))
        );
        // the AVD name as written, not another case of it
        assert_eq!(pick(&found, Some("emulator:b"), None, None, false, &free, None), Pick::Offline(id("emulator:b")));
        assert_eq!(pick(&found, Some("emulator:B"), None, None, false, &free, None), Pick::Device(b));
        // nothing named, nothing taken
        assert_eq!(pick(&found, Some(""), None, None, false, &free, None), Pick::Waiting);
    }

    #[test]
    fn pick_selected_like_pinned_and_pinned_first() {
        let found = [emulator("A", "emulator-5554"), emulator("B", "emulator-5556")];
        assert_eq!(pick(&found, None, Some("emulator:B"), None, false, &free, None), Pick::Device(id("emulator:B")));
        assert_eq!(pick(&found, None, Some("emulator:C"), None, false, &free, None), Pick::Offline(id("emulator:C")));
        assert_eq!(
            pick(&found, Some("emulator:A"), Some("emulator:B"), None, false, &free, None),
            Pick::Device(id("emulator:A"))
        );
        // a selection is what lets the restricted default instance control a device
        assert_eq!(pick(&found, None, Some("emulator:B"), None, true, &free, None), Pick::Device(id("emulator:B")));
    }

    #[test]
    fn pick_keeps_current_while_connected() {
        let b = id("emulator:B");
        let found = [emulator("A", "emulator-5554"), emulator("B", "emulator-5556")];
        assert_eq!(pick(&found, None, None, Some(&b), false, &free, None), Pick::Device(b.clone()));
        // gone: the first one found
        let found = [emulator("A", "emulator-5554")];
        assert_eq!(pick(&found, None, None, Some(&b), false, &free, None), Pick::Device(id("emulator:A")));
        assert_eq!(pick(&[], None, None, Some(&b), false, &free, None), Pick::Waiting);
        assert_eq!(pick(&[], None, None, None, false, &free, None), Pick::Waiting);
    }

    #[test]
    fn pick_waits_for_a_wifi_phone_instead_of_switching() {
        let phone = id("0A1B2C3D4E5F");
        let found = [real("0B0B0B0B0B0B", &[("0B0B0B0B0B0B", true)])];
        let wait = Some(&phone);
        assert_eq!(pick(&found, None, None, Some(&phone), false, &free, wait), Pick::Offline(phone.clone()));
        assert_eq!(pick(&found, None, None, Some(&phone), false, &free, None), Pick::Device(id("0B0B0B0B0B0B")));
        // back: controlled again, not the other one
        let both =
            [real("0B0B0B0B0B0B", &[("0B0B0B0B0B0B", true)]), real("0A1B2C3D4E5F", &[("192.0.2.10:5555", false)])];
        assert_eq!(pick(&both, None, None, Some(&phone), false, &free, wait), Pick::Device(phone.clone()));
        // pinned or selected: those rules first
        assert_eq!(
            pick(&found, None, Some("0B0B0B0B0B0B"), None, false, &free, wait),
            Pick::Device(id("0B0B0B0B0B0B"))
        );
    }

    #[test]
    fn restricted_default_needs_selection() {
        let a = id("emulator:A");
        let found = [emulator("A", "emulator-5554")];
        assert_eq!(pick(&found, None, None, None, true, &free, None), Pick::NeedsSelection);
        assert_eq!(pick(&[], None, None, None, true, &free, None), Pick::NeedsSelection);
        // the one controlled now is kept while it is there
        assert_eq!(pick(&found, None, None, Some(&a), true, &free, None), Pick::Device(a.clone()));
        assert_eq!(pick(&[], None, None, Some(&a), true, &free, None), Pick::NeedsSelection);
    }

    /// C1: a selection of a device a named instance has (registered, or getting it) is not the default instance's
    /// to control: it needs another selection, as with none. The pinned device and the one controlled now are not
    /// affected (a named instance's own device is pinned; the default instance is the only one told of reservations)
    #[test]
    fn a_selected_device_reserved_by_another_instance_is_not_picked() {
        let found = [emulator("A", "emulator-5554"), emulator("B", "emulator-5556")];
        let b_reserved = |d: &DeviceId| d == &id("emulator:B");
        assert_eq!(pick(&found, None, Some("emulator:B"), None, true, &b_reserved, None), Pick::NeedsSelection);
        // nor kept because it is the one controlled now
        let b = id("emulator:B");
        assert_eq!(pick(&found, None, Some("emulator:B"), Some(&b), true, &b_reserved, None), Pick::NeedsSelection);
        // away as well: not waited for as this instance's
        assert_eq!(pick(&found[..1], None, Some("emulator:B"), None, true, &b_reserved, None), Pick::NeedsSelection);
        // another device selected is picked as before
        assert_eq!(
            pick(&found, None, Some("emulator:A"), None, true, &b_reserved, None),
            Pick::Device(id("emulator:A"))
        );
        assert_eq!(pick(&found, None, Some("emulator:B"), None, true, &free, None), Pick::Device(b));
    }

    #[test]
    fn two_emulators_same_avd_is_not_picked() {
        let same = |serial: &str| {
            let props = [("ro.boot.qemu.avd_name".to_owned(), "Pixel_9a".to_owned())].into();
            let e = Endpoint {
                serial: serial.into(),
                state: EndpointState::Device,
                transport_id: None,
                model: None,
                usb: false,
            };
            (e, identity::device_id(&props, serial))
        };
        let (devices, warnings) = identity::group(vec![same("emulator-5554"), same("emulator-5556")]);
        assert!(devices.is_empty());
        assert_eq!(warnings.len(), 1);
        assert_eq!(pick(&devices, None, None, None, false, &free, None), Pick::Waiting);
        assert_eq!(
            pick(&devices, Some("emulator:Pixel_9a"), None, None, false, &free, None),
            Pick::Offline(id("emulator:Pixel_9a"))
        );
        // the warning in the state's reason: `crate::state` (`warnings_are_in_the_reason`) and the round
        // (`core::tests::two_emulators_of_one_avd_are_neither_controlled`)
    }

    #[test]
    fn label_says_android() {
        let props: BTreeMap<String, String> = [
            ("ro.product.model", "sdk_gphone64_arm64"),
            ("ro.build.version.release", "16"),
            ("ro.boot.qemu.avd_name", "Pixel_9a"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let info = device_info(&id("emulator:Pixel_9a"), &props);
        assert_eq!(
            info,
            DeviceInfo {
                udid: "emulator:Pixel_9a".into(),
                name: "Pixel_9a".into(),
                product_type: "sdk_gphone64_arm64".into(),
                product_version: "16".into(),
            }
        );
        let label = ictl_l10n::with_lang(ictl_l10n::Lang::En, || device_label(&info));
        assert_eq!(label, "Pixel_9a (sdk_gphone64_arm64 Android 16, emulator:Pixel_9a)");
        // a phone is named by its model
        let phone = device_info(&id("0A1B2C3D4E5F"), &props);
        assert_eq!((phone.name.as_str(), phone.udid.as_str()), ("sdk_gphone64_arm64", "0A1B2C3D4E5F"));
        // nothing read: the id alone
        assert_eq!(device_label(&device_info(&id("0A1B2C3D4E5F"), &BTreeMap::new())), "0A1B2C3D4E5F");
    }

    #[test]
    fn emulator_listed_with_emulator_link() {
        let device = emulator("Pixel_9a", "emulator-5554");
        let info = DeviceInfo { udid: "emulator:Pixel_9a".into(), name: "Pixel_9a".into(), ..DeviceInfo::default() };
        assert_eq!(
            listed_device(&device, &info),
            ListedDevice { udid: "emulator:Pixel_9a".into(), name: "Pixel_9a".into(), links: vec!["emulator".into()] }
        );
        assert!(wire_links(&device).is_empty(), "the snapshot's links have no emulator");
    }

    #[test]
    fn phone_links_cable_first_then_network() {
        let phone =
            real("0A1B2C3D4E5F", &[("0A1B2C3D4E5F", true), ("192.0.2.10:5555", false), ("192.0.2.10:5556", false)]);
        assert_eq!(links(&phone), ["usb", "wifi"]);
        assert_eq!(wire_links(&phone), [Link::Usb, Link::Wifi]);
        let paired = real("0A1B2C3D4E5F", &[("adb-0A1B2C3D4E5F-AbCdEf._adb-tls-connect._tcp", false)]);
        assert_eq!(links(&paired), ["wifi"]);
        // a serial that isn't a network address is a cable, whatever adb printed
        assert_eq!(links(&real("0A1B2C3D4E5F", &[("0A1B2C3D4E5F", false)])), ["usb"]);
    }

    fn found_of(devices: Vec<Device>) -> Found {
        let props = devices.iter().map(|d| (d.id.clone(), BTreeMap::new())).collect();
        Found { devices, props, ..Found::default() }
    }

    fn record(address: &str) -> WifiRecord {
        WifiRecord { id: "0A1B2C3D4E5F".into(), address: address.into(), enabled_at: 1_800_000_000 }
    }

    fn serials(device: &Device) -> Vec<&str> {
        device.endpoints.iter().map(|e| e.serial.as_str()).collect()
    }

    const USB: (&str, bool) = ("0A1B2C3D4E5F", true);
    const WIFI: (&str, bool) = ("192.0.2.10:5555", false);

    #[test]
    fn network_endpoint_without_a_record_is_ignored() {
        let mut found = found_of(vec![real("0A1B2C3D4E5F", &[USB, WIFI])]);
        admit_network(&mut found, &[]);
        assert_eq!(serials(&found.devices[0]), ["0A1B2C3D4E5F"]);
        assert_eq!(found.ignored_wifi, ["192.0.2.10:5555"]);
        assert!(found.warnings.is_empty());
    }

    #[test]
    fn network_endpoint_with_its_record_counts() {
        let mut found = found_of(vec![real("0A1B2C3D4E5F", &[USB, WIFI])]);
        admit_network(&mut found, &[record("192.0.2.10:5555")]);
        assert_eq!(serials(&found.devices[0]), ["0A1B2C3D4E5F", "192.0.2.10:5555"]);
        assert!(found.ignored_wifi.is_empty());
    }

    #[test]
    fn a_record_for_another_address_does_not_admit_this_one() {
        let mut found = found_of(vec![real("0A1B2C3D4E5F", &[USB, WIFI])]);
        admit_network(&mut found, &[record("192.0.2.11:5555")]);
        assert_eq!(serials(&found.devices[0]), ["0A1B2C3D4E5F"]);
        assert_eq!(found.ignored_wifi, ["192.0.2.10:5555"]);
    }

    #[test]
    fn a_record_of_another_phone_does_not_admit_this_one() {
        let mut found = found_of(vec![real("0A1B2C3D4E5F", &[USB, WIFI])]);
        let other = WifiRecord { id: "FFFFFFFFFFFF".into(), ..record("192.0.2.10:5555") };
        admit_network(&mut found, &[other]);
        assert_eq!(serials(&found.devices[0]), ["0A1B2C3D4E5F"]);
    }

    #[test]
    fn a_phone_only_on_unadmitted_wifi_disappears() {
        let mut found = found_of(vec![real("0A1B2C3D4E5F", &[WIFI]), emulator("Pixel_9a", "emulator-5554")]);
        admit_network(&mut found, &[]);
        assert_eq!(found.devices.iter().map(|d| d.id.to_string()).collect::<Vec<_>>(), ["emulator:Pixel_9a"]);
        assert!(!found.props.contains_key(&id("0A1B2C3D4E5F")));
        assert!(found.props.contains_key(&id("emulator:Pixel_9a")));
        assert_eq!(found.ignored_wifi, ["192.0.2.10:5555"]);
    }

    #[test]
    fn unusable_network_endpoint_without_a_record_is_ignored() {
        let offline = |serial: &str| Endpoint {
            serial: serial.into(),
            state: EndpointState::Offline,
            transport_id: Some(3),
            model: None,
            usb: false,
        };
        let tls = "adb-0A1B2C3D4E5F-abc._adb-tls-connect._tcp";
        let mut found = Found {
            unusable: vec![
                offline("192.0.2.11:5555"),
                offline("0A1B2C3D4E5F"),
                offline(tls),
                offline("192.0.2.10:5555"),
            ],
            ..Found::default()
        };
        admit_network(&mut found, &[record("192.0.2.10:5555")]);
        let left: Vec<&str> = found.unusable.iter().map(|e| e.serial.as_str()).collect();
        assert_eq!(
            left,
            ["0A1B2C3D4E5F", tls, "192.0.2.10:5555"],
            "a cable, a paired service and the one turned on stay"
        );
        assert_eq!(found.ignored_wifi, ["192.0.2.11:5555"]);
    }

    #[test]
    fn paired_tls_endpoints_stay_without_a_record() {
        let tls = "adb-0A1B2C3D4E5F-abc._adb-tls-connect._tcp";
        let mut found = found_of(vec![real("0A1B2C3D4E5F", &[(tls, false)])]);
        admit_network(&mut found, &[]);
        assert_eq!(serials(&found.devices[0]), [tls]);
        assert!(found.ignored_wifi.is_empty());
    }

    #[test]
    fn agent_endpoint_keeps_the_one_it_runs_on() {
        let phone = real("0A1B2C3D4E5F", &[USB, WIFI]);
        let wifi = record("192.0.2.10:5555");
        assert_eq!(agent_endpoint(&phone, Some(&wifi), Some(("0A1B2C3D4E5F", None))).serial, "0A1B2C3D4E5F");
    }

    #[test]
    fn agent_endpoint_prefers_wifi_when_turned_on() {
        let phone = real("0A1B2C3D4E5F", &[USB, WIFI]);
        let wifi = record("192.0.2.10:5555");
        assert_eq!(agent_endpoint(&phone, Some(&wifi), None).serial, "192.0.2.10:5555");
        assert_eq!(agent_endpoint(&phone, None, None).serial, "0A1B2C3D4E5F");
        // turned on for an address that isn't listed: the cable
        assert_eq!(agent_endpoint(&phone, Some(&record("192.0.2.11:5555")), None).serial, "0A1B2C3D4E5F");
    }

    #[test]
    fn agent_endpoint_falls_back_when_the_kept_one_is_gone() {
        let phone = real("0A1B2C3D4E5F", &[USB]);
        let wifi = record("192.0.2.10:5555");
        assert_eq!(agent_endpoint(&phone, Some(&wifi), Some(("192.0.2.10:5555", None))).serial, "0A1B2C3D4E5F");
    }

    #[test]
    fn agent_endpoint_does_not_keep_a_reconnected_transport() {
        let mut phone = real("0A1B2C3D4E5F", &[USB, WIFI]);
        phone.endpoints[1].transport_id = Some(4);
        // the Wi-Fi connection it ran on (transport 3) is a new one now: not "the one it runs on"
        assert_eq!(agent_endpoint(&phone, None, Some(("192.0.2.10:5555", Some(3)))).serial, "0A1B2C3D4E5F");
        assert_eq!(agent_endpoint(&phone, None, Some(("192.0.2.10:5555", Some(4)))).serial, "192.0.2.10:5555");
    }

    #[test]
    fn read_endpoint_is_the_cable() {
        assert_eq!(read_endpoint(&real("0A1B2C3D4E5F", &[WIFI, USB])).map(|e| e.serial.as_str()), Some("0A1B2C3D4E5F"));
        assert!(read_endpoint(&real("0A1B2C3D4E5F", &[WIFI])).is_none());
    }

    fn emulator_endpoint(serial: &str, avd: &str, transport: u64) -> FakeEndpoint {
        FakeEndpoint::device(serial, transport)
            .prop("ro.boot.qemu.avd_name", avd)
            .prop("ro.product.model", "sdk_gphone64_arm64")
            .prop("ro.build.version.release", "16")
    }

    #[tokio::test]
    async fn discover_reads_each_device_once_per_connection() {
        let adb = FakeAdb::start(vec![
            emulator_endpoint("emulator-5554", "Pixel_9a", 1),
            FakeEndpoint::unauthorized("0A1B2C3D4E5F"),
        ])
        .await;
        let mut cache = PropsCache::new();
        let found = discover(&adb.adb(), &mut cache).await.unwrap();
        assert_eq!(found.devices.iter().map(|d| d.id.to_string()).collect::<Vec<_>>(), ["emulator:Pixel_9a"]);
        assert_eq!(found.info(&id("emulator:Pixel_9a")).product_version, "16");
        assert_eq!(found.unusable.len(), 1);
        assert_eq!(found.unusable[0].state, EndpointState::Unauthorized);
        assert!(found.warnings.is_empty(), "{:?}", found.warnings);
        assert_eq!(adb.props_reads(), 1);
        discover(&adb.adb(), &mut cache).await.unwrap();
        assert_eq!(adb.props_reads(), 1, "read once while the connection lasts");
        // connected again (a new transport): read again
        adb.set(vec![emulator_endpoint("emulator-5554", "Pixel_9a", 2)]);
        discover(&adb.adb(), &mut cache).await.unwrap();
        assert_eq!(adb.props_reads(), 2);
        adb.finish().await;
    }

    #[tokio::test]
    async fn an_endpoint_without_a_transport_id_is_read_every_time() {
        // its serial alone doesn't say it is the same connection: the port may now be another AVD's
        let adb = FakeAdb::start(vec![emulator_endpoint("emulator-5554", "A", 1).no_transport()]).await;
        let mut cache = PropsCache::new();
        discover(&adb.adb(), &mut cache).await.unwrap();
        adb.set(vec![emulator_endpoint("emulator-5554", "B", 1).no_transport()]);
        let found = discover(&adb.adb(), &mut cache).await.unwrap();
        assert_eq!(found.devices.iter().map(|d| d.id.to_string()).collect::<Vec<_>>(), ["emulator:B"]);
        assert_eq!(adb.props_reads(), 2);
        adb.finish().await;
    }

    #[tokio::test]
    async fn a_device_whose_properties_cannot_be_read_is_left_out_with_a_warning() {
        let adb = FakeAdb::start(vec![FakeEndpoint::device("emulator-5554", 1).props_fail()]).await;
        let found = discover(&adb.adb(), &mut PropsCache::new()).await.unwrap();
        assert!(found.devices.is_empty());
        assert_eq!(found.warnings.len(), 1);
        assert!(found.warnings[0].contains("emulator-5554"), "{:?}", found.warnings);
        adb.finish().await;
    }

    /// A network connection whose device can't be read names its address in the warning: kept only when a record
    /// names that address, else dropped silently as any network connection no one turned on (never in a state's reason)
    #[tokio::test]
    async fn an_unreadable_network_endpoint_without_a_record_warns_of_nothing() {
        let adb = FakeAdb::start(vec![
            FakeEndpoint::device("192.0.2.11:5555", 1).props_fail(),
            FakeEndpoint::device("192.0.2.10:5555", 2).props_fail(),
            FakeEndpoint::device("0B0B0B0B0B0B", 3).on_usb().props_fail(),
        ])
        .await;
        let mut found = discover(&adb.adb(), &mut PropsCache::new()).await.unwrap();
        assert_eq!(found.warnings.len(), 1, "the cable's alone before admission: {:?}", found.warnings);
        admit_network(&mut found, &[record("192.0.2.10:5555")]);
        assert_eq!(found.warnings.len(), 2, "{:?}", found.warnings);
        assert!(found.warnings.iter().all(|w| !w.contains("192.0.2.11")), "{:?}", found.warnings);
        assert!(
            found.warnings.iter().any(|w| w.contains("192.0.2.10:5555")),
            "the one turned on: {:?}",
            found.warnings
        );
        assert!(found.warnings.iter().any(|w| w.contains("0B0B0B0B0B0B")), "{:?}", found.warnings);
        assert_eq!(found.ignored_wifi, ["192.0.2.11:5555"]);
        assert!(found.unread_network.is_empty());
        adb.finish().await;
    }

    /// WSA, Genymotion, redroid: reached at a loopback address no cable can turn on, and used as before
    #[test]
    fn loopback_network_endpoints_stay_without_a_record() {
        let loopbacks = ["127.0.0.1:5555", "127.0.0.2:58526", "[::1]:5555", "localhost:5555", "LOCALHOST:5037"];
        let devices = loopbacks.iter().map(|&s| real(&format!("{s}-device"), &[(s, false)])).collect();
        let mut found = found_of(devices);
        found.unusable = vec![Endpoint {
            serial: "127.0.0.1:5556".into(),
            state: EndpointState::Offline,
            transport_id: Some(9),
            model: None,
            usb: false,
        }];
        admit_network(&mut found, &[]);
        assert_eq!(found.devices.len(), loopbacks.len());
        assert_eq!(found.unusable.len(), 1);
        assert!(found.ignored_wifi.is_empty(), "{:?}", found.ignored_wifi);
        // a LAN address next to them is still dropped
        let mut found = found_of(vec![real("0A1B2C3D4E5F", &[("127.0.0.1:5555", false), WIFI])]);
        admit_network(&mut found, &[]);
        assert_eq!(serials(&found.devices[0]), ["127.0.0.1:5555"]);
        assert_eq!(found.ignored_wifi, ["192.0.2.10:5555"]);
    }

    /// A remembered address that adb lists as another phone's (the address given to it) is dropped, and said taken
    #[test]
    fn a_remembered_address_on_another_phone_is_taken() {
        let mut found = found_of(vec![real("0B0B0B0B0B0B", &[("0B0B0B0B0B0B", true), WIFI])]);
        let taken = admit_network(&mut found, &[record("192.0.2.10:5555")]);
        assert_eq!(taken, ["192.0.2.10:5555"]);
        assert_eq!(serials(&found.devices[0]), ["0B0B0B0B0B0B"]);
        // on the phone the record names: admitted, not taken; an address nobody remembers: dropped, not taken
        let mut found =
            found_of(vec![real("0A1B2C3D4E5F", &[USB, WIFI]), real("0B0B0B0B0B0B", &[("192.0.2.11:5555", false)])]);
        assert!(admit_network(&mut found, &[record("192.0.2.10:5555")]).is_empty());
        assert_eq!(found.ignored_wifi, ["192.0.2.11:5555"]);
    }

    #[tokio::test]
    async fn a_silent_adb_server_is_given_up_on() {
        let adb = FakeAdb::silent().await;
        let started = std::time::Instant::now();
        let err = discover_within(&adb.adb(), &mut PropsCache::new(), Duration::from_millis(200)).await.unwrap_err();
        assert!(matches!(&err, AdbError::Io(e) if e.kind() == std::io::ErrorKind::TimedOut), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        adb.finish().await;
    }
}
