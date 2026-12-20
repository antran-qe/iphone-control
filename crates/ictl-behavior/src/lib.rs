//! A copy of the decision layer of `ictl-daemon/src/tools/` for the Android daemon.
//!
//! The iOS daemon does not depend on this crate and its code is not touched: the pure
//! functions that decide what a tool does (as opposed to talking to a device) are copied
//! here so Android can share their behaviour without editing iOS files.
//!
//! Where each copied item came from is recorded in `ios-sources.json` (source file, item,
//! copy location, and the SHA-256 of the original's text). `tests/check_behavior_sync.py`
//! re-hashes the originals and reports `CHANGED` or `MISSING`. When it reports, read the
//! diff of the original (`git log -p -- <source>`), port the change or decide to skip it,
//! then run `python3 tests/check_behavior_sync.py --update`.
//!
//! See section 5.2 of the Android spec.

pub use ictl_protocol as protocol;

#[cfg(any(test, feature = "fake"))]
pub mod fake;
pub mod notes;
pub mod run;
pub mod scroll;
pub mod selector;
pub mod settle;
pub mod surface;
pub mod target;
pub mod wait;

pub use surface::{CachedShot, Caches, Failure, LockCheck, Surface, Swiped};
