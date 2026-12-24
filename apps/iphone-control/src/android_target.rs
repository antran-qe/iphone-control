//! Which Android phone `passcode` is for. The passcode file is named after the id the daemon controls the phone by
//! (`ictl_android::identity::DeviceId`), so the id used here must be that one, or the passcode lands in a file the
//! daemon never reads, or on the wrong phone.

use std::path::Path;

use anyhow::bail;
use ictl_android::identity::DeviceId;
use ictl_android_daemon::devices::{PropsCache, discover};
use ictl_daemon::protocol::DeviceInfo;

/// Whether the phones adb reaches have to be listed to choose: not when the daemon says which one it controls and no
/// `--device` was given, nor for `clear --device` (any id parses: the passcode of a phone that was unplugged can go)
fn needs_adb(current: Option<&DeviceInfo>, query: Option<&str>, for_set: bool) -> bool {
    match query {
        None => current.is_none(),
        Some(q) => for_set && !current.is_some_and(|c| c.udid.eq_ignore_ascii_case(q)),
    }
}

/// The phone the command is for.
///
/// - No `query`: the one the daemon controls (`current`), else the only one of `found`; several, none: refused.
/// - A `query` (an id, matched on the whole id, case-insensitive): for `set` it must be the one the daemon controls
///   or one of `found`; for `clear` any id that parses is taken, so a phone that is no longer plugged in can be
///   cleaned up
pub(crate) fn pick_android_target(
    current: Option<&DeviceInfo>,
    found: &[DeviceInfo],
    query: Option<&str>,
    for_set: bool,
) -> anyhow::Result<DeviceInfo> {
    let Some(query) = query.map(str::trim) else {
        if let Some(c) = current {
            return Ok(c.clone());
        }
        return match found {
            [one] => Ok(one.clone()),
            [] => bail!(
                "{}",
                ictl_l10n::tr!(
                    "没接 Android 设备：用数据线接好，并在开发者选项里打开 USB 调试",
                    "No Android device connected: plug it in with a data cable and turn on USB debugging in Developer options"
                )
            ),
            _ => bail!(
                "{}",
                ictl_l10n::trf!(
                    "接着 {} 台设备，不知道是哪台：加 --device 指定其中一个 ID：{}",
                    "{} devices connected, not sure which one: pass --device with one of these IDs: {}",
                    found.len(),
                    found.iter().map(|d| d.udid.as_str()).collect::<Vec<_>>().join(", ")
                )
            ),
        };
    };
    let known = current.into_iter().chain(found).find(|d| d.udid.eq_ignore_ascii_case(query));
    if let Some(d) = known {
        return Ok(d.clone());
    }
    if for_set {
        let ids: Vec<&str> = found.iter().map(|d| d.udid.as_str()).collect();
        bail!(
            "{}",
            ictl_l10n::trf!(
                "{} 不是接着的设备的 ID（接着的：{}）；ID 要写完整",
                "{} is not the ID of a connected device (connected: {}); give the whole ID",
                query,
                if ids.is_empty() { "-".to_owned() } else { ids.join(", ") }
            )
        );
    }
    match DeviceId::parse(query) {
        Some(id) => Ok(DeviceInfo { udid: id.to_string(), ..Default::default() }),
        None => bail!("{}", ictl_l10n::tr!("设备 ID 是空的", "The device ID is empty")),
    }
}

/// A device id for the prompts: the `emulator:` prefix kept, of the rest the last 4 characters kept and the others
/// `•` (a rest of fewer than 5 characters is all `•`). The refusal that lists ids to pass to `--device` shows them whole
pub(crate) fn mask_device_id(id: &str) -> String {
    let (prefix, rest) = match id.strip_prefix("emulator:") {
        Some(rest) => ("emulator:", rest),
        None => ("", id),
    };
    let n = rest.chars().count();
    let keep = if n < 5 { 0 } else { 4 };
    let tail: String = rest.chars().skip(n - keep).collect();
    format!("{prefix}{}{tail}", "•".repeat(n - keep))
}

