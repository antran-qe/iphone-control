//! Device leases, as the iOS daemon has them (`ictl-daemon/src/lease.rs`): one process at a time works with a device.
//!
//! A lease is `flock(LOCK_EX)` on `<dir>/<lease_file_name(id)>.lock`. The file is only ever created, never removed or
//! replaced, so every process locks the same inode; the kernel lets go of the lock when the holder ends, however it
//! ends. Who holds a lease is what `flock` says, nothing else.
//!
//! The holder writes a short description of itself into the file ([`Holder`]), padded to 512 bytes at offset
//! 0. It is a hint for others to show: it may be half written or out of date, and the one of a process that no longer
//! exists is ignored.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::time::Duration;

use ictl_android::identity::{DeviceId, lease_file_name};
use serde::{Deserialize, Serialize};

/// The hint's size in the file: written whole each time, so a shorter one leaves nothing of a longer one behind
const HINT_LEN: usize = 512;
const INSTANCE: &str = "instance:";
const CLAIM_ATTEMPTS: usize = 3;
const CLAIM_RETRY_GAP: Duration = Duration::from_millis(5);

/// Who holds a lease, as the holder describes itself (a hint, see the module)
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    /// `instance:<name>`, `instance:default` for the default instance
    pub by: String,
    pub pid: u32,
    /// The device's name
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub model: String,
    /// The Android version
    #[serde(default)]
    pub android: String,
}

impl Holder {
    /// The instance `name` (`default` for the default one) controlling the device, this process
    pub fn instance(name: &str) -> Self {
        Self { by: format!("{INSTANCE}{name}"), pid: std::process::id(), ..Self::default() }
    }

    /// The instance controlling the device; `None` for a hint that isn't an instance's
    pub fn instance_name(&self) -> Option<&str> {
        self.by.strip_prefix(INSTANCE)
    }
}

/// A held lease; let go of when dropped
#[derive(Debug)]
pub struct Lease {
    lock: ictl_fs::FileLock,
    id: DeviceId,
    described: Holder,
}

impl Lease {
    /// Whether this is the lease of `id`
    pub fn is_for(&self, id: &DeviceId) -> bool {
        &self.id == id
    }

    /// Writes the hint again when it changed
    pub fn describe(&mut self, holder: Holder) -> io::Result<()> {
        if holder == self.described {
            return Ok(());
        }
        write_hint(self.lock.file(), &holder)?;
        self.described = holder;
        Ok(())
    }
}

/// What [`try_claim`] found
#[derive(Debug)]
pub enum Claim {
    Got(Lease),
    /// Someone else holds it; what it says of itself, if that can be read and its process is still there
    Held(Option<Holder>),
}

/// Takes the lease of `id` in `dir` if no one holds it, describing the holder as `holder`. Never waits beyond a few
/// tries a few milliseconds apart: a reader of the hint holds a shared lock for an instant on a lease no one holds
pub fn try_claim(dir: &Path, id: &DeviceId, holder: &Holder) -> io::Result<Claim> {
    ictl_fs::ensure_private_dir(dir)?;
    // std opens with O_CLOEXEC: a child the daemon starts doesn't keep the lease after it ends
    let mut file = ictl_fs::open_lock_file(&dir.join(format!("{}.lock", lease_file_name(id))), 0o600)?;
    for attempt in 1..=CLAIM_ATTEMPTS {
        match ictl_fs::FileLock::try_lock_exclusive_file(file) {
            Ok(lock) => {
                write_hint(lock.file(), holder)?;
                return Ok(Claim::Got(Lease { lock, id: id.clone(), described: holder.clone() }));
            }
            Err((f, e)) if e.kind() == io::ErrorKind::WouldBlock => {
                file = f;
                if attempt < CLAIM_ATTEMPTS {
                    std::thread::sleep(CLAIM_RETRY_GAP);
                }
            }
            Err((_, e)) => return Err(e),
        }
    }
    Ok(Claim::Held(read_hint(&file).filter(|h| pid_alive(h.pid))))
}

/// What the holder of `id`'s lease in `dir` says of itself, without taking the lease (as the iOS daemon's
/// `lease::holder`): `None` when no one holds it, the hint can't be read, or its process has ended. Nothing is created:
/// a lease no one ever took has no file
pub fn holder(dir: &Path, id: &DeviceId) -> Option<Holder> {
    let file = ictl_fs::open_read_no_follow(&dir.join(format!("{}.lock", lease_file_name(id)))).ok()?;
    let probe = file.try_clone().ok()?;
    // a shared lock is refused while an exclusive one is held; any other error says nothing
    match ictl_fs::FileLock::try_lock_shared_file(probe) {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => read_hint(&file).filter(|h| pid_alive(h.pid)),
        _ => None,
    }
}

