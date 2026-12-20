//! The device's state as the daemon reports it ([`DeviceState`]) when it controls no device, and the state the daemon
//! keeps across restarts (the device selected for it, [`Saved`]).

use std::io;
use std::path::Path;

use ictl_android::adb::{Endpoint, EndpointState};
use ictl_android::identity::DeviceId;
use ictl_protocol::DeviceState;
use serde::{Deserialize, Serialize};

use crate::devices::Found;

/// What an endpoint adb lists says of the device behind it: `None` for one that can be used ([`EndpointState::Device`])
pub fn state_of(endpoint: &EndpointState) -> Option<DeviceState> {
    match endpoint {
        EndpointState::Device => None,
        // the key isn't accepted yet, or (Linux) udev doesn't let adb open the device: both are for the person to
        // allow, as an iPhone's “Trust” is
        EndpointState::Unauthorized | EndpointState::NoPermissions(_) => Some(DeviceState::NeedsTrust),
        EndpointState::Offline | EndpointState::Other(_) => Some(DeviceState::Absent),
    }
}

/// Why the device behind `endpoint` can't be used, for [`ictl_protocol::DaemonSnapshot::state_reason`]; `None` for
/// one that can
pub fn endpoint_reason(endpoint: &Endpoint) -> Option<String> {
    let serial = &endpoint.serial;
    Some(match &endpoint.state {
        EndpointState::Device => return None,
        EndpointState::Unauthorized => ictl_l10n::trf!(
            "{serial} 还没允许 USB 调试：在设备上点「允许」",
            "{serial} hasn't allowed USB debugging yet: tap “Allow” on the device"
        ),
        EndpointState::NoPermissions(why) => {
            ictl_l10n::trf!("adb 没有权限使用 {serial}：{why}", "adb has no permission to use {serial}: {why}")
        }
        EndpointState::Offline => ictl_l10n::trf!("{serial} 在 adb 里是离线状态", "{serial} is offline in adb"),
        EndpointState::Other(state) => {
            ictl_l10n::trf!("{serial} 处于 {state} 状态，用不了", "{serial} is in the {state} state and can't be used")
        }
    })
}

/// The state, and why, when this round controls no device: the device `wanted` (pinned or selected) isn't usable or
/// isn't there, or (`None`) no device is. An endpoint adb lists that can't be used says why: for `wanted`, only its
/// own (a real device's serial is its id); otherwise the first one. What could not be told apart (two emulators of
/// one AVD, a device whose id can't be read) is said too
pub fn unpicked(found: &Found, wanted: Option<&DeviceId>) -> (DeviceState, Option<String>) {
    let blocked = found.unusable.iter().find(|e| match wanted {
        Some(DeviceId::Real(serial)) => &e.serial == serial,
        Some(DeviceId::Emulator(_)) => false,
        None => true,
    });
    let state = blocked.and_then(|e| state_of(&e.state)).unwrap_or(DeviceState::Absent);
    let reasons: Vec<String> =
        blocked.and_then(endpoint_reason).into_iter().chain(found.warnings.iter().cloned()).collect();
    (state, join_reasons(reasons))
}

/// Reasons as one line; `None` for none
pub(crate) fn join_reasons(reasons: impl IntoIterator<Item = String>) -> Option<String> {
    let all: Vec<String> = reasons.into_iter().collect();
    (!all.is_empty()).then(|| all.join(ictl_l10n::tr!("；", "; ")))
}

/// What the daemon keeps across restarts, in [`crate::Config::state_file`]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// The device selected for this instance (a [`DeviceId`] as text); `None` to pick one
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
}

impl Saved {
    /// What is saved in `path`: nothing saved when there is no file. One that can't be read is left as it is, and
    /// nothing is taken from it (said in the log)
    pub fn load(path: &Path) -> Self {
        let text = match std::fs::read(path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                tracing::warn!("reading {} failed: {e}", path.display());
                return Self::default();
            }
        };
        serde_json::from_slice(&text).unwrap_or_else(|e| {
            tracing::warn!("{} can't be read, ignored: {e}", path.display());
            Self::default()
        })
    }

    /// Writes it to `path` whole (another process reading it sees the old one or the new one), readable by this user
    /// alone (0600)
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        json.push(b'\n');
        ictl_fs::write_atomic_path(path, &json, 0o600)
    }
}

