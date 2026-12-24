//! What a daemon remembers across a restart: whether the last run ended cleanly, and when it last told about a restart.
//! The daemon's own text for it belongs to the daemon; this module only decides whether there is something to tell.
//!
//! While running, the daemon records its live marker in a run-state file (independent of the daemon's state file and
//! device lock so a watchdog thread can write it safely even when those are wedged). On a clean shutdown
//! (`SIGTERM`/`SIGINT`), the marker is cleared once the daemon's own shutdown completes. A watchdog that is about to
//! `std::process::exit(1)` records its exit reason and silence duration in the same file first.
//!
//! On the next startup (once the single-instance lock is held):
//! - If a `watchdog` record is present, the previous daemon was killed by the watchdog;
//! - Otherwise if a `running` marker is still present, the previous daemon exited unexpectedly (crash, OOM, `SIGKILL`,
//!   or power loss);
//! - Otherwise the previous shutdown was clean (or this is the first start), and nothing is reported.
//!
//! The caller logs every abnormal restart. External notifications use a persisted [`ALERT_COOLDOWN`] (30 min) so a
//! crash loop cannot flood the user; suppressed restarts are counted and summarized once the cooldown expires (within
//! 1 hour).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Minimum interval between external abnormal-restart alerts persisted across daemon restarts (anti-storm cooldown).
pub const ALERT_COOLDOWN: Duration = Duration::from_secs(30 * 60);
/// Rolling window (seconds) for counting recent abnormal restarts and keeping suppressed counts relevant.
const RECENT_WINDOW: u64 = 3600;
/// Cap on persisted recent-restart timestamps so the state file stays tiny even under extreme restart loops.
const MAX_RECENT_TIMESTAMPS: usize = 1024;
/// Small backward clock adjustment (NTP) kept inside cooldown; larger future skew resets stale timestamps.
const CLOCK_SKEW_TOLERANCE: u64 = 60;

/// Why the previous daemon exited abnormally before this one started
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RestartReason {
    /// The watchdog found no heartbeat progress for `silent_secs` and exited so the service manager restarts it
    Watchdog { silent_secs: u64 },
    /// The previous daemon disappeared without a clean shutdown (crash, OOM, SIGKILL, power loss)
    Unexpected,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct PersistedRunState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    running: Option<RunningInstance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    watchdog: Option<WatchdogExit>,
    #[serde(default)]
    alert: AlertThrottle,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct RunningInstance {
    pid: u32,
    started_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct WatchdogExit {
    pid: u32,
    silent_secs: u64,
    at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct AlertThrottle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_sent_at: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero")]
    suppressed: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    suppressed_last_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recent_restarts: Vec<u64>,
}

/// What to tell the user about an abnormal restart (its words are the daemon's)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestartAlert {
    pub reason: RestartReason,
    /// Abnormal restarts recorded within the last hour (including this one).
    pub recent: u32,
    /// Restarts withheld during the cooldown since the previous alert, folded into this one.
    pub suppressed: u32,
}

/// Finding returned by [`RunState::on_startup`] when the previous daemon did not shut down cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbnormalRestart {
    pub reason: RestartReason,
    pub previous_pid: u32,
    /// Abnormal restarts recorded within the last hour (including this one).
    pub recent: u32,
    /// `Some(total_suppressed)` when an external notification was withheld due to active cooldown.
    pub suppressed_by_cooldown: Option<u32>,
    /// What to send asynchronously (`None` if no channels are configured or suppressed by cooldown).
    pub alert: Option<RestartAlert>,
}

/// Coordinates persistent daemon lifecycle markers between startup, clean shutdown, and the watchdog thread.
pub struct RunState {
    path: PathBuf,
    io: Mutex<()>,
    clean_shutdown: AtomicBool,
}

impl RunState {
    pub fn new(path: PathBuf) -> Self {
        Self { path, io: Mutex::new(()), clean_shutdown: AtomicBool::new(false) }
    }

    pub fn is_clean_shutdown(&self) -> bool {
        self.clean_shutdown.load(Ordering::SeqCst)
    }

    /// Inspects the previous run state, updates throttle/live markers on disk, and returns an [`AbnormalRestart`] if
    /// the previous daemon died unexpectedly or was killed by the watchdog.
    pub fn on_startup(&self, notify_configured: bool) -> Option<AbnormalRestart> {
        self.on_startup_at(now_secs(), std::process::id(), notify_configured)
    }

