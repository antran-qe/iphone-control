//! Which device is which: an id that survives a change of cable, port or address.
//!
//! A phone is its `ro.serialno`, whether it is on USB or on Wi-Fi. An emulator is its AVD name
//! (`ro.boot.qemu.avd_name`, or `ro.kernel.qemu.avd_name` on Android 11 and older), never its serial: every emulator reports the same `ro.serialno`,
//! and `emulator-5554` is only the port it happened to get. Two emulators that run the same AVD
//! cannot be told apart, so neither is offered.

use crate::adb::Endpoint;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;

const AVD_PROP: &str = "ro.boot.qemu.avd_name";
/// Where Android 11 (API 30) and older emulator images put the AVD name: their emulator passes it on the kernel
/// command line, not as a boot property.
const KERNEL_AVD_PROP: &str = "ro.kernel.qemu.avd_name";
const SERIALNO_PROP: &str = "ro.serialno";
const EMULATOR_PREFIX: &str = "emulator:";

/// The identity of one device.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DeviceId {
    /// A phone or tablet: its `ro.serialno`.
    Real(String),
    /// An emulator: the name of its AVD.
    Emulator(String),
}

impl fmt::Display for DeviceId {
    /// The serialno for a real device, `emulator:<avd>` for an emulator.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeviceId::Real(serialno) => f.write_str(serialno),
            DeviceId::Emulator(avd) => write!(f, "{EMULATOR_PREFIX}{avd}"),
        }
    }
}

impl DeviceId {
    /// The inverse of [`fmt::Display`]; `None` for an empty id.
    pub fn parse(text: &str) -> Option<DeviceId> {
        match text.strip_prefix(EMULATOR_PREFIX) {
            Some("") => None,
            Some(avd) => Some(DeviceId::Emulator(avd.to_string())),
            None if text.is_empty() => None,
            None => Some(DeviceId::Real(text.to_string())),
        }
    }
}

fn prop<'a>(props: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    props.get(key).map(|v| v.trim()).filter(|v| !v.is_empty())
}

/// The id of the device behind `serial`, from its system properties.
///
/// An emulator is told by its `emulator-` serial or by an AVD name in the properties. A value
/// that is needed and missing is an error, never a guess.
pub fn device_id(props: &BTreeMap<String, String>, serial: &str) -> Result<DeviceId, String> {
    let avd = prop(props, AVD_PROP).or_else(|| prop(props, KERNEL_AVD_PROP));
    if serial.starts_with("emulator-") || avd.is_some() {
        return match avd {
            Some(avd) => Ok(DeviceId::Emulator(avd.to_string())),
            None => Err(ictl_l10n::trf!(
                "{serial} 是模拟器，但读不到它的 AVD 名称（{AVD_PROP}）",
                "{serial} is an emulator, but its AVD name ({AVD_PROP}) cannot be read"
            )),
        };
    }
    match prop(props, SERIALNO_PROP) {
        Some(serialno) => Ok(DeviceId::Real(serialno.to_string())),
        None => Err(ictl_l10n::trf!(
            "读不到 {serial} 的序列号（{SERIALNO_PROP}）",
            "The serial number ({SERIALNO_PROP}) of {serial} cannot be read"
        )),
    }
}

/// One device and every way adb reaches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub id: DeviceId,
    /// Never empty. A USB endpoint comes before the others, which keep the order they were found in.
    pub endpoints: Vec<Endpoint>,
}

/// Put the endpoints into devices, in the order each device was first seen.
///
/// Endpoints with the same id are one device, the cable first (as `merge_endpoints` does for an
/// iPhone). Two emulators on one AVD are dropped, both, with a warning in the second vector; so
/// is an endpoint whose id could not be read.
pub fn group(found: Vec<(Endpoint, Result<DeviceId, String>)>) -> (Vec<Device>, Vec<String>) {
    let mut warnings = Vec::new();
    let mut devices: Vec<Device> = Vec::new();
    for (endpoint, id) in found {
        let id = match id {
            Ok(id) => id,
            Err(reason) => {
                warnings.push(ictl_l10n::trf!(
                    "无法确定 {} 是哪台设备：{reason}",
                    "Cannot tell which device {} is: {reason}",
                    endpoint.serial
                ));
                continue;
            }
        };
        match devices.iter_mut().find(|d| d.id == id) {
            Some(device) => device.endpoints.push(endpoint),
            None => devices.push(Device { id, endpoints: vec![endpoint] }),
        }
    }
    devices.retain(|device| match &device.id {
        DeviceId::Emulator(avd) if device.endpoints.len() > 1 => {
            warnings.push(ictl_l10n::trf!(
                "有两个模拟器同时运行 AVD {avd}，无法确定是哪台设备",
                "Two emulators are running the AVD {avd}, so it cannot be told which device is which"
            ));
            false
        }
        _ => true,
    });
    for device in &mut devices {
        // Stable: a cable first, the rest as found.
        device.endpoints.sort_by_key(|e| !e.usb);
    }
    (devices, warnings)
}