#[cfg(test)]
mod tests {
    use ictl_android::identity::{self, Device};

    use super::*;

    fn endpoint(serial: &str, state: EndpointState) -> Endpoint {
        Endpoint { serial: serial.into(), state, transport_id: None, model: None, usb: true }
    }

    fn en<T>(f: impl FnOnce() -> T) -> T {
        ictl_l10n::with_lang(ictl_l10n::Lang::En, f)
    }

    #[test]
    fn unauthorized_maps_to_needs_trust() {
        assert_eq!(state_of(&EndpointState::Unauthorized), Some(DeviceState::NeedsTrust));
        assert_eq!(state_of(&EndpointState::NoPermissions("udev".into())), Some(DeviceState::NeedsTrust));
        assert_eq!(state_of(&EndpointState::Offline), Some(DeviceState::Absent));
        assert_eq!(state_of(&EndpointState::Other("recovery".into())), Some(DeviceState::Absent));
        assert_eq!(state_of(&EndpointState::Device), None);

        // alone, it is the state, and why is said
        let found = Found { unusable: vec![endpoint("0A1B2C3D4E5F", EndpointState::Unauthorized)], ..Found::default() };
        let (state, reason) = en(|| unpicked(&found, None));
        assert_eq!(state, DeviceState::NeedsTrust);
        assert_eq!(reason.as_deref(), Some("0A1B2C3D4E5F hasn't allowed USB debugging yet: tap “Allow” on the device"));
        // the one pinned, by its serial
        let pinned = DeviceId::Real("0A1B2C3D4E5F".into());
        assert_eq!(unpicked(&found, Some(&pinned)).0, DeviceState::NeedsTrust);
        // another device's state isn't the pinned one's
        let other = DeviceId::Real("9Z8Y7X".into());
        assert_eq!(unpicked(&found, Some(&other)), (DeviceState::Absent, None));
    }

    #[test]
    fn every_unusable_state_says_why() {
        let reason = |state| en(|| endpoint_reason(&endpoint("S1", state)));
        assert_eq!(reason(EndpointState::Device), None);
        assert_eq!(reason(EndpointState::Offline).as_deref(), Some("S1 is offline in adb"));
        assert_eq!(
            reason(EndpointState::NoPermissions("(user in plugdev group; are your udev rules wrong?)".into()))
                .as_deref(),
            Some("adb has no permission to use S1: (user in plugdev group; are your udev rules wrong?)")
        );
        assert_eq!(
            reason(EndpointState::Other("recovery".into())).as_deref(),
            Some("S1 is in the recovery state and can't be used")
        );
    }

    #[test]
    fn warnings_are_in_the_reason() {
        let emulator = |serial: &str| {
            let props = [("ro.boot.qemu.avd_name".to_owned(), "Pixel_9a".to_owned())].into();
            (endpoint(serial, EndpointState::Device), identity::device_id(&props, serial))
        };
        let (devices, warnings): (Vec<Device>, _) =
            en(|| identity::group(vec![emulator("emulator-5554"), emulator("emulator-5556")]));
        let found = Found { devices, warnings, ..Found::default() };
        let (state, reason) = en(|| unpicked(&found, None));
        assert_eq!(state, DeviceState::Absent);
        assert_eq!(
            reason.as_deref(),
            Some("Two emulators are running the AVD Pixel_9a, so it cannot be told which device is which")
        );
    }

    #[test]
    fn selection_is_saved_whole_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("android-state.json");
        assert_eq!(Saved::load(&path), Saved::default(), "no file: nothing selected");
        let saved = Saved { selected: Some("emulator:Pixel_9a".into()) };
        saved.save(&path).unwrap();
        assert_eq!(Saved::load(&path), saved);
        let json: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(json, serde_json::json!({"selected": "emulator:Pixel_9a"}));
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        // nothing left beside it
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        Saved::default().save(&path).unwrap();
        assert_eq!(Saved::load(&path).selected, None);
    }

    #[test]
    fn a_state_file_that_cannot_be_read_selects_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("android-state.json");
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(Saved::load(&path), Saved::default());
        assert_eq!(std::fs::read(&path).unwrap(), b"not json", "left as it is");
    }
}