    pub fn on_startup_at(&self, now: u64, pid: u32, notify_configured: bool) -> Option<AbnormalRestart> {
        let _guard = self.io.lock().unwrap_or_else(|p| p.into_inner());
        let (mut state, save_blocked) = load_state(&self.path);

        let previous = if let Some(w) = state.watchdog.take() {
            Some((RestartReason::Watchdog { silent_secs: w.silent_secs }, w.pid))
        } else {
            state.running.as_ref().map(|r| (RestartReason::Unexpected, r.pid))
        };

        // Prune expired rolling timestamps on every startup so steady daemons leave the file clean.
        state.alert.recent_restarts.retain(|&t| within_window(t, now, RECENT_WINDOW));
        if state.alert.suppressed > 0
            && state.alert.suppressed_last_at.is_none_or(|t| !within_window(t, now, RECENT_WINDOW))
        {
            state.alert.suppressed = 0;
            state.alert.suppressed_last_at = None;
        }
        if state.alert.last_sent_at.is_some_and(|t| !in_cooldown(t, now, ALERT_COOLDOWN.as_secs())) {
            state.alert.last_sent_at = None;
        }

        let report = if let Some((reason, previous_pid)) = previous {
            state.alert.recent_restarts.push(now);
            if state.alert.recent_restarts.len() > MAX_RECENT_TIMESTAMPS {
                let extra = state.alert.recent_restarts.len() - MAX_RECENT_TIMESTAMPS;
                state.alert.recent_restarts.drain(..extra);
            }
            let recent = state.alert.recent_restarts.len() as u32;

            let (alert, suppressed_by_cooldown) = if !notify_configured {
                (None, None)
            } else if state.alert.last_sent_at.is_some_and(|t| in_cooldown(t, now, ALERT_COOLDOWN.as_secs())) {
                state.alert.suppressed = state.alert.suppressed.saturating_add(1);
                state.alert.suppressed_last_at = Some(now);
                (None, Some(state.alert.suppressed))
            } else {
                let carried = state.alert.suppressed;
                state.alert.last_sent_at = Some(now);
                state.alert.suppressed = 0;
                state.alert.suppressed_last_at = None;
                (Some(RestartAlert { reason, recent, suppressed: carried }), None)
            };

            Some(AbnormalRestart { reason, previous_pid, recent, suppressed_by_cooldown, alert })
        } else {
            None
        };

        state.running = Some(RunningInstance { pid, started_at: now });
        state.watchdog = None;
        if !save_blocked {
            save_state(&self.path, &state);
        }
        report
    }

    /// Clears the live running marker after the daemon's own shutdown finishes so the next startup knows this exit
    /// was intentional, while preserving persisted anti-storm alert state.
    pub fn mark_clean_shutdown(&self) {
        let _guard = self.io.lock().unwrap_or_else(|p| p.into_inner());
        self.clean_shutdown.store(true, Ordering::SeqCst);
        let (mut state, save_blocked) = load_state(&self.path);
        state.running = None;
        state.watchdog = None;
        if !save_blocked {
            save_state(&self.path, &state);
        }
    }

    /// Persists a watchdog exit marker right before `std::process::exit(1)`. Returns `false` if a clean shutdown has
    /// already completed, telling the watchdog thread to stand down instead of killing a cleanly exiting process.
    pub fn mark_watchdog_exit(&self, silent_secs: u64) -> bool {
        self.mark_watchdog_exit_at(std::process::id(), silent_secs, now_secs())
    }

    pub fn mark_watchdog_exit_at(&self, pid: u32, silent_secs: u64, now: u64) -> bool {
        let _guard = self.io.lock().unwrap_or_else(|p| p.into_inner());
        if self.clean_shutdown.load(Ordering::SeqCst) {
            return false;
        }
        let (mut state, save_blocked) = load_state(&self.path);
        state.watchdog = Some(WatchdogExit { pid, silent_secs, at: now });
        if !save_blocked {
            save_state(&self.path, &state);
        }
        true
    }
}

fn within_window(ts: u64, now: u64, window_secs: u64) -> bool {
    ts <= now.saturating_add(CLOCK_SKEW_TOLERANCE) && now.saturating_sub(ts) <= window_secs
}