/// Whether the process `pid` exists (`kill(pid, 0)`; a process of another user counts). Zero and what is no pid are
/// not processes
fn pid_alive(pid: u32) -> bool {
    let Ok(raw) = libc::pid_t::try_from(pid) else { return false };
    if raw <= 0 {
        return false;
    }
    // SAFETY: signal 0 only probes that the process exists, nothing is delivered
    if unsafe { libc::kill(raw, 0) } == 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// `holder` as one [`HINT_LEN`]-byte record, padded with spaces. A description too long for it loses its display
/// fields first, whole characters at a time
fn encode_hint(holder: &Holder) -> io::Result<Vec<u8>> {
    let mut trimmed = holder.clone();
    loop {
        let mut buf = serde_json::to_vec(&trimmed).map_err(io::Error::other)?;
        if buf.len() <= HINT_LEN {
            buf.resize(HINT_LEN, b' ');
            return Ok(buf);
        }
        let field = [&mut trimmed.name, &mut trimmed.model, &mut trimmed.android, &mut trimmed.by]
            .into_iter()
            .find(|f| !f.is_empty());
        match field {
            Some(f) => {
                f.pop();
            }
            None => return Err(io::Error::new(io::ErrorKind::InvalidData, "lease hint does not fit")),
        }
    }
}

fn write_hint(file: &File, holder: &Holder) -> io::Result<()> {
    file.write_all_at(&encode_hint(holder)?, 0)
}

fn read_hint(file: &File) -> Option<Holder> {
    let mut buf = vec![0; HINT_LEN];
    let n = file.read_at(&mut buf, 0).ok()?;
    serde_json::from_slice(buf[..n].trim_ascii()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> DeviceId {
        DeviceId::Emulator("Pixel_9a_automation".into())
    }

    fn got(c: Claim) -> Lease {
        match c {
            Claim::Got(l) => l,
            other => panic!("not claimed: {other:?}"),
        }
    }

    #[test]
    fn claim_twice_is_held_with_hint() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("devices");
        let first = got(try_claim(&dir, &id(), &Holder::instance("a")).unwrap());
        assert!(first.is_for(&id()));
        assert!(!first.is_for(&DeviceId::Real("0A1B2C3D4E5F".into())));
        match try_claim(&dir, &id(), &Holder::instance("b")).unwrap() {
            Claim::Held(Some(h)) => {
                assert_eq!(h.by, "instance:a");
                assert_eq!(h.instance_name(), Some("a"));
                assert_eq!(h.pid, std::process::id());
            }
            other => panic!("{other:?}"),
        }
        drop(first);
        let _again = got(try_claim(&dir, &id(), &Holder::instance("b")).unwrap());
    }

    #[test]
    fn holder_is_read_without_taking_the_lease() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(holder(tmp.path(), &id()), None, "never taken: no file");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0, "nothing created");
        let lease = got(try_claim(tmp.path(), &id(), &Holder::instance("a")).unwrap());
        assert_eq!(holder(tmp.path(), &id()).and_then(|h| h.instance_name().map(str::to_owned)).as_deref(), Some("a"));
        drop(lease);
        assert_eq!(holder(tmp.path(), &id()), None, "let go of");
        // read, not taken: anyone may take it now
        let _again = got(try_claim(tmp.path(), &id(), &Holder::instance("b")).unwrap());
    }

    #[test]
    fn lease_file_name_is_used() {
        let tmp = tempfile::tempdir().unwrap();
        let _lease = got(try_claim(tmp.path(), &id(), &Holder::instance("default")).unwrap());
        let path = tmp.path().join(format!("{}.lock", lease_file_name(&id())));
        assert!(path.is_file(), "{path:?}");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1, "one file per device");
    }

    #[test]
    fn dead_holder_hint_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let mut lease = got(try_claim(tmp.path(), &id(), &Holder::instance("a")).unwrap());
        lease.describe(Holder { pid: u32::MAX - 1, ..Holder::instance("a") }).unwrap();
        assert!(matches!(try_claim(tmp.path(), &id(), &Holder::instance("b")).unwrap(), Claim::Held(None)));
    }

    #[test]
    fn hint_is_padded_and_a_shorter_one_leaves_nothing_of_a_longer() {
        let tmp = tempfile::tempdir().unwrap();
        let mut lease = got(try_claim(tmp.path(), &id(), &Holder::instance("a")).unwrap());
        let long = Holder { name: "n".repeat(300), model: "m".repeat(300), ..Holder::instance("a") };
        lease.describe(long).unwrap();
        let path = tmp.path().join(format!("{}.lock", lease_file_name(&id())));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), HINT_LEN as u64);
        lease.describe(Holder { android: "16".into(), ..Holder::instance("a") }).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), HINT_LEN as u64);
        match try_claim(tmp.path(), &id(), &Holder::instance("b")).unwrap() {
            Claim::Held(Some(h)) => assert_eq!((h.name.as_str(), h.model.as_str(), h.android.as_str()), ("", "", "16")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_long_multibyte_hint_still_reads_back() {
        let tmp = tempfile::tempdir().unwrap();
        let mut lease = got(try_claim(tmp.path(), &id(), &Holder::instance("a")).unwrap());
        lease.describe(Holder { name: "测试📱\"设备\"".repeat(60), ..Holder::instance("a") }).unwrap();
        match try_claim(tmp.path(), &id(), &Holder::instance("b")).unwrap() {
            Claim::Held(Some(h)) => assert_eq!(h.instance_name(), Some("a")),
            other => panic!("{other:?}"),
        }
    }
}
