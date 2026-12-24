//! What the daemon keeps to unlock a phone with its PIN: each device's passcode file and its record of auto-unlock
//! being disabled after a failure. The iOS daemon's layout (`ictl-daemon/src/config.rs`), under the same root:
//! `<root>/secrets/passcodes/<NAME>` and `<root>/secrets/unlock-disabled` ([`ictl_unlock::DisableStore`]).
//!
//! The passcode is read here and never logged: a file that isn't a PIN is named in the log, not quoted.

use std::io;
use std::path::{Path, PathBuf};

use ictl_android::identity::DeviceId;
use ictl_unlock::{DeviceFlag, DisableStore};

/// The shortest and longest PIN Android takes
const PIN_LEN: std::ops::RangeInclusive<usize> = 4..=16;

/// The name of a device's passcode file (and of its disable record): the iOS daemon's rule, its ASCII letters and
/// digits and `-` upper-cased, anything else `_`
pub fn passcode_name(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c.to_ascii_uppercase() } else { '_' }).collect()
}

/// `text` as a PIN: 4 to 16 ASCII digits once trimmed
fn pin(text: &str) -> Option<&str> {
    let text = text.trim();
    (PIN_LEN.contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit())).then_some(text)
}

/// Where the passcodes and the disable records of one installation are ([`crate::Config::root`])
#[derive(Debug, Clone)]
pub struct Secrets {
    root: PathBuf,
}

impl Secrets {
    pub fn new(root: &Path) -> Self {
        Self { root: root.to_owned() }
    }

    /// The directory the passcode files are in
    fn passcodes_dir(&self) -> PathBuf {
        self.root.join("secrets/passcodes")
    }

    /// The file the passcode of `id` is kept in (it needn't exist)
    pub fn passcode_file(&self, id: &DeviceId) -> PathBuf {
        self.passcodes_dir().join(passcode_name(&id.to_string()))
    }

    /// The passcode saved for `id`. `None`: no file, or one that isn't a PIN (the warning names the file, never its
    /// content). Other errors as they are
    pub fn read_passcode(&self, id: &DeviceId) -> io::Result<Option<String>> {
        let file = self.passcode_file(id);
        let Some(text) = read_text(&file)? else { return Ok(None) };
        match pin(&text) {
            Some(p) => Ok(Some(p.to_owned())),
            None => {
                tracing::warn!(
                    "{}",
                    ictl_l10n::log_trf!(
                        "锁屏密码文件 {} 的内容不是 4 到 16 位数字，不会用它解锁",
                        "The passcode file {} isn't 4 to 16 digits, so it isn't used to unlock",
                        file.display()
                    )
                );
                Ok(None)
            }
        }
    }

    /// Whether a PIN is saved for `id`: [`Self::read_passcode`] without the warning, for what is asked often
    pub fn has_passcode(&self, id: &DeviceId) -> bool {
        matches!(read_text(&self.passcode_file(id)), Ok(Some(text)) if pin(&text).is_some())
    }

    /// The records of auto-unlock disabled after a failure, one per device, shared with the iOS daemon's layout
    pub fn disabled(&self) -> DisableStore {
        DisableStore::new(self.root.join("secrets/unlock-disabled"), self.root.join("logs/UNLOCK-DISABLED"))
    }

    /// The record of `id`
    pub fn flag(&self, id: &DeviceId) -> DeviceFlag {
        self.disabled().device(&id.to_string())
    }
}

/// The file's text; `None` when it isn't there
fn read_text(file: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(file) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(text: &str) -> DeviceId {
        DeviceId::parse(text).unwrap()
    }

    fn save(s: &Secrets, device: &DeviceId, text: &str) {
        let file = s.passcode_file(device);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    #[test]
    fn passcode_name_matches_the_ios_rule() {
        assert_eq!(passcode_name("0a1b2c3d4e5f"), "0A1B2C3D4E5F");
        assert_eq!(passcode_name("emulator:ictl-ci"), "EMULATOR_ICTL-CI");
    }

    #[test]
    fn files_are_under_the_roots_secrets() {
        let s = Secrets::new(Path::new("/r"));
        assert_eq!(s.passcode_file(&id("emulator:ictl-ci")), Path::new("/r/secrets/passcodes/EMULATOR_ICTL-CI"));
        assert_eq!(s.disabled().dir(), Path::new("/r/secrets/unlock-disabled"));
    }

    #[test]
    fn read_passcode_missing_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Secrets::new(tmp.path());
        assert_eq!(s.read_passcode(&id("0A1B2C3D4E5F")).unwrap(), None);
        assert!(!s.has_passcode(&id("0A1B2C3D4E5F")));
    }

    #[test]
    fn read_passcode_rejects_non_digits_and_bad_lengths() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Secrets::new(tmp.path());
        let device = id("emulator:ictl-ci");
        for bad in ["12a4", "123", "12345678901234567", "", "12 34", "١٢٣٤"] {
            save(&s, &device, bad);
            assert_eq!(s.read_passcode(&device).unwrap(), None, "{bad:?}");
            assert!(!s.has_passcode(&device), "{bad:?}");
        }
        for (good, want) in [("1234\n", "1234"), ("1234", "1234"), ("1234567890123456", "1234567890123456")] {
            save(&s, &device, good);
            assert_eq!(s.read_passcode(&device).unwrap().as_deref(), Some(want));
            assert!(s.has_passcode(&device));
        }
    }

    #[test]
    fn a_flag_is_per_device() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Secrets::new(tmp.path());
        let (a, b) = (id("emulator:ictl-ci"), id("0A1B2C3D4E5F"));
        s.flag(&a).disable("t").unwrap();
        assert!(s.flag(&a).is_disabled());
        assert!(!s.flag(&b).is_disabled());
        s.flag(&a).clear().unwrap();
        assert!(!s.flag(&a).is_disabled());
    }
}