/// The phone `passcode` is for, with its label for people (the id masked, [`mask_device_id`]): asks the daemon which phone it controls, and lists what adb reaches
/// (the daemon's own code, so the ids are the daemon's) only when that doesn't settle it
pub(crate) async fn android_target(
    socket: &Path,
    cfg: &ictl_android_daemon::Config,
    query: Option<&str>,
    for_set: bool,
) -> anyhow::Result<(DeviceId, String)> {
    let current = crate::client::snapshot(socket).await.ok().and_then(|s| s.device);
    let found = if needs_adb(current.as_ref(), query, for_set) {
        let found = discover(&cfg.adb, &mut PropsCache::new()).await.map_err(|e| {
            anyhow::anyhow!(
                "{}",
                ictl_l10n::trf!("读不到 adb 的设备列表：{}", "Can't list the devices adb reaches: {}", e)
            )
        })?;
        found.devices.iter().map(|d| found.info(&d.id)).collect()
    } else {
        Vec::new()
    };
    let info = pick_android_target(current.as_ref(), &found, query, for_set)?;
    let id = DeviceId::parse(&info.udid)
        .ok_or_else(|| anyhow::anyhow!("{}", ictl_l10n::tr!("设备 ID 是空的", "The device ID is empty")))?;
    // the label is for the prompts: model and the id masked
    let shown = DeviceInfo { udid: mask_device_id(&info.udid), ..info };
    Ok((id, ictl_android_daemon::devices::device_label(&shown)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phone(id: &str) -> DeviceInfo {
        DeviceInfo { udid: id.to_owned(), name: "Phone".into(), ..Default::default() }
    }

    #[test]
    fn daemon_current_device_wins() {
        let current = phone("0A1B2C3D4E5F");
        let found = [phone("0A1B2C3D4E5F"), phone("emulator:ictl-ci")];
        let got = pick_android_target(Some(&current), &found, None, true).unwrap();
        assert_eq!(got.udid, "0A1B2C3D4E5F");
        // even when adb lists nothing now
        assert_eq!(pick_android_target(Some(&current), &[], None, false).unwrap().udid, "0A1B2C3D4E5F");
    }

    #[test]
    fn one_found_device_is_taken() {
        let got = pick_android_target(None, &[phone("emulator:ictl-ci")], None, true).unwrap();
        assert_eq!(got.udid, "emulator:ictl-ci");
    }

    #[test]
    fn two_devices_without_device_are_refused() {
        let found = [phone("0A1B2C3D4E5F"), phone("emulator:ictl-ci")];
        let err = pick_android_target(None, &found, None, true).unwrap_err().to_string();
        assert!(err.contains("0A1B2C3D4E5F") && err.contains("emulator:ictl-ci"), "{err}");
    }

    #[test]
    fn no_device_is_refused() {
        assert!(pick_android_target(None, &[], None, true).is_err());
        assert!(pick_android_target(None, &[], None, false).is_err());
    }

    #[test]
    fn set_needs_a_connected_id_clear_does_not() {
        let found = [phone("0A1B2C3D4E5F"), phone("emulator:ictl-ci")];
        // the whole id, whatever its case
        assert_eq!(pick_android_target(None, &found, Some("0a1b2c3d4e5f"), true).unwrap().udid, "0A1B2C3D4E5F");
        assert_eq!(pick_android_target(None, &found, Some("EMULATOR:ICTL-CI"), true).unwrap().udid, "emulator:ictl-ci");
        // a part of it, or one that isn't there, isn't
        assert!(pick_android_target(None, &found, Some("0A1B"), true).is_err());
        assert!(pick_android_target(None, &found, Some("0FFFFFFFFFFF"), true).is_err());
        assert!(pick_android_target(None, &[], Some("0A1B2C3D4E5F"), true).is_err());
        // clear takes any id, found or not
        assert_eq!(pick_android_target(None, &found, Some("0FFFFFFFFFFF"), false).unwrap().udid, "0FFFFFFFFFFF");
        assert_eq!(pick_android_target(None, &[], Some("emulator:gone"), false).unwrap().udid, "emulator:gone");
        // but an empty one names nothing
        assert!(pick_android_target(None, &found, Some(" "), false).is_err());
        // the one the daemon controls counts as connected
        let current = phone("0A1B2C3D4E5F");
        assert!(pick_android_target(Some(&current), &[], Some("0a1b2c3d4e5f"), true).is_ok());
    }

    #[test]
    fn the_id_in_the_prompts_is_masked_but_for_its_last_4() {
        assert_eq!(mask_device_id("0A1B2C3D4E5F"), "••••••••4E5F");
        assert_eq!(mask_device_id("emulator:ictl-ci"), "emulator:•••l-ci");
        assert_eq!(mask_device_id("AB12"), "••••");
        assert_eq!(mask_device_id("AB123"), "•B123");
        assert_eq!(mask_device_id("emulator:ab"), "emulator:••");
        assert_eq!(mask_device_id(""), "");
        for id in ["0A1B2C3D4E5F", "emulator:ictl-ci"] {
            assert_eq!(mask_device_id(id).chars().count(), id.chars().count(), "{id}");
        }
        // the refusal that lists the ids to pass to --device keeps them whole
        let found = [phone("0A1B2C3D4E5F"), phone("emulator:ictl-ci")];
        let err = pick_android_target(None, &found, None, true).unwrap_err().to_string();
        assert!(err.contains("0A1B2C3D4E5F") && !err.contains('•'), "{err}");
    }

    #[test]
    fn adb_is_listed_only_when_the_daemon_and_the_id_do_not_settle_it() {
        let current = phone("0A1B2C3D4E5F");
        assert!(!needs_adb(Some(&current), None, true));
        assert!(needs_adb(None, None, false));
        assert!(!needs_adb(None, Some("0A1B2C3D4E5F"), false));
        assert!(needs_adb(None, Some("0A1B2C3D4E5F"), true));
        assert!(!needs_adb(Some(&current), Some("0a1b2c3d4e5f"), true));
        assert!(needs_adb(Some(&current), Some("emulator:ictl-ci"), true));
    }
}