fn in_cooldown(last_sent_at: u64, now: u64, cooldown_secs: u64) -> bool {
    if last_sent_at > now {
        // Small backward NTP skew still respects cooldown; a wildly future timestamp does not wedge alerts forever.
        last_sent_at - now <= CLOCK_SKEW_TOLERANCE
    } else {
        now - last_sent_at < cooldown_secs
    }
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// Loads `run-state.json`, returning `(state, save_blocked)`.
/// - `NotFound` returns `(default, false)`.
/// - Non-`NotFound` I/O errors log a warning and block write-back so unreadable files are never clobbered.
/// - Parse errors back up the corrupt file to `run-state.json.corrupt` before continuing with an empty state (blocking
///   write-back if the backup itself fails).
fn load_state(path: &Path) -> (PersistedRunState, bool) {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (PersistedRunState::default(), false),
        Err(e) => {
            tracing::warn!(
                "{}",
                ictl_l10n::log_trf!(
                    "读取 run-state.json 失败（{}），跳过写回以免覆盖原文件：{e}",
                    "Reading run-state.json failed ({}), skipping write-back to avoid overwriting: {e}",
                    path.display()
                )
            );
            return (PersistedRunState::default(), true);
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(s) => (s, false),
        Err(e) => match backup_corrupt_file(path) {
            Ok(backup) => {
                tracing::warn!(
                    "{}",
                    ictl_l10n::log_trf!(
                        "run-state.json 解析失败（已备份到 {}），按空运行状态继续：{e}",
                        "Parsing run-state.json failed (backed up to {}), continuing with an empty run state: {e}",
                        backup.display()
                    )
                );
                (PersistedRunState::default(), false)
            }
            Err(be) => {
                tracing::warn!(
                    "{}",
                    ictl_l10n::log_trf!(
                        "run-state.json 解析失败且备份失败（{be}），跳过写回以免覆盖原文件：{e}",
                        "Parsing run-state.json failed and backing it up failed ({be}), skipping write-back: {e}"
                    )
                );
                (PersistedRunState::default(), true)
            }
        },
    }
}

fn save_state(path: &Path, state: &PersistedRunState) {
    let r = serde_json::to_vec_pretty(state)
        .map_err(std::io::Error::other)
        .and_then(|data| ictl_fs::write_atomic_path_existing(path, &data, 0o600));
    if let Err(e) = r {
        tracing::warn!("{}", ictl_l10n::log_trf!("保存 run-state.json 失败：{e}", "Saving run-state.json failed: {e}"));
    }
}

/// Atomically moves a corrupt JSON file beside itself as `<name>.corrupt` (or `<name>.corrupt.<unix_secs>[.<n>]`
/// when a previous backup already exists so earlier corruptions are never overwritten) and fsyncs its parent directory.
fn backup_corrupt_file(path: &Path) -> std::io::Result<std::path::PathBuf> {
    let base = path.file_name().ok_or_else(|| std::io::Error::other("path has no file name"))?.to_os_string();
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty());

    let try_move_no_clobber = |candidate: &Path| -> std::io::Result<bool> {
        match std::fs::hard_link(path, candidate) {
            Ok(()) => {
                std::fs::remove_file(path)?;
                if let Some(d) = dir {
                    ictl_fs::sync_dir(d)?;
                }
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) if matches!(e.raw_os_error(), Some(libc::EPERM | libc::EOPNOTSUPP | libc::ENOSYS | libc::EXDEV)) => {
                if candidate.try_exists()? {
                    return Ok(false);
                }
                std::fs::rename(path, candidate)?;
                if let Some(d) = dir {
                    ictl_fs::sync_dir(d)?;
                }
                Ok(true)
            }
            Err(e) => Err(e),
        }
    };

    let make_candidate = |suffix: &str| {
        let mut name = base.clone();
        name.push(suffix);
        path.with_file_name(name)
    };

    let first = make_candidate(".corrupt");
    if try_move_no_clobber(&first)? {
        return Ok(first);
    }
    let stamped = make_candidate(&format!(".corrupt.{ts}"));
    if try_move_no_clobber(&stamped)? {
        return Ok(stamped);
    }
    for n in 1u32..=1000 {
        let candidate = make_candidate(&format!(".corrupt.{ts}.{n}"));
        if try_move_no_clobber(&candidate)? {
            return Ok(candidate);
        }
    }
    let fallback = make_candidate(&format!(".corrupt.{ts}.{}", uuid::Uuid::new_v4()));
    if try_move_no_clobber(&fallback)? {
        return Ok(fallback);
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "could not allocate unique .corrupt backup name"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(_tag: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("run-state.json");
        (dir, file)
    }

    #[test]
    fn first_start_and_clean_restart_never_alert() {
        let (_dir, file) = temp_path("clean");
        let rs = RunState::new(file.clone());
        assert!(rs.on_startup_at(10_000, 101, true).is_none(), "first start is clean");
        rs.mark_clean_shutdown();

        let rs2 = RunState::new(file);
        assert!(rs2.on_startup_at(10_005, 102, true).is_none(), "clean shutdown produces no alert");
        rs2.mark_clean_shutdown();
    }

    #[test]
    fn unexpected_exit_is_detected_and_reported_once_per_cooldown() {
        let (_dir, file) = temp_path("unexpected");
        let base = 100_000u64;
        // Start daemon 1, then vanish without clean shutdown (simulated SIGKILL / crash).
        let rs1 = RunState::new(file.clone());
        assert!(rs1.on_startup_at(base, 1001, true).is_none());

        // Daemon 2 starts: detects unexpected exit of pid 1001 and dispatches alert.
        let rs2 = RunState::new(file.clone());
        let r = rs2.on_startup_at(base + 10, 1002, true).expect("abnormal restart detected");
        assert_eq!(r.reason, RestartReason::Unexpected);
        assert_eq!(r.previous_pid, 1001);
        assert_eq!(r.recent, 1);
        assert_eq!(r.suppressed_by_cooldown, None);
        assert_eq!(r.alert, Some(RestartAlert { reason: RestartReason::Unexpected, recent: 1, suppressed: 0 }));

        // Crash loop: 9 more crashes within cooldown must all be suppressed (anti-storm).
        for i in 1..=9u64 {
            let rs = RunState::new(file.clone());
            let r = rs.on_startup_at(base + 10 + i * 5, 1002 + i as u32, true).expect("crash detected");
            assert_eq!(r.reason, RestartReason::Unexpected);
            assert_eq!(r.recent, 1 + i as u32);
            assert_eq!(r.suppressed_by_cooldown, Some(i as u32));
            assert_eq!(r.alert, None, "must suppress crash #{i} during cooldown");
        }

        // After 30-minute cooldown expires, the next crash sends one summary alert with suppressed=9.
        let after_cd = base + 10 + ALERT_COOLDOWN.as_secs();
        let rs_after = RunState::new(file.clone());
        let r = rs_after.on_startup_at(after_cd, 2000, true).expect("crash after cooldown");
        assert_eq!(r.suppressed_by_cooldown, None);
        assert_eq!(r.recent, 11);
        assert_eq!(r.alert, Some(RestartAlert { reason: RestartReason::Unexpected, recent: 11, suppressed: 9 }));

        // Immediate clean restart after that alert neither alerts nor wipes the fresh cooldown.
        rs_after.mark_clean_shutdown();
        let rs_clean = RunState::new(file.clone());
        assert!(rs_clean.on_startup_at(after_cd + 5, 2001, true).is_none());
        // Crashing 1 minute later is still inside the new cooldown window.
        let rs_again = RunState::new(file);
        let r = rs_again.on_startup_at(after_cd + 65, 2002, true).expect("crash after clean restart");
        assert_eq!(r.alert, None);
        assert_eq!(r.suppressed_by_cooldown, Some(1));
    }

    #[test]
    fn watchdog_exit_is_distinguished_from_unexpected_exit_and_cleared_after_consumption() {
        let (_dir, file) = temp_path("watchdog");
        let base = 200_000u64;
        let rs1 = RunState::new(file.clone());
        assert!(rs1.on_startup_at(base, 3001, true).is_none());
        assert!(rs1.mark_watchdog_exit_at(3001, 615, base + 615));

        let rs2 = RunState::new(file.clone());
        let r = rs2.on_startup_at(base + 617, 3002, true).expect("watchdog restart detected");
        assert_eq!(r.reason, RestartReason::Watchdog { silent_secs: 615 });
        assert_eq!(r.previous_pid, 3001);
        assert_eq!(
            r.alert,
            Some(RestartAlert { reason: RestartReason::Watchdog { silent_secs: 615 }, recent: 1, suppressed: 0 })
        );

        // Next clean restart does not re-report the consumed watchdog marker.
        rs2.mark_clean_shutdown();
        let rs3 = RunState::new(file);
        assert!(rs3.on_startup_at(base + 625, 3003, true).is_none());
    }

    #[test]
    fn stale_suppressed_count_resets_after_long_stable_period() {
        let (_dir, file) = temp_path("stale-wave");
        let base = 300_000u64;
        let rs = RunState::new(file.clone());
        rs.on_startup_at(base, 4001, true);
        // Crash 1 alerts, crashes 2..4 suppressed.
        assert!(RunState::new(file.clone()).on_startup_at(base + 10, 4002, true).unwrap().alert.is_some());
        for i in 1..=3u64 {
            assert!(
                RunState::new(file.clone())
                    .on_startup_at(base + 10 + i * 5, 4002 + i as u32, true)
                    .unwrap()
                    .alert
                    .is_none()
            );
        }
        // Stable for 3 days, then one crash: old suppressed count must not bleed into the new incident.
        let three_days_later = base + 3 * 86_400;
        let r = RunState::new(file).on_startup_at(three_days_later, 5000, true).unwrap();
        assert_eq!(r.alert, Some(RestartAlert { reason: RestartReason::Unexpected, recent: 1, suppressed: 0 }));
    }

    #[test]
    fn unconfigured_notify_still_reports_for_logs_without_consuming_cooldown() {
        let (_dir, file) = temp_path("no-notify");
        let base = 400_000u64;
        RunState::new(file.clone()).on_startup_at(base, 6001, false);
        let r1 = RunState::new(file.clone()).on_startup_at(base + 10, 6002, false).unwrap();
        assert_eq!(r1.alert, None);
        assert_eq!(r1.suppressed_by_cooldown, None);
        assert_eq!(r1.recent, 1);

        // Once the user configures a notification channel, the next abnormal restart alerts right away.
        let r2 = RunState::new(file).on_startup_at(base + 20, 6003, true).unwrap();
        assert_eq!(r2.alert, Some(RestartAlert { reason: RestartReason::Unexpected, recent: 2, suppressed: 0 }));
    }

    #[test]
    fn backward_clock_skew_respects_small_drift_but_does_not_wedge_on_future_timestamp() {
        let cd = ALERT_COOLDOWN.as_secs();
        assert!(in_cooldown(1000, 1000, cd));
        assert!(in_cooldown(1000, 990, cd), "10s NTP skew stays in cooldown");
        assert!(!in_cooldown(1000, 900, cd), "100s future timestamp resets instead of wedging");
        assert!(!in_cooldown(1000, 1000 + cd, cd));
    }

    #[test]
    fn clean_shutdown_prevents_late_watchdog_mark_and_corrupt_file_recovers() {
        let (dir, file) = temp_path("race-corrupt");
        let rs = RunState::new(file.clone());
        rs.on_startup_at(500_000, 7001, true);
        rs.mark_clean_shutdown();
        assert!(!rs.mark_watchdog_exit_at(7001, 600, 500_600), "clean shutdown blocks late watchdog mark");
        assert!(RunState::new(file.clone()).on_startup_at(500_610, 7002, true).is_none());

        // Corrupt JSON on disk never crashes or falsely alerts on startup, and is preserved in `.corrupt`.
        std::fs::write(&file, b"{corrupt json").unwrap();
        assert!(RunState::new(file.clone()).on_startup_at(500_620, 7003, true).is_none());
        let backup = dir.path().join("run-state.json.corrupt");
        assert_eq!(std::fs::read(&backup).unwrap(), b"{corrupt json");
    }

    /// B1-8(1): unreadable `run-state.json` skips write-back instead of silently overwriting the file.
    #[test]
    fn run_state_skips_overwrite_when_file_is_unreadable() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, file) = temp_path("unreadable-run-state");
        std::fs::create_dir_all(&file).unwrap();
        // Directory triggers EISDIR even under root; neither startup nor clean shutdown may replace it.
        let rs = RunState::new(file.clone());
        assert!(rs.on_startup_at(600_000, 8001, true).is_none());
        rs.mark_clean_shutdown();
        assert!(file.is_dir(), "unreadable run-state path must not be overwritten");
        std::fs::remove_dir_all(&file).unwrap();

        if unsafe { libc::geteuid() } != 0 {
            let original = br#"{"running":{"pid":999,"started_at":123}}"#;
            std::fs::write(&file, original).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
            let rs = RunState::new(file.clone());
            assert!(rs.on_startup_at(600_010, 8002, true).is_none());
            rs.mark_clean_shutdown();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(std::fs::read(&file).unwrap(), original, "unreadable run-state.json must stay intact");
        }
    }
}
