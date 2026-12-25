//! What is remembered of each phone Wi-Fi control was turned on for: one small file per phone, in a directory every
//! instance on the host shares ([`crate::Config::wifi_dir`]), so any of them tells a network connection that is
//! meant from one that is only there.

use std::path::PathBuf;

use ictl_android::identity::{DeviceId, lease_file_name};
use serde::{Deserialize, Serialize};

/// One phone Wi-Fi control is turned on for
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WifiRecord {
    /// The phone's id ([`DeviceId`] as text)
    pub(crate) id: String,
    /// Where adb reaches it: `<ip>:5555`
    pub(crate) address: String,
    /// When it was turned on, in Unix seconds
    pub(crate) enabled_at: u64,
}

/// The records' directory
pub(crate) struct WifiRecords {
    dir: PathBuf,
}

impl WifiRecords {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path(&self, id: &DeviceId) -> PathBuf {
        self.dir.join(format!("{}.json", lease_file_name(id)))
    }

    /// Every record there is. A missing directory is none; a file that can't be read or understood is skipped
    pub(crate) fn load_all(&self) -> Vec<WifiRecord> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        paths.sort();
        paths
            .into_iter()
            .filter_map(|path| match read(&path) {
                Ok(record) => Some(record),
                Err(e) => {
                    tracing::debug!("Wi-Fi record {} skipped: {e}", path.display());
                    None
                }
            })
            .collect()
    }

    /// The record of the phone `id`, if there is one that can be read
    pub(crate) fn get(&self, id: &DeviceId) -> Option<WifiRecord> {
        read(&self.path(id)).ok()
    }

    /// Keep `record`: written whole to a temporary file beside it and renamed into place, so a reader never sees half
    #[cfg_attr(not(test), allow(dead_code, reason = "written by `wifi on` and `wifi off`, a later task"))]
    pub(crate) fn save(&self, record: &WifiRecord) -> std::io::Result<()> {
        let id = DeviceId::parse(&record.id)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a device id"))?;
        std::fs::create_dir_all(&self.dir)?;
        let path = self.path(&id);
        let temp = path.with_extension("json.tmp");
        let json = serde_json::to_vec_pretty(record).map_err(std::io::Error::other)?;
        std::fs::write(&temp, json)?;
        std::fs::rename(&temp, &path).inspect_err(|_| {
            let _ = std::fs::remove_file(&temp);
        })
    }

    /// Forget the phone `id`: whether there was a record to remove
    #[cfg_attr(not(test), allow(dead_code, reason = "written by `wifi on` and `wifi off`, a later task"))]
    pub(crate) fn remove(&self, id: &DeviceId) -> std::io::Result<bool> {
        match std::fs::remove_file(self.path(id)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

fn read(path: &std::path::Path) -> Result<WifiRecord, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> WifiRecord {
        WifiRecord { id: "0A1B2C3D4E5F".into(), address: "192.0.2.10:5555".into(), enabled_at: 1_800_000_000 }
    }

    fn phone() -> DeviceId {
        DeviceId::Real("0A1B2C3D4E5F".into())
    }

    #[test]
    fn save_then_get_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let records = WifiRecords::new(dir.path().join("wifi"));
        records.save(&record()).unwrap();
        assert_eq!(records.get(&phone()), Some(record()));
        assert!(dir.path().join("wifi").join(format!("{}.json", lease_file_name(&phone()))).is_file());
    }

    #[test]
    fn remove_reports_whether_there_was_one() {
        let dir = tempfile::tempdir().unwrap();
        let records = WifiRecords::new(dir.path().to_owned());
        records.save(&record()).unwrap();
        assert!(records.remove(&phone()).unwrap());
        assert!(!records.remove(&phone()).unwrap());
        assert_eq!(records.get(&phone()), None);
    }

    #[test]
    fn load_all_skips_garbage_and_survives_a_missing_dir() {
        let dir = tempfile::tempdir().unwrap();
        let wifi = dir.path().join("wifi");
        let records = WifiRecords::new(wifi.clone());
        assert!(records.load_all().is_empty());
        records.save(&record()).unwrap();
        std::fs::write(wifi.join("garbage.json"), "not json").unwrap();
        assert_eq!(records.load_all(), vec![record()]);
    }

    #[test]
    fn save_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let records = WifiRecords::new(dir.path().to_owned());
        records.save(&record()).unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