/// A file name for the lock of one device: safe in any file system, one per id.
///
/// Letters, digits and `-` stay, anything else becomes `-`, and 12 hex digits of the id's
/// SHA-256 follow so that ids which differ only in what was replaced stay different.
pub fn lease_file_name(id: &DeviceId) -> String {
    let text = id.to_string();
    let safe: String = text.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect();
    let digest: String = Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    format!("{safe}-{}", &digest[..12])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adb::EndpointState;

    fn props(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn endpoint(serial: &str, usb: bool) -> Endpoint {
        Endpoint { serial: serial.into(), state: EndpointState::Device, transport_id: None, model: None, usb }
    }

    fn emulator(serial: &str, avd: &str) -> (Endpoint, Result<DeviceId, String>) {
        let p = props(&[("ro.serialno", "EMULATOR35X6X11X0"), (AVD_PROP, avd)]);
        (endpoint(serial, false), device_id(&p, serial))
    }

    #[test]
    fn real_device_is_serialno_over_any_transport() {
        let p = props(&[("ro.serialno", "0A1B2C3D4E5F")]);
        let want = DeviceId::Real("0A1B2C3D4E5F".into());
        assert_eq!(device_id(&p, "0A1B2C3D4E5F").unwrap(), want);
        assert_eq!(device_id(&p, "192.0.2.10:5555").unwrap(), want);
    }

    #[test]
    fn emulators_are_named_by_avd_not_serialno() {
        let a = emulator("emulator-5554", "Pixel_9a").1.unwrap();
        let b = emulator("emulator-5556", "Pixel_8").1.unwrap();
        assert_eq!(a, DeviceId::Emulator("Pixel_9a".into()));
        assert_ne!(a, b);
    }

    #[test]
    fn avd_name_alone_makes_an_emulator_even_on_a_network_serial() {
        let p = props(&[("ro.serialno", "X"), (AVD_PROP, "Pixel_9a")]);
        assert_eq!(device_id(&p, "192.0.2.10:5555").unwrap(), DeviceId::Emulator("Pixel_9a".into()));
    }

    #[test]
    fn android_11_emulators_are_named_by_the_kernel_property() {
        let p = props(&[("ro.serialno", "EMULATOR30X0X26X0"), ("ro.kernel.qemu.avd_name", "ictl-ci")]);
        assert_eq!(device_id(&p, "emulator-5554").unwrap(), DeviceId::Emulator("ictl-ci".into()));
    }

    #[test]
    fn the_boot_property_wins_over_the_kernel_one() {
        let p = props(&[(AVD_PROP, "Pixel_9a"), ("ro.kernel.qemu.avd_name", "other"), ("ro.serialno", "X")]);
        assert_eq!(device_id(&p, "emulator-5554").unwrap(), DeviceId::Emulator("Pixel_9a".into()));
        let blank_boot = props(&[(AVD_PROP, " "), ("ro.kernel.qemu.avd_name", "ictl-ci")]);
        assert_eq!(device_id(&blank_boot, "emulator-5554").unwrap(), DeviceId::Emulator("ictl-ci".into()));
    }

    #[test]
    fn emulator_serial_without_an_avd_name_is_an_error() {
        let p = props(&[("ro.serialno", "EMULATOR35X6X11X0")]);
        let err = device_id(&p, "emulator-5554").unwrap_err();
        assert!(err.contains("emulator-5554") && err.contains(AVD_PROP), "{err}");
    }

    #[test]
    fn swapped_ports_keep_ids() {
        let (before, warnings) = group(vec![emulator("emulator-5556", "A"), emulator("emulator-5558", "B")]);
        assert!(warnings.is_empty());
        let (after, warnings) = group(vec![emulator("emulator-5558", "A"), emulator("emulator-5556", "B")]);
        assert!(warnings.is_empty());
        let serial_of = |devices: &[Device], avd: &str| {
            devices.iter().find(|d| d.id == DeviceId::Emulator(avd.into())).unwrap().endpoints[0].serial.clone()
        };
        assert_eq!(serial_of(&before, "A"), "emulator-5556");
        assert_eq!(serial_of(&after, "A"), "emulator-5558");
        assert_eq!(serial_of(&before, "B"), "emulator-5558");
        assert_eq!(serial_of(&after, "B"), "emulator-5556");
    }

    #[test]
    fn same_avd_twice_is_ambiguous() {
        let (devices, warnings) = group(vec![
            emulator("emulator-5554", "Pixel_9a"),
            emulator("emulator-5556", "Pixel_9a"),
            emulator("emulator-5558", "Pixel_8"),
        ]);
        assert_eq!(devices.len(), 1, "{devices:?}");
        assert_eq!(devices[0].id, DeviceId::Emulator("Pixel_8".into()));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("Pixel_9a"), "{warnings:?}");
    }

    #[test]
    fn same_avd_twice_alone_leaves_no_device() {
        let (devices, warnings) = group(vec![emulator("emulator-5554", "A"), emulator("emulator-5556", "A")]);
        assert!(devices.is_empty());
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn usb_endpoint_first() {
        let id = DeviceId::Real("0A1B2C3D4E5F".into());
        let (devices, warnings) = group(vec![
            (endpoint("192.0.2.10:5555", false), Ok(id.clone())),
            (endpoint("0A1B2C3D4E5F", true), Ok(id.clone())),
            (endpoint("192.0.2.10:5556", false), Ok(id.clone())),
        ]);
        assert!(warnings.is_empty());
        assert_eq!(devices.len(), 1);
        let serials: Vec<_> = devices[0].endpoints.iter().map(|e| e.serial.as_str()).collect();
        assert_eq!(serials, ["0A1B2C3D4E5F", "192.0.2.10:5555", "192.0.2.10:5556"]);
        assert!(devices[0].endpoints[0].usb);
    }

    #[test]
    fn devices_keep_the_order_they_were_found_in() {
        let (devices, _) = group(vec![
            (endpoint("B", true), Ok(DeviceId::Real("B".into()))),
            (endpoint("A", true), Ok(DeviceId::Real("A".into()))),
        ]);
        let ids: Vec<_> = devices.iter().map(|d| d.id.to_string()).collect();
        assert_eq!(ids, ["B", "A"]);
    }

    #[test]
    fn an_endpoint_whose_id_is_unknown_is_left_out_with_a_warning() {
        let (devices, warnings) = group(vec![(endpoint("S9", true), Err("no serialno".into()))]);
        assert!(devices.is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("S9") && warnings[0].contains("no serialno"), "{warnings:?}");
    }

    #[test]
    fn lease_names_are_safe_and_distinct() {
        let a = lease_file_name(&DeviceId::Emulator("Pixel_9a".into()));
        let b = lease_file_name(&DeviceId::Emulator("pixel-9a".into()));
        assert_ne!(a, b);
        // Differ only in what was replaced.
        let c = lease_file_name(&DeviceId::Emulator("a b".into()));
        let d = lease_file_name(&DeviceId::Emulator("a/b".into()));
        assert_ne!(c, d);
        for name in [&a, &b, &c, &d, &lease_file_name(&DeviceId::Real("../etc/passwd".into()))] {
            assert!(name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-'), "{name}");
        }
        assert_eq!(a, lease_file_name(&DeviceId::Emulator("Pixel_9a".into())), "stable across calls");
        assert!(a.starts_with("emulator-Pixel-9a-"), "{a}");
        assert_eq!(a.len(), "emulator-Pixel-9a-".len() + 12);
    }

    /// The lock files of phase 3 are named by this: a change to the function renames them, and an
    /// old daemon and a new one would then not see each other's lock. Carried from phase 2 (C4).
    #[test]
    fn lease_file_name_golden() {
        assert_eq!(lease_file_name(&DeviceId::Emulator("Pixel_9a".into())), "emulator-Pixel-9a-9b887635b291");
        assert_eq!(lease_file_name(&DeviceId::Real("0A1B2C3D4E5F".into())), "0A1B2C3D4E5F-cae45027f41f");
    }

    #[test]
    fn missing_serialno_is_an_error() {
        let err = device_id(&props(&[]), "0A1B2C3D4E5F").unwrap_err();
        assert!(err.contains("0A1B2C3D4E5F") && err.contains("ro.serialno"), "{err}");
        let blank = props(&[("ro.serialno", "  ")]);
        assert!(device_id(&blank, "S1").is_err());
    }

    #[test]
    fn ids_round_trip_through_text() {
        for id in [DeviceId::Real("0A1B2C3D4E5F".into()), DeviceId::Emulator("ictl-ci".into())] {
            assert_eq!(DeviceId::parse(&id.to_string()), Some(id));
        }
        assert_eq!(DeviceId::parse(""), None);
        assert_eq!(DeviceId::parse("emulator:"), None);
    }
}
